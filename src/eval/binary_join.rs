//! Bounded i32 equijoins over immutable, rule-local snapshots.
#![forbid(unsafe_code)]

use super::{
    CBodyItem, CClause, CClauseArg, CCondition, CRule, Engine, EvalError, FxHashMap, FxHashSet,
    Relation, RunTimer, Value,
};
use crate::eval::compiled::{CBinOp, CExpr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

#[path = "binary_join/layers.rs"]
mod layers;
#[path = "binary_join/partition.rs"]
mod partition;
use partition::Part;

// Match the packed storage's bit representation. Cast back before signed
// key arithmetic, filtering or emitting an interpreter result.
type Pair = [u32; 2];

const MAX_ROWS: usize = 1 << 20;
const MAX_OUTPUT: usize = 1 << 18;
const ROWS_PER_WORKER: usize = 1024;
const MAX_WORKERS: usize = 32;

/// Work completed by the compact interpreter during the latest invocation.
#[derive(Clone, Debug, Default)]
pub struct JoinStats {
    pub evaluations: usize,
    pub parallel_evaluations: usize,
    pub peak_workers: usize,
    /// Committed groups of independent strata in a full evaluation.
    pub layer_batches: usize,
    pub parallel_strata: usize,
    pub peak_layer_workers: usize,
    pub layer_capacity_fallbacks: usize,
    pub sparse_indices: usize,
    pub capacity_fallbacks: usize,
    /// Actual constructions, including work discarded on capacity rejection.
    pub adjacency_builds: usize,
    pub adjacency_reuses: usize,
    pub snapshot_reuses: usize,
    /// Left rows (or row fragments) proved empty before probing a neighbor list.
    pub pruned_probes: u64,
    /// Generic probes that needed the deferred index after routing declined.
    pub restored_indices: usize,
    /// Full inputs read directly from packed storage, without copying pairs.
    pub packed_views: usize,
    /// Neighbor probes plus one slot per left row without a match.
    pub parallel_slots: u64,
    /// Largest single partition of any completed parallel pass.
    pub peak_partition_slots: u64,
}

#[derive(Debug)]
pub(super) struct Config {
    pub enabled: bool,
    pub workers: usize,
    pub layer_workers: usize,
    pub stats: JoinStats,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            workers: 1,
            layer_workers: 1,
            stats: JoinStats::default(),
        }
    }
}

/// Dense keys use direct offsets. Sparse or extreme keys get consecutive
/// group numbers. In both cases all neighbors share one contiguous buffer.
enum Keys {
    Dense(i32),
    Sparse(FxHashMap<i32, usize>),
}

struct Adjacency {
    keys: Keys,
    offsets: Vec<usize>,
    neighbors: Vec<i32>,
    value_min: i32,
    value_max: i32,
}

impl Adjacency {
    fn new(rows: &[Pair], col: usize, timer: RunTimer) -> Result<Self, EvalError> {
        let (mut lo, mut hi) = (i32::MAX, i32::MIN);
        let (mut value_min, mut value_max) = (i32::MAX, i32::MIN);
        for (i, row) in rows.iter().enumerate() {
            if i % 1024 == 0 {
                timer.check()?;
            }
            lo = lo.min(row[col] as i32);
            hi = hi.max(row[col] as i32);
            let value = row[1 - col] as i32;
            value_min = value_min.min(value);
            value_max = value_max.max(value);
        }
        let span = (i64::from(hi) - i64::from(lo) + 1).max(0) as u64;
        let (keys, groups) = if span <= 2 * rows.len() as u64 {
            (Keys::Dense(lo), span as usize)
        } else {
            let mut slots = FxHashMap::default();
            for (i, row) in rows.iter().enumerate() {
                if i % 1024 == 0 {
                    timer.check()?;
                }
                let id = slots.len();
                slots.entry(row[col] as i32).or_insert(id);
            }
            let len = slots.len();
            (Keys::Sparse(slots), len)
        };
        let slot = |key: i32| match &keys {
            Keys::Dense(min) => (i64::from(key) - i64::from(*min)) as usize,
            Keys::Sparse(map) => map[&key],
        };
        let mut offsets = vec![0; groups + 1];
        for (i, row) in rows.iter().enumerate() {
            if i % 1024 == 0 {
                timer.check()?;
            }
            offsets[slot(row[col] as i32) + 1] += 1;
        }
        for i in 1..offsets.len() {
            if i % 1024 == 0 {
                timer.check()?;
            }
            offsets[i] += offsets[i - 1];
        }
        // Reverse fill makes each group stable without a second cursor array.
        let mut neighbors = vec![0; rows.len()];
        for (i, row) in rows.iter().rev().enumerate() {
            if i % 1024 == 0 {
                timer.check()?;
            }
            let end = &mut offsets[slot(row[col] as i32) + 1];
            *end -= 1;
            neighbors[*end] = row[1 - col] as i32;
        }
        offsets.rotate_left(1);
        offsets[groups] = rows.len();
        Ok(Self {
            keys,
            offsets,
            neighbors,
            value_min,
            value_max,
        })
    }

