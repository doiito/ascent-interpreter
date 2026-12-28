#![allow(unsafe_code)]
use super::{asm_codegen, packed_helpers, plan, storage};
use rustc_hash::FxHashMap;

use crate::eval::compiled::CRule;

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

#[derive(Clone, Copy)]
pub(crate) enum Entry {
    Packed(packed_helpers::StratumStage4Fn),
    Native(packed_helpers::StratumStage4Fn),
}

// Safety: JitCompiler is only accessed from one thread at a time (guarded by Mutex).
unsafe impl Send for JitCompiler {}
unsafe impl Sync for JitCompiler {}

impl JitCompiler {
    /// Create a new JIT compiler.
    pub fn new(cache_limit: usize) -> Self {
        Self {
            cache_limit,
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
    ) -> Result<((usize, u64), Entry, bool), String> {
        let mut signature = plan::Signature::new(rules, vars);
        for cmp in cmps {
            let mut tables: Vec<_> = cmp.vars.iter().map(|(&id, &ptr)| (id, ptr)).collect();
            tables.sort_unstable();
            signature.tables.push(tables);
        }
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
        let native_ok = data.iter().all(|r| {
            r.negations.is_empty()
                && r.aggregates.is_empty()
                && r.clauses.iter().skip(1).all(|c| {
                    !data
                        .iter()
                        .flat_map(|r| &r.heads)
                        .any(|h| h.relation == c.relation)
                })
        });
        if native_ok {
            let native_rules: Vec<_> = rules.iter().map(|r| (r.0, r.1, r.2)).collect();
            if let Ok(native) = asm_codegen::codegen_stratum_asm_native(
                &native_rules,
                vars,
                packed_helpers::jit_advance_native as *const () as usize,
                cmps,
            ) {
                let entry = Entry::Native(native.fn_ptr);
                self.asm_buffers.push(native);
                return Ok(entry);
            }
        }
        let packed = asm_codegen::codegen_stratum_asm(
            &rules,
            vars,
            packed_helpers::jit_stratum_advance_s4 as *const () as usize,
            packed_helpers::packed_try_insert as *const () as usize,
            packed_helpers::packed_count as *const () as usize,
            packed_helpers::packed_data_ptr as *const () as usize,
            packed_helpers::packed_recent_ptr as *const () as usize,
            cmps,
        )?;
        let entry = Entry::Packed(packed.fn_ptr);
        self.asm_buffers.push(packed);
        Ok(entry)
    }
}
