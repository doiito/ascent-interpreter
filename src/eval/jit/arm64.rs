//! AAPCS64 stratum execution. Each invocation owns its cursors and output buffers.
use super::{JitEngagementStats, plan, segments};
use crate::eval::compiled::{CAggArg, CRule};
use crate::eval::error::EvalError;
use crate::eval::jit_index::{JitDedupTable, jit_dedup_hash};
use crate::eval::relation::Relation;
use crate::eval::specialized::{PackedStorage, PackedType};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::{Arc, Mutex};

#[path = "arm64_emit.rs"]
mod emit;

pub(crate) struct JitCompiler {
    cache_limit: usize,
    pub(super) segments: Option<segments::Cache<emit::Code>>,
    code: FxHashMap<(usize, plan::Signature), Arc<emit::Code>>,
}

impl std::fmt::Debug for JitCompiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JitCompiler")
            .field("cached_strata", &self.code.len())
            .finish()
    }
}

impl segments::Instructions for emit::Code {
    fn bytes(&self) -> usize {
        self.code_len()
    }
    fn capacity(&self) -> usize {
        self.buffer_capacity()
    }
}

enum Entry {
    Single(Arc<emit::Code>),
    Segments(Vec<Arc<emit::Code>>),
}

fn schema<'a>(
    groups: &'a [plan::Rule],
    relations: &'a FxHashMap<String, Relation>,
) -> FxHashMap<&'a str, &'a [PackedType]> {
    groups
        .iter()
        .flat_map(|r| &r.clauses)
        .map(|clause| {
            let name = clause.relation.as_str();
            (name, packed(relations, name).col_types.as_slice())
        })
        .collect()
}

impl JitCompiler {
    pub fn new(cache_limit: usize) -> Self {
        Self {
            cache_limit,
            segments: None,
            code: FxHashMap::default(),
        }
    }

    fn compile(
        &mut self,
        index: usize,
        rules: &[&CRule],
        groups: &[plan::Rule],
        vars: usize,
        relations: &FxHashMap<String, Relation>,
        stats: &mut JitEngagementStats,
    ) -> Result<(Entry, bool), String> {
        if vars > 10_000 {
            return Err("too many variables".into());
        }

        let split = self
            .segments
            .as_ref()
            .is_some_and(|cache| cache.prefer_segments(index, rules));
        if !split {
            let result = self.whole(index, rules, groups, vars, relations);
            if self.segments.is_none()
                || rules.len() < 2
                || !matches!(&result, Err(reason) if reason == "stratum code exceeds branch budget")
            {
                return result;
            }
            stats.segments.splits += 1;
        }
        let cache = self.segments.as_mut().ok_or("segment cache unavailable")?;
        let columns = schema(groups, relations);
        let recursive = plan::recursive_inputs(groups);
        let input = segments::Input {
            stratum: index,
            native: false,
            vars,
            rules,
            groups,
            recursive: &recursive,
            relations,
        };
        let batch = cache.prepare(input, stats, &|base, data, flags| {
            emit::compile(data, vars, &columns, flags, Some(base))
        })?;
        Ok((Entry::Segments(batch.code), batch.hit))
    }

    fn whole(
        &mut self,
        index: usize,
        rules: &[&CRule],
        groups: &[plan::Rule],
        vars: usize,
        relations: &FxHashMap<String, Relation>,
    ) -> Result<(Entry, bool), String> {
        let mut signature = plan::Signature::new(rules, vars);
        signature.add_schema(rules, relations);
        let key = (index, signature);
        if let Some(code) = self.code.get(&key) {
            return Ok((Entry::Single(Arc::clone(code)), true));
        }
        if self.code.len() >= self.cache_limit {
            return Err("JIT cache limit reached".into());
        }
        let code = Arc::new(emit::compile(
            groups,
            vars,
            &schema(groups, relations),
            &plan::recursive_inputs(groups),
            None,
        )?);
        self.code.insert(key, Arc::clone(&code));
        Ok((Entry::Single(code), false))
    }
}