    fn get(&self, key: i32) -> &[i32] {
        let i = match &self.keys {
            Keys::Dense(min) => {
                let distance = i64::from(key) - i64::from(*min);
                if distance < 0 || distance >= (self.offsets.len() - 1) as i64 {
                    return &[];
                }
                distance as usize
            }
            Keys::Sparse(map) => match map.get(&key) {
                Some(&id) => id,
                None => return &[],
            },
        };
        &self.neighbors[self.offsets[i]..self.offsets[i + 1]]
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Shape {
    left_key: usize,
    right_key: usize,
    output: [usize; 3],
    filter: Vec<(usize, usize)>,
    membership: Option<[usize; 2]>,
}

fn variables(c: &CClause) -> Option<[u32; 2]> {
    match c.args.as_slice() {
        [CClauseArg::Var(x), CClauseArg::Var(y)] if x != y => Some([*x, *y]),
        _ => None,
    }
}

impl Shape {
    pub(crate) fn detect(rule: &CRule) -> Option<Self> {
        let [head] = rule.heads.as_slice() else {
            return None;
        };
        if !(2..=3).contains(&rule.body.len()) || !(2..=3).contains(&head.args.len()) {
            return None;
        }
        let [CBodyItem::Clause(first), CBodyItem::Clause(second), ..] = &rule.body[..] else {
            return None;
        };
        let left = variables(first)?;
        let right = variables(second)?;
        let right_key = right.iter().position(|id| left.contains(id))?;
        if left.contains(&right[1 - right_key]) {
            return None;
        }
        let left_key = left.iter().position(|&id| id == right[right_key])?;
        let slots = [left[0], left[1], right[1 - right_key]];
        let pos = |v: &u32| slots.iter().position(|id| id == v);
        let mut output = [0; 3];
        for (dest, expr) in output.iter_mut().zip(&head.args) {
            let (CExpr::Var(v) | CExpr::DerefVar(v)) = expr else {
                return None;
            };
            *dest = pos(v)?;
        }
        let mut filter = Vec::new();
        let mut membership = None;
        for (index, item) in rule.body.iter().enumerate() {
            let CBodyItem::Clause(c) = item else {
                return None;
            };
            if index == 2 {
                let [x, y] = variables(c)?;
                membership = Some([pos(&x)?, pos(&y)?]);
            }
            for cond in &c.conditions {
                let CCondition::If(CExpr::VarBinVar(CBinOp::Lt, a, b)) = cond else {
                    return None;
                };
                let (x, y) = (pos(a)?, pos(b)?);
                if index == 0 && (x == 2 || y == 2) {
                    return None;
                }
                filter.push((x, y));
            }
        }
        Some(Self {
            left_key,
            right_key,
            filter,
            membership,
            output,
        })
    }
}

fn snapshot<'a>(
    rel: &'a Relation,
    recent: bool,
    timer: RunTimer,
    buffer: &'a mut Option<Vec<Pair>>,
    stats: &mut JoinStats,
) -> Result<Option<&'a [Pair]>, EvalError> {
    #[cfg(feature = "specialized")]
    if !recent && let Relation::Packed(storage) = rel {
        use crate::eval::specialized::PackedType;
        if !matches!(
            storage.col_types.as_slice(),
            [PackedType::I32, PackedType::I32]
        ) {
            return Ok(None);
        }
        let (pairs, remainder) = storage.packed_data.as_chunks::<2>();
        if !remainder.is_empty() || pairs.len() != storage.len() {
            return Ok(None);
        }
        stats.packed_views += 1;
        return Ok(Some(pairs));
    }
    #[cfg(not(feature = "specialized"))]
    let _ = stats;
    if let Some(rows) = buffer {
        return Ok(Some(rows));
    }
    let ids = rel.recent_indices();
    let n = if recent { ids.len() } else { rel.len() };
    let mut rows = Vec::with_capacity(n);
    for (i, idx) in (0..n).map(|i| if recent { ids[i] } else { i }).enumerate() {
        if i % 1024 == 0 {
            timer.check()?;
        }
        let [Value::I32(a), Value::I32(b)] = rel.get(idx) else {
            return Ok(None);
        };
        rows.push([*a as u32, *b as u32]);
    }
    Ok(Some(buffer.insert(rows)))
}

