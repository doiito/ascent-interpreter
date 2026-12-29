//! Ordered segment admission. Execution never borrows an entry from this cache.
#![forbid(unsafe_code)]

use super::{JitEngagementStats, plan};
use crate::eval::{
    compiled::{CBodyItem, CRule},
    relation::Relation,
};
use rustc_hash::FxHashMap;
use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

#[path = "portable.rs"]
mod portable;

/// Limits for the separate, evicting cache of multi-rule code segments.
/// The byte budget counts executable buffer capacity, excluding
/// compiler scratch space, input data and the legacy whole-stratum cache.
#[derive(Debug, Clone, Copy)]
pub struct SegmentConfig {
    /// Smaller strata try the whole-stratum emitter before splitting on overflow.
    pub min_rules: usize,
    /// Maximum rules in a segment. Oversized segments are split further.
    pub rules_per_segment: usize,
    /// Maximum resident segment count. Zero rejects segmented strata.
    pub max_entries: usize,
    /// Maximum total capacity of resident executable buffers. Zero rejects segmented strata.
    pub max_code_bytes: usize,
    /// Compilation parallelism within a cache miss, from 1 to 32.
    pub workers: usize,
}

impl Default for SegmentConfig {
    fn default() -> Self {
        Self {
            min_rules: 128,
            rules_per_segment: 32,
            max_entries: 256,
            max_code_bytes: 16 << 20,
            workers: 1,
        }
    }
}

impl SegmentConfig {
    pub(crate) fn validate(self) -> Result<(), String> {
        if self.min_rules == 0
            || !(1..=256).contains(&self.rules_per_segment)
            || !(1..=32).contains(&self.workers)
            || self.max_entries > 4096
        {
            return Err("expected a positive threshold, 1..=256 rules per segment, 1..=32 workers and at most 4096 entries".into());
        }
        Ok(())
    }
}

/// Per-invocation totals. Resident counts describe the last admission attempt.
#[derive(Default, Debug, Clone)]
pub struct SegmentStats {
    pub strata: usize,
    pub hits: usize,
    pub compiled: usize,
    pub evictions: usize,
    pub rejected: usize,
    pub splits: usize,
    pub peak_workers: usize,
    pub resident_entries: usize,
    pub resident_bytes: usize,
    pub reused_bytes: usize,
}

/// Offsets into the single invocation's rule, scan and output arrays.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::eval) struct Base {
    pub rule: usize,
    pub handle: usize,
    pub head: usize,
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct Key {
    // A preceding fact can change the SCC number without changing any
    // instruction. Code addresses the current frame only via these offsets.
    native: bool,
    base: Base,
    recursive: Vec<plan::RecursiveInputs>,
    signature: plan::Signature,
}

pub(super) trait Instructions: Send + Sync {
    fn bytes(&self) -> usize;
    fn capacity(&self) -> usize;
}

struct Record<C> {
    code: Arc<C>,
    last: Arc<AtomicU64>,
}

pub(super) struct Cache<C> {
    pub config: SegmentConfig,
    entries: FxHashMap<Arc<Key>, Record<C>>,
    clock: u64,
    bytes: usize,
    // A scheduling hint only. Every hit still checks the complete typed key.
    split_hint: Option<(usize, usize, usize, usize)>,
}

pub(super) struct Batch<C> {
    pub code: Vec<Arc<C>>,
    pub hit: bool,
}

pub(super) struct Input<'a> {
    pub stratum: usize,
    pub native: bool,
    pub vars: usize,
    pub rules: &'a [&'a CRule],
    #[cfg(target_arch = "x86_64")]
    pub cmps: &'a [super::asm_codegen::InternCmp],
    #[cfg(target_arch = "aarch64")]
    pub groups: &'a [plan::Rule],
    pub recursive: &'a [plan::RecursiveInputs],
    pub relations: &'a FxHashMap<String, Relation>,
}

impl Input<'_> {
    // AArch64 also needs these groups for its invocation. On x86 only
    // materialize the rules that actually need emission.
    fn grouped<T>(&self, start: usize, end: usize, f: impl FnOnce(&[plan::Rule]) -> T) -> T {
        #[cfg(target_arch = "x86_64")]
        return f(&plan::group(&self.rules[start..end]));
        #[cfg(target_arch = "aarch64")]
        f(&self.groups[start..end])
    }
}

