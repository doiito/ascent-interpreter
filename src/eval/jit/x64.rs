#![allow(unsafe_code)]
use super::{JitEngagementStats, asm_codegen, packed_helpers, plan, segments, storage};
use crate::eval::relation::Relation;
use rustc_hash::FxHashMap;
use std::sync::Arc;

use crate::eval::compiled::{CBodyItem, CRule};

impl std::fmt::Debug for JitCompiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JitCompiler")
            .field("asm_buffers", &self.asm_buffers.len())
            .field(
                "stratum_stage4_fn_cache",
                &self.stratum_stage4_fn_cache.len(),
            )
            .finish()
    }
}

/// The JIT compiler (asm backend only).
pub struct JitCompiler {
    cache_limit: usize,
    pub(super) segments: Option<segments::Cache<asm_codegen::AsmStratum>>,
    /// Each entry has a stable id for the runtime pool.
    stratum_stage4_fn_cache: FxHashMap<(usize, plan::Signature), Cached>,
    /// Asm-backend stratum buffers: kept alive so the fn_ptr remains valid.
    pub(crate) asm_buffers: Vec<asm_codegen::AsmStratum>,
    /// Peak dedup-table capacity observed per relation (relation name → cap).
    pub(crate) dedup_cap_hints: rustc_hash::FxHashMap<String, u32>,
    /// Peak tuple count observed per IDB head relation (relation name → count).
    pub(crate) tuple_count_hints: rustc_hash::FxHashMap<String, u32>,
    /// Pool of reusable Stage 4 runtimes (one per (stratum_idx, fingerprint), non-native only).
    /// Avoids the ~9 Box allocations in build_stratum_stage4_runtime on every fresh-engine
    /// hot-bench iteration; repopulate_runtime writes new engine pointers without allocating.
    #[cfg(feature = "specialized")]
    pub(crate) stratum_runtime_pool:
        rustc_hash::FxHashMap<(usize, u64), crate::eval::engine::StratumStage4Runtime>,
    /// Cache of pre-sorted EDB `total` JitRelData projections across Engine instances.
    ///
    /// Keyed by (relation_name). Value is (tuple_count, data_hash, Box<JitRelData>) where
    /// data_hash is a FxHasher hash of the raw packed_data buffer. On a cache hit
    /// (count+hash match), the cached JitRelData is O(n) memcpy-cloned instead of
    /// rebuilding via O(n log n) sort + JitColIndex construction.
    ///
    /// Shared across Engine instances via Arc<Mutex<JitCompiler>>, so the cache survives
    /// Engine::new() calls in hot-bench iterations that reuse a compiled JitCompiler.
    pub(crate) edb_native_total_cache: FxHashMap<String, (usize, u64, Box<storage::JitRelData>)>,
}

struct Cached {
    id: u64,
    functions: Result<Entry, String>,
}

#[derive(Clone)]
pub(crate) enum Entry {
    Packed(packed_helpers::StratumStage4Fn),
    Native(packed_helpers::StratumStage4Fn),
    Segmented {
        native: bool,
        code: Vec<Arc<asm_codegen::AsmStratum>>,
    },
}

// SAFETY: The mutex transfers exclusive ownership. Cached code is immutable. Pooled pointers are rebound before use.
unsafe impl Send for JitCompiler {}

impl segments::Instructions for asm_codegen::AsmStratum {
    fn bytes(&self) -> usize {
        self.code_len()
    }
    fn capacity(&self) -> usize {
        self.buffer_capacity()
    }
}

impl Entry {
    pub(crate) fn native(&self) -> bool {
        matches!(self, Self::Native(_) | Self::Segmented { native: true, .. })
    }
}

impl JitCompiler {
    /// Create a new JIT compiler.
    pub fn new(cache_limit: usize) -> Self {
        Self {
            cache_limit,
            segments: None,
            stratum_stage4_fn_cache: FxHashMap::default(),
            asm_buffers: Vec::new(),
            dedup_cap_hints: FxHashMap::default(),
            tuple_count_hints: FxHashMap::default(),
            #[cfg(feature = "specialized")]
            stratum_runtime_pool: FxHashMap::default(),

            edb_native_total_cache: FxHashMap::default(),
        }
    }