pub(crate) fn run(
    compiler: &Mutex<JitCompiler>,
    stats: &mut JitEngagementStats,
    relations: &mut FxHashMap<String, Relation>,
    rules: &[&CRule],
    index: usize,
    vars: usize,
    iterations: super::Iterations,
) -> Result<bool, EvalError> {
    let prepare = stats.clock();
    let prepared = plan::validate(rules, relations).map(|()| plan::group(rules));
    let (code, groups) = {
        let mut jit = compiler.lock().unwrap_or_else(|error| error.into_inner());
        let result = prepared.and_then(|groups| {
            let code = jit.compile(index, rules, &groups, vars, relations, stats)?;
            Ok((code, groups))
        });
        match result {
            Ok(((code, hit), groups)) => {
                if !hit && let Entry::Single(code) = &code {
                    stats.emitted_buffers += 1;
                    stats.emitted_code_bytes += code.code_len();
                }
                stats.executed(hit);
                (code, groups)
            }
            Err(reason) => {
                stats.fallback(index, reason);
                return Ok(false);
            }
        }
    };
    if let Some(start) = prepare {
        stats.timings.as_mut().unwrap().prepare += start.elapsed();
    }
    let setup = stats.clock();
    // Each generated head has one stable output slot in rule order.
    let mut written = FxHashSet::default();
    let pending = groups
        .iter()
        .flat_map(|rule| &rule.heads)
        .map(|head| Pending {
            advance: written.insert(head.relation.as_str()),
            name: &head.relation,
            arity: head.args.len(),
            seen: JitDedupTable::new(head.args.len()),
            rows: Vec::new(),
        })
        .collect();
    let mut bindings = vec![0; vars + BATCH_WORDS];
    let mut frame = Frame {
        relations,
        bindings: &mut bindings,
        rules: &groups,
        scan: Scan::default(),
        groups: FxHashMap::default(),
        pending,
        iterations,
    };
    frame.iterations.check()?;
    if let Some(start) = setup {
        stats.timings.as_mut().unwrap().setup += start.elapsed();
    }
    let execute = stats.clock();
    match code {
        Entry::Single(code) => code.run(&mut frame),
        Entry::Segments(code) => {
            stats.segments.strata += 1;
            super::drive(
                &code,
                &mut frame,
                |f| &f.iterations,
                |segment, f, recent| segment.pass(f, recent),
                |f| advance(f, 0),
            )?;
        }
    }
    if let Some(start) = execute {
        stats.timings.as_mut().unwrap().execute += start.elapsed();
    }
    frame.iterations.check()?;
    Ok(true)
}

#[repr(C)]
#[derive(Default)]
struct Scan {
    data: *const u32,
    indices: *const usize,
    count: usize,
}
const _: () = {
    assert!(std::mem::offset_of!(Scan, data) == 0);
    assert!(std::mem::offset_of!(Scan, indices) == 8);
    assert!(std::mem::offset_of!(Scan, count) == 16);
};

// A record is a head index followed by zero to eight packed columns.
// The emitter flushes whenever the next maximum-width record would not fit.
const BATCH_WORDS: usize = 256;
const MAX_RECORD_WORDS: usize = 9;

struct Pending<'a> {
    advance: bool,
    name: &'a str,
    arity: usize,
    seen: JitDedupTable,
    rows: Vec<u32>,
}

struct Frame<'a> {
    relations: &'a mut FxHashMap<String, Relation>,
    bindings: &'a mut [u32],
    rules: &'a [plan::Rule],
    scan: Scan,
    groups: FxHashMap<(&'a str, usize, u32), Box<[u32]>>,
    pending: Vec<Pending<'a>>,
    iterations: super::Iterations,
}

fn packed<'a>(relations: &'a FxHashMap<String, Relation>, name: &str) -> &'a PackedStorage {
    let Relation::Packed(rel) = &relations[name] else {
        unreachable!()
    };
    rel
}

extern "C" fn bindings(frame: &mut Frame<'_>) -> *mut u32 {
    frame.bindings.as_mut_ptr()
}

/// No relation is mutated while a cursor is live. Only advance commits outputs.
extern "C" fn open(
    frame: &mut Frame<'_>,
    rule: usize,
    level: usize,
    recent: bool,
    key: u32,
) -> *const Scan {
    let clause = &frame.rules[rule].clauses[level];
    let rel = packed(frame.relations, &clause.relation);
    let mut scan = Scan {
        data: rel.packed_data.as_ptr(),
        indices: std::ptr::null(),
        count: rel.count,
    };
    let indices = if let Some(&column) = clause.bound_cols.first() {
        Some(rel.lookup_packed(column, key, recent))
    } else if recent {
        Some(rel.recent_indices())
    } else {
        None
    };
    if let Some(indices) = indices {
        scan.indices = indices.as_ptr();
        scan.count = indices.len();
    }
    frame.scan = scan;
    &frame.scan
}