/// Allocated on the calling thread's stack for precisely one stratum.
/// Reuse only the non-recursive side of a single two-input rule.
pub(super) struct Round {
    deferred: bool,
    static_side: Option<usize>,
    left: Option<Vec<Pair>>,
    seen_left: bool,
    right: Option<Adjacency>,
}

impl Round {
    pub(super) fn new(rules: &[&CRule], enabled: bool) -> Self {
        let mut result = Self {
            deferred: false,
            static_side: None,
            left: None,
            seen_left: false,
            right: None,
        };
        if enabled
            && let [rule] = rules
            && rule.join.is_some()
        {
            result.deferred = true;
            if let [CBodyItem::Clause(a), CBodyItem::Clause(b)] = rule.body.as_slice() {
                let name = &rule.heads[0].relation;
                result.static_side = match (&a.relation == name, &b.relation == name) {
                    (true, false) => Some(1),
                    (false, true) => Some(0),
                    _ => None,
                };
            }
        }
        result
    }

    pub(super) fn advance(&self, rel: &mut Relation) -> bool {
        if self.deferred {
            rel.advance_rows()
        } else {
            rel.advance()
        }
    }

    pub(super) fn restore(&self, engine: &mut Engine, rule: &CRule) {
        if self.deferred
            && let Some(rel) = engine.relations.get_mut(&rule.heads[0].relation)
            && !rel.recent_indices().is_empty()
        {
            rel.reindex_recent();
            engine.joins.stats.restored_indices += 1;
        }
    }
}

struct Probe<'a> {
    shape: &'a Shape,
    index: &'a Adjacency,
    membership: FxHashSet<[i32; 2]>,
    timer: RunTimer,
}

type Output = Vec<[i32; 3]>;

struct Scan {
    rows: Output,
    pruned: u64,
}

// Each pass adds private output buffers. Keep them in input order until
// every delta pass succeeds, then consume them directly without a merge copy.
#[derive(Default)]
struct Candidates {
    first: Output,
    rest: Vec<Output>,
    len: usize,
    slots: u64,
    peak: u64,
    pruned: u64,
}

impl Candidates {
    fn push(&mut self, Scan { rows, pruned }: Scan) {
        self.pruned += pruned;
        self.len += rows.len();
        if self.first.is_empty() {
            self.first = rows;
        } else if !rows.is_empty() {
            self.rest.push(rows);
        }
    }
}