    /// Cache one entry point with its matching runtime layout.
    pub(crate) fn compile(
        &mut self,
        index: usize,
        vars: usize,
        rules: &[&CRule],
        cmps: &[asm_codegen::InternCmp],
        relations: &FxHashMap<String, Relation>,
        stats: &mut JitEngagementStats,
    ) -> Result<((usize, u64), Entry, bool), String> {
        let split = self
            .segments
            .as_ref()
            .is_some_and(|cache| cache.prefer_segments(index, rules));
        if !split {
            let result = self.whole(index, rules, vars, cmps);
            if self.segments.is_none()
                || rules.len() < 2
                || !matches!(&result, Err(reason) if reason == "stratum too large")
            {
                return result;
            }
            stats.segments.splits += 1;
        }
        let cache = self.segments.as_mut().ok_or("segment cache unavailable")?;
        let writes: rustc_hash::FxHashSet<_> = rules
            .iter()
            .flat_map(|r| &r.heads)
            .map(|h| h.relation.as_str())
            .collect();
        let mut native_ok = true;
        let mut joins = false;
        let recursive: Vec<_> = rules
            .iter()
            .map(|rule| {
                let mut flags = [false; plan::MAX_CLAUSES];
                let mut count = 0;
                for item in &rule.body {
                    match item {
                        CBodyItem::Clause(c) => {
                            flags[count] = writes.contains(c.relation.as_str());
                            native_ok &= count == 0 || !flags[count];
                            count += 1;
                        }
                        CBodyItem::Aggregation(_) => native_ok = false,
                        _ => {}
                    }
                }
                joins |= count > 1;
                flags
            })
            .collect();
        // Packed scans observe earlier insertions in the same pass. On a
        // long projection chain this avoids a native merge per edge.
        let native = native_ok && (joins || rules.len() < 128);
        let input = segments::Input {
            stratum: index,
            native,
            vars,
            rules,
            cmps,
            recursive: &recursive,
            relations,
        };
        let batch = cache.prepare(input, stats, &|base, data, flags| {
            let refs: Vec<_> = data.iter().map(plan::Rule::as_ref).collect();
            let tables = &cmps[base.rule..base.rule + data.len()];
            if native {
                asm_codegen::codegen_stratum_asm_native(
                    &refs,
                    flags,
                    vars,
                    packed_helpers::jit_advance_native as *const () as usize,
                    tables,
                    Some(base),
                )
            } else {
                Self::packed(&refs, flags, vars, tables, Some(base))
            }
        })?;
        Ok((
            (index, u64::MAX),
            Entry::Segmented {
                native,
                code: batch.code,
            },
            batch.hit,
        ))
    }

    fn whole(
        &mut self,
        index: usize,
        rules: &[&CRule],
        vars: usize,
        cmps: &[asm_codegen::InternCmp],
    ) -> Result<((usize, u64), Entry, bool), String> {
        let mut signature = plan::Signature::new(rules, vars);
        signature.add_tables(cmps);
        let key = (index, signature);
        if let Some(cached) = self.stratum_stage4_fn_cache.get(&key) {
            return cached
                .functions
                .clone()
                .map(|f| ((index, cached.id), f, true));
        }
        let entries = self.stratum_stage4_fn_cache.len();
        if entries >= self.cache_limit {
            return Err("JIT cache limit reached".into());
        }
        let id = entries as u64;
        let functions = self.emit(vars, &plan::group(rules), cmps);
        self.stratum_stage4_fn_cache.insert(
            key,
            Cached {
                id,
                functions: functions.clone(),
            },
        );
        functions.map(|f| ((index, id), f, false))
    }

    fn emit(
        &mut self,
        vars: usize,
        data: &[plan::Rule],
        cmps: &[asm_codegen::InternCmp],
    ) -> Result<Entry, String> {
        let rules: Vec<_> = data.iter().map(plan::Rule::as_ref).collect();
        // Recursive inner probes need the packed linked-list representation.
        // Reject them before allocating an assembler or emitting a partial loop.
        let recursive = plan::recursive_inputs(data);
        let native_ok = data.iter().zip(&recursive).all(|(r, flags)| {
            r.negations.is_empty() && r.aggregates.is_empty() && !flags[1..].contains(&true)
        });
        if native_ok
            && let Ok(native) = asm_codegen::codegen_stratum_asm_native(
                &rules,
                &recursive,
                vars,
                packed_helpers::jit_advance_native as *const () as usize,
                cmps,
                None,
            )
        {
            let entry = Entry::Native(native.fn_ptr);
            self.asm_buffers.push(native);
            return Ok(entry);
        }
        let packed = Self::packed(&rules, &recursive, vars, cmps, None)?;
        let entry = Entry::Packed(packed.fn_ptr);
        self.asm_buffers.push(packed);
        Ok(entry)
    }

    fn packed(
        rules: &[asm_codegen::AsmRuleRef<'_>],
        recursive: &[plan::RecursiveInputs],
        vars: usize,
        cmps: &[asm_codegen::InternCmp],
        base: Option<segments::Base>,
    ) -> Result<asm_codegen::AsmStratum, String> {
        asm_codegen::codegen_stratum_asm(
            rules,
            recursive,
            vars,
            packed_helpers::jit_stratum_advance_s4 as *const () as usize,
            packed_helpers::packed_try_insert as *const () as usize,
            packed_helpers::packed_count as *const () as usize,
            packed_helpers::packed_data_ptr as *const () as usize,
            packed_helpers::packed_recent_ptr as *const () as usize,
            cmps,
            base,
        )
    }
}

/// # Safety
/// Every code buffer must be a phase entry emitted for the exact runtime
/// layout of frame. No scan or frame borrow may escape a segment call.
pub(crate) unsafe fn drive_segments<S>(
    code: &[Arc<asm_codegen::AsmStratum>],
    frame: &mut S,
    iterations: fn(&S) -> &super::Iterations,
    advance: unsafe extern "C" fn(*mut S) -> u8,
) -> Result<(), crate::eval::error::EvalError> {
    super::drive(
        code,
        frame,
        iterations,
        |segment, frame, recent| {
            // SAFETY: The segmented SysV prologue accepts rdi (the selected
            // exclusive frame) and esi (phase). The Arc pins the mapping.
            let pass: unsafe extern "C" fn(*mut S, u32) =
                unsafe { std::mem::transmute(segment.fn_ptr) };
            // SAFETY: The caller supplies the matching, aligned native or packed
            // frame. The phase ends before any pointer arrays are refreshed.
            unsafe { pass(frame, u32::from(recent)) };
        },
        |frame| {
            // SAFETY: No scan remains live at the barrier. This callback was
            // selected with the frame layout and owns its exclusive refresh.
            unsafe { advance(frame) != 0 }
        },
    )
}