/// Only the staging buffers grow during a scan. The input relation and
/// every pointer held by the generated loop remain valid until advance.
extern "C" fn flush(frame: &mut Frame<'_>, words: usize) {
    let start = frame.bindings.len() - BATCH_WORDS;
    let mut batch = &frame.bindings[start..][..words];
    while let Some((&slot, rest)) = batch.split_first() {
        let output = &mut frame.pending[slot as usize];
        let (row, rest) = rest.split_at(output.arity);
        batch = rest;
        if output.arity == 0 {
            output.rows.resize(1, 0);
        } else if !packed(frame.relations, output.name).contains_packed_raw(row)
            && output.seen.insert_if_new(jit_dedup_hash(row), row)
        {
            output.rows.extend_from_slice(row);
        }
    }
}

extern "C" fn advance(frame: &mut Frame<'_>, words: usize) -> bool {
    flush(frame, words);
    frame.groups.clear();
    for output in &mut frame.pending {
        if output.rows.is_empty() {
            continue;
        }
        let Some(Relation::Packed(rel)) = frame.relations.get_mut(output.name) else {
            unreachable!()
        };
        if output.arity == 0 {
            rel.insert_packed_raw(&[]);
        } else {
            for row in output.rows.chunks_exact(output.arity) {
                rel.insert_packed_raw(row);
            }
            output.seen.clear();
        }
        output.rows.clear();
        rel.ensure_interp_synced();
    }
    let mut changed = false;
    // Heads can share a destination. Advance each written relation once
    // after all producers commit, leaving unrelated input batches alone.
    for output in &frame.pending {
        if output.advance {
            let rel = frame.relations.get_mut(output.name).expect("known output");
            changed |= rel.advance();
        }
    }
    frame.iterations.advance(changed)
}

extern "C" fn negate(frame: &Frame<'_>, rule: usize, position: usize) -> bool {
    let neg = &frame.rules[rule].negations[position];
    let mut tuple = [0; 8];
    for (slot, arg) in tuple.iter_mut().zip(&neg.args) {
        let CAggArg::Var(id) = arg else { return false };
        *slot = frame.bindings[*id as usize];
    }
    !packed(frame.relations, &neg.relation).contains_packed_raw(&tuple[..neg.args.len()])
}

extern "C" fn aggregate(frame: &mut Frame<'_>, rule: usize, position: usize) -> bool {
    let agg = &frame.rules[rule].aggregates[position];
    let rel = packed(frame.relations, &agg.relation);
    let value = if agg.aggregator_name == "count" {
        rel.count as u32
    } else {
        let Some(column) = agg
            .args
            .iter()
            .position(|arg| matches!(arg, CAggArg::Var(id) if *id == agg.bound_vars[0]))
        else {
            return false;
        };
        let mut values = rel
            .packed_data
            .chunks_exact(rel.arity)
            .map(|row| row[column] as i32);
        let Some(first) = values.next() else {
            return false;
        };
        (match agg.aggregator_name.as_str() {
            "sum" => values.fold(first, i32::wrapping_add),
            "min" => values.fold(first, i32::min),
            "max" => values.fold(first, i32::max),
            _ => return false,
        }) as u32
    };
    frame.bindings[agg.result_vars[0] as usize] = value;
    true
}

extern "C" fn compare(frame: &Frame<'_>, rule: usize, variable: u32, a: u32, b: u32) -> i32 {
    for clause in &frame.rules[rule].clauses {
        if let Some(&(column, _)) = clause.fresh_cols.iter().find(|(_, id)| *id == variable)
            && let PackedType::Interned(table) =
                &packed(frame.relations, &clause.relation).col_types[column]
        {
            return table.cmp_ids(a, b) as i32;
        }
    }
    (a as i32).cmp(&(b as i32)) as i32
}

/// Sorted projections are owned for the entire round. Moving a box during
/// hash-table growth does not invalidate the addresses used by outer loops.
extern "C" fn sorted_group(
    frame: &mut Frame<'_>,
    rule: usize,
    level: usize,
    col: usize,
    key: u32,
) -> *const Scan {
    let name = frame.rules[rule].clauses[level].relation.as_str();
    let values = frame.groups.entry((name, col, key)).or_insert_with(|| {
        let rel = packed(frame.relations, name);
        let mut values: Vec<_> = rel
            .lookup_packed(col, key, false)
            .iter()
            .map(|row| rel.packed_data[row * 2 + 1 - col])
            .collect();
        values.sort_unstable();
        values.into_boxed_slice()
    });
    frame.scan = Scan {
        data: values.as_ptr(),
        indices: std::ptr::null(),
        count: values.len(),
    };
    &frame.scan
}