type Emit<'a, C> =
    dyn Fn(Base, &[plan::Rule], &[plan::RecursiveInputs]) -> Result<C, String> + Sync + 'a;

impl<C: Instructions> Cache<C> {
    pub fn new(config: SegmentConfig) -> Self {
        Self {
            config,
            entries: FxHashMap::default(),
            clock: 0,
            bytes: 0,
            split_hint: None,
        }
    }

    fn hint(&self, index: usize, rules: &[&CRule]) -> Option<usize> {
        let (layer, count, items, width) = self.split_hint?;
        (index == layer
            && count == rules.len()
            && items == rules.iter().map(|r| r.body.len()).sum::<usize>())
        .then_some(width)
    }

    pub fn prefer_segments(&self, index: usize, rules: &[&CRule]) -> bool {
        rules.len() >= self.config.min_rules || self.hint(index, rules).is_some()
    }

    pub fn prepare(
        &mut self,
        input: Input<'_>,
        stats: &mut JitEngagementStats,
        emit: &Emit<'_, C>,
    ) -> Result<Batch<C>, String> {
        let mut width = self
            .hint(input.stratum, input.rules)
            .unwrap_or(self.config.rules_per_segment)
            .min(input.rules.len())
            .max(1);
        let result = loop {
            match self.attempt(&input, width, stats, emit) {
                Err(e)
                    if width > 1
                        && matches!(
                            e.as_str(),
                            "stratum too large" | "stratum code exceeds branch budget"
                        ) =>
                {
                    stats.segments.splits += 1;
                    width = width.div_ceil(2);
                }
                result => break result,
            }
        };
        if result.is_ok()
            && (width < self.config.rules_per_segment.min(input.rules.len())
                || input.rules.len() < self.config.min_rules)
        {
            self.split_hint = Some((
                input.stratum,
                input.rules.len(),
                input.rules.iter().map(|r| r.body.len()).sum(),
                width,
            ));
        }
        stats.segments.rejected += usize::from(result.is_err());
        stats.segments.resident_entries = self.entries.len();
        stats.segments.resident_bytes = self.bytes;
        result
    }