impl Probe<'_> {
    fn scan(
        &self,
        part: Part<'_>,
        budget: usize,
        shared: Option<&AtomicUsize>,
    ) -> Result<Option<Scan>, EvalError> {
        let mut out = Vec::new();
        let mut pruned = 0;
        let plan = self.shape;
        for (i, pair) in part.left.iter().enumerate() {
            if i % 1024 == 0 {
                self.timer.check()?;
            }
            let [x, y] = pair.map(|v| v as i32);
            // Use the most favorable value on each side of a strict comparison.
            // The bounds cover every key and every fragment of a split row.
            if plan.filter.iter().any(|&(a, b)| {
                a == b || [x, y, self.index.value_min][a] >= [x, y, self.index.value_max][b]
            }) {
                pruned += 1;
                continue;
            }
            let mut neighbors = self.index.get([x, y][plan.left_key]);
            if i + 1 == part.left.len() && part.end != 0 {
                neighbors = &neighbors[..part.end];
            }
            if i == 0 {
                neighbors = &neighbors[part.skip..];
            }
            for (n, &z) in neighbors.iter().enumerate() {
                if n != 0 && n % 1024 == 0 {
                    self.timer.check()?;
                }
                let row = [x, y, z];
                if plan.filter.iter().any(|&(a, b)| row[a] >= row[b]) {
                    continue;
                }
                if let Some([a, b]) = plan.membership
                    && !self.membership.contains(&[row[a], row[b]])
                {
                    continue;
                }
                // Only filtered passes with more potential pairs than free
                // slots need tickets. The counter never publishes row data.
                if out.len() == budget
                    || shared.is_some_and(|used| used.fetch_add(1, Ordering::Relaxed) >= budget)
                {
                    return Ok(None);
                }
                out.push(plan.output.map(|j| row[j]));
            }
        }
        Ok(Some(Scan { rows: out, pruned }))
    }

    fn execute(
        &self,
        left: &[Pair],
        workers: usize,
        rows: &mut Candidates,
    ) -> Result<bool, EvalError> {
        let budget = MAX_OUTPUT - rows.len;
        if workers == 1 {
            let Some(out) = self.scan(Part::full(left), budget, None)? else {
                return Ok(false);
            };
            rows.push(out);
            return Ok(true);
        }
        let schedule = self.schedule(left, workers)?;
        let may_overflow = schedule.pairs > budget as u64;
        if may_overflow && self.shape.filter.is_empty() && self.shape.membership.is_none() {
            return Ok(false);
        }
        let used = AtomicUsize::new(0);
        let shared = may_overflow.then_some(&used);
        rows.slots += schedule.slots;
        rows.peak = rows.peak.max(schedule.slots.div_ceil(workers as u64));
        thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            let mut error = None;
            for part in schedule.parts {
                match thread::Builder::new()
                    .spawn_scoped(scope, move || self.scan(part, budget, shared))
                {
                    Ok(handle) => handles.push(handle),
                    Err(e) => {
                        error = Some(EvalError::JoinWorker(e.to_string()));
                        break;
                    }
                }
            }
            let mut complete = true;
            for handle in handles {
                match handle.join() {
                    Ok(Ok(Some(chunk))) => rows.push(chunk),
                    Ok(Ok(None)) => complete = false,
                    Ok(Err(e)) => error = Some(e),
                    Err(_) => error = Some(EvalError::JoinWorker("worker panicked".into())),
                }
            }
            if let Some(e) = error {
                Err(e)
            } else {
                Ok(complete)
            }
        })
    }
}

fn check_workers(workers: usize) -> Result<(), EvalError> {
    if !(1..=MAX_WORKERS).contains(&workers) {
        return Err(EvalError::JoinWorker("expected 1 to 32 workers".into()));
    }
    if cfg!(target_family = "wasm") && workers > 1 {
        return Err(EvalError::JoinWorker(
            "WASI requires a single worker".into(),
        ));
    }
    Ok(())
}

impl Engine {
    fn i32_join_relation(&self, name: &str) -> bool {
        self.column_types.get(name).is_some_and(|cols| {
            !cols.lattice && cols.names.iter().all(|col| col.as_deref() == Some("i32"))
        })
    }

    /// Select the compact i32 join path. Enabled by default. JIT routing comes first.
    pub fn set_compact_joins(&mut self, enabled: bool) {
        self.joins.enabled = enabled;
    }

    /// Maximum workers per eligible rule, including the serial case. Default 1.
    pub fn set_join_workers(&mut self, workers: usize) -> Result<(), EvalError> {
        check_workers(workers)?;
        self.joins.workers = workers;
        Ok(())
    }

    /// Counters for completed compact joins and capacity rejections.
    pub fn join_stats(&self) -> &JoinStats {
        &self.joins.stats
    }