    fn attempt(
        &mut self,
        input: &Input<'_>,
        width: usize,
        stats: &mut JitEngagementStats,
        emit: &Emit<'_, C>,
    ) -> Result<Batch<C>, String> {
        let count = input.rules.len().div_ceil(width);
        let config = self.config;
        if count > config.max_entries || config.max_code_bytes == 0 {
            return Err("segment cache limit reached".into());
        }
        let mut next = Base::default();
        let mut touched = Vec::with_capacity(count);
        let mut codes = Vec::with_capacity(count);
        let mut jobs = Vec::new();
        for (i, rules) in input.rules.chunks(width).enumerate() {
            let base = next;
            let end = base.rule + rules.len();
            for group in rules {
                next.rule += 1;
                next.handle += group
                    .body
                    .iter()
                    .filter(|item| matches!(item, CBodyItem::Clause(_)))
                    .count()
                    * 2;
                next.head += group.heads.len();
            }
            if next.head > u16::MAX as usize || next.rule > u16::MAX as usize {
                return Err("segment layout exceeds addressable range".into());
            }
            let mut signature = plan::Signature::new(rules, input.vars);
            signature.add_schema(rules, input.relations);
            #[cfg(target_arch = "x86_64")]
            signature.add_tables(&input.cmps[base.rule..end]);
            let key = Key {
                native: input.native,
                base,
                recursive: input.recursive[base.rule..end].to_vec(),
                signature,
            };
            if let Some(record) = self.entries.get(&key) {
                touched.push(Arc::clone(&record.last));
                codes.push(Some(Arc::clone(&record.code)));
            } else {
                codes.push(None);
                jobs.push((i, base, end, Arc::new(key)));
            }
        }
        // Clones above pin both the active plan and each hit in this batch.
        let retained = codes.iter().flatten().map(|c| c.capacity()).sum::<usize>();
        let remaining = AtomicUsize::new(config.max_code_bytes.saturating_sub(retained));
        let admit = |code: C| -> Result<Arc<C>, String> {
            remaining
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                    left.checked_sub(code.capacity())
                })
                .map_err(|_| "segment code byte limit reached")?;
            Ok(Arc::new(code))
        };
        let workers = config.workers.min(jobs.len());
        if workers > 1 {
            let mut lanes: Vec<Vec<_>> = (0..workers).map(|_| Vec::new()).collect();
            for (lane, &(i, base, end, _)) in jobs.iter().enumerate() {
                let data = input.grouped(base.rule, end, portable::freeze)?;
                lanes[lane % workers].push((i, base, data));
            }
            let recursive = input.recursive;
            std::thread::scope(|scope| -> Result<(), String> {
                let mut handles = Vec::with_capacity(workers);
                let mut failure = None;
                for lane in lanes {
                    let task = move || {
                        let mut ready = Vec::with_capacity(lane.len());
                        for (i, base, data) in lane {
                            let rules = portable::thaw(data);
                            let flags = &recursive[base.rule..base.rule + rules.len()];
                            ready.push((i, admit(emit(base, &rules, flags)?)?));
                        }
                        Ok::<_, String>(ready)
                    };
                    match std::thread::Builder::new().spawn_scoped(scope, task) {
                        Ok(handle) => handles.push(handle),
                        Err(e) => {
                            failure = Some(format!("segment worker: {e}"));
                            break;
                        }
                    }
                }
                for handle in handles {
                    match handle.join() {
                        Ok(Ok(ready)) => {
                            for (i, code) in ready {
                                codes[i] = Some(code);
                            }
                        }
                        Ok(Err(e)) => failure = Some(e),
                        Err(_) => failure = Some("segment worker panicked".to_string()),
                    }
                }
                failure.map_or(Ok(()), Err)
            })?;
        } else {
            for &(i, base, end, _) in &jobs {
                let compiled = input.grouped(base.rule, end, |data| {
                    emit(base, data, &input.recursive[base.rule..end])
                })?;
                codes[i] = Some(admit(compiled)?);
            }
        }
        let code: Vec<_> = codes
            .into_iter()
            .collect::<Option<_>>()
            .ok_or("incomplete segment batch")?;
        let added = jobs
            .iter()
            .map(|&(i, _, _, _)| code[i].bytes())
            .sum::<usize>();
        let allocated = jobs
            .iter()
            .map(|&(i, _, _, _)| code[i].capacity())
            .sum::<usize>();
        let mut entries = self.entries.len() + jobs.len();
        let mut bytes = self.bytes + allocated;
        if entries > config.max_entries || bytes > config.max_code_bytes {
            let mut idle: Vec<_> = self
                .entries
                .iter()
                .filter(|(_, v)| Arc::strong_count(&v.code) == 1)
                .map(|(k, v)| {
                    (
                        v.last.load(Ordering::Relaxed),
                        Arc::clone(k),
                        v.code.capacity(),
                    )
                })
                .collect();
            idle.sort_unstable_by_key(|(last, key, _)| (*last, key.base.rule));
            let mut remove = 0;
            while entries > config.max_entries || bytes > config.max_code_bytes {
                let Some((_, _, size)) = idle.get(remove) else {
                    return Err("segment cache pinned by active invocations".into());
                };
                remove += 1;
                entries -= 1;
                bytes -= size;
            }
            // No failure after this point. Publish changes under the compiler lock.
            for (_, key, _) in idle.into_iter().take(remove) {
                self.entries.remove(&key);
            }
            stats.segments.evictions += remove;
        }
        self.clock = self.clock.saturating_add(1);
        for last in touched {
            // The enclosing compiler mutex serializes all transactions.
            last.store(self.clock, Ordering::Relaxed);
        }
        for (i, _, _, key) in &jobs {
            self.entries.insert(
                Arc::clone(key),
                Record {
                    code: Arc::clone(&code[*i]),
                    last: Arc::new(AtomicU64::new(self.clock)),
                },
            );
        }
        stats.segments.reused_bytes += code.iter().map(|c| c.bytes()).sum::<usize>() - added;
        self.bytes = bytes;
        stats.segments.hits += count - jobs.len();
        stats.segments.compiled += jobs.len();
        stats.segments.peak_workers = stats.segments.peak_workers.max(workers);
        stats.emitted_buffers += jobs.len();
        stats.emitted_code_bytes += added;
        Ok(Batch {
            code,
            hit: jobs.is_empty(),
        })
    }
}