    pub(super) fn binary_join(
        &mut self,
        rule: &CRule,
        recent: bool,
        round: &mut Round,
    ) -> Result<bool, EvalError> {
        let Some(plan) = &rule.join else {
            return Ok(false);
        };
        let head = &rule.heads[0];
        if !self.i32_join_relation(&head.relation) {
            return Ok(false);
        }
        let mut inputs = Vec::with_capacity(3);
        for item in &rule.body {
            let CBodyItem::Clause(c) = item else {
                return Ok(false);
            };
            if !self.i32_join_relation(&c.relation) {
                return Ok(false);
            }
            let Some(rel) = self.relations.get(&c.relation) else {
                return Ok(false);
            };
            if rel.len() > MAX_ROWS {
                self.joins.stats.capacity_fallbacks += 1;
                return Ok(false);
            }
            inputs.push(rel);
        }
        let mut rows = Candidates::default();
        let mut peak = 1;
        let mut sparse = 0;
        // A full evaluation has one pass. Delta passes select one recent
        // input at a time, preserving the generic evaluator's rule ordering.
        for step in 0..if recent { inputs.len() } else { 1 } {
            if recent && inputs[step].recent_indices().is_empty() {
                continue;
            }
            let mut temp_left = None;
            let static_left = round.static_side == Some(0) && !(recent && step == 0);
            let buffer = if static_left {
                &mut round.left
            } else {
                &mut temp_left
            };
            let Some(left) = snapshot(
                inputs[0],
                recent && step == 0,
                self.timer,
                buffer,
                &mut self.joins.stats,
            )?
            else {
                return Ok(false);
            };
            if static_left && std::mem::replace(&mut round.seen_left, true) {
                self.joins.stats.snapshot_reuses += 1;
            }
            let mut temp_right = None;
            let slot = if round.static_side == Some(1) && !(recent && step == 1) {
                &mut round.right
            } else {
                &mut temp_right
            };
            let index = if let Some(index) = slot {
                self.joins.stats.adjacency_reuses += 1;
                index
            } else {
                let mut buffer = None;
                let Some(right) = snapshot(
                    inputs[1],
                    recent && step == 1,
                    self.timer,
                    &mut buffer,
                    &mut self.joins.stats,
                )?
                else {
                    return Ok(false);
                };
                let index = Adjacency::new(right, plan.right_key, self.timer)?;
                self.joins.stats.adjacency_builds += 1;
                sparse += usize::from(matches!(index.keys, Keys::Sparse(_)));
                slot.insert(index)
            };
            let membership = if inputs.len() == 3 {
                let mut buffer = None;
                let Some(pairs) = snapshot(
                    inputs[2],
                    recent && step == 2,
                    self.timer,
                    &mut buffer,
                    &mut self.joins.stats,
                )?
                else {
                    return Ok(false);
                };
                let mut set = FxHashSet::default();
                set.reserve(pairs.len());
                for block in pairs.chunks(1024) {
                    self.timer.check()?;
                    set.extend(block.iter().map(|p| p.map(|v| v as i32)));
                }
                set
            } else {
                FxHashSet::default()
            };
            let probe = Probe {
                shape: plan,
                index,
                membership,
                timer: self.timer,
            };
            let workers = self
                .joins
                .workers
                .min((left.len() / ROWS_PER_WORKER).max(1));
            peak = peak.max(workers);
            if !probe.execute(left, workers, &mut rows)? {
                self.timer.check()?;
                self.joins.stats.capacity_fallbacks += 1;
                return Ok(false);
            }
        }
        self.timer.check()?;
        let stats = &mut self.joins.stats;
        stats.evaluations += 1;
        stats.parallel_evaluations += usize::from(peak > 1);
        stats.peak_workers = stats.peak_workers.max(peak);
        stats.sparse_indices += sparse;
        stats.pruned_probes = stats.pruned_probes.saturating_add(rows.pruned);
        stats.parallel_slots = stats.parallel_slots.saturating_add(rows.slots);
        stats.peak_partition_slots = stats.peak_partition_slots.max(rows.peak);
        let rows = rows
            .first
            .into_iter()
            .chain(rows.rest.into_iter().flatten());
        let dest = self
            .relations
            .get_mut(&head.relation)
            .expect("known join head");
        write_rows(dest, head.args.len(), rows);
        Ok(true)
    }
}

fn write_rows(dest: &mut Relation, width: usize, rows: impl Iterator<Item = [i32; 3]>) {
    #[cfg(feature = "specialized")]
    if let Relation::Packed(packed) = dest {
        for row in rows {
            packed.insert_packed_raw(&row.map(|v| v as u32)[..width]);
        }
        packed.ensure_interp_synced();
        return;
    }
    for row in rows {
        dest.insert(row[..width].iter().copied().map(Value::I32).collect());
    }
}
