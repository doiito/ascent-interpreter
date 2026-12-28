//! Bounded i32 equijoins over immutable, rule-local snapshots.
#![forbid(unsafe_code)]

use super::{
    CBodyItem, CClause, CClauseArg, CCondition, CRule, Engine, EvalError, FxHashMap, FxHashSet,
    Relation, RunTimer, Value,
};
use crate::eval::compiled::{CBinOp, CExpr};
use std::thread;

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
    pub sparse_indices: usize,
    pub capacity_fallbacks: usize,
    /// Actual constructions, including work discarded on capacity rejection.
    pub adjacency_builds: usize,
    pub adjacency_reuses: usize,
    pub snapshot_reuses: usize,
    /// Generic probes that needed the deferred index after routing declined.
    pub restored_indices: usize,
}

#[derive(Debug)]
pub(super) struct Config {
    pub enabled: bool,
    pub workers: usize,
    pub stats: JoinStats,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            workers: 1,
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
}

impl Adjacency {
    fn new(rows: &[[i32; 2]], col: usize, timer: RunTimer) -> Result<Self, EvalError> {
        let (mut lo, mut hi) = (i32::MAX, i32::MIN);
        for (i, row) in rows.iter().enumerate() {
            if i % 1024 == 0 {
                timer.check()?;
            }
            lo = lo.min(row[col]);
            hi = hi.max(row[col]);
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
                slots.entry(row[col]).or_insert(id);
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
            offsets[slot(row[col]) + 1] += 1;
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
            let end = &mut offsets[slot(row[col]) + 1];
            *end -= 1;
            neighbors[*end] = row[1 - col];
        }
        offsets.rotate_left(1);
        offsets[groups] = rows.len();
        Ok(Self {
            keys,
            offsets,
            neighbors,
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

fn snapshot(
    rel: &Relation,
    recent: bool,
    timer: RunTimer,
) -> Result<Option<Vec<[i32; 2]>>, EvalError> {
    let ids = rel.recent_indices();
    let n = if recent { ids.len() } else { rel.len() };
    let mut rows = Vec::with_capacity(n);
    for (i, idx) in (0..n).map(|i| if recent { ids[i] } else { i }).enumerate() {
        if i % 1024 == 0 {
            timer.check()?;
        }
        let tuple = rel.get(idx);
        let [Value::I32(a), Value::I32(b)] = tuple else {
            return Ok(None);
        };
        rows.push([*a, *b]);
    }
    Ok(Some(rows))
}

/// Allocated on the calling thread's stack for precisely one stratum.
/// Reuse only the non-recursive side of a single two-input rule.
pub(super) struct Round {
    deferred: bool,
    static_side: Option<usize>,
    left: Option<Vec<[i32; 2]>>,
    right: Option<Adjacency>,
}

impl Round {
    pub(super) fn new(rules: &[&CRule], enabled: bool) -> Self {
        let mut result = Self {
            deferred: false,
            static_side: None,
            left: None,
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

impl Probe<'_> {
    fn scan(&self, left: &[[i32; 2]], budget: usize) -> Result<Option<Output>, EvalError> {
        let mut out = Vec::new();
        let plan = self.shape;
        for (i, &[x, y]) in left.iter().enumerate() {
            if i % 1024 == 0 {
                self.timer.check()?;
            }
            let key = [x, y][plan.left_key];
            for (n, &z) in self.index.get(key).iter().enumerate() {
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
                if out.len() == budget {
                    return Ok(None);
                }
                out.push(plan.output.map(|j| row[j]));
            }
        }
        Ok(Some(out))
    }

    fn execute(
        &self,
        left: &[[i32; 2]],
        workers: usize,
        budget: usize,
    ) -> Result<Option<Output>, EvalError> {
        if workers == 1 {
            return self.scan(left, budget);
        }
        thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            let mut error = None;
            for chunk in left.chunks(left.len().div_ceil(workers)) {
                match thread::Builder::new()
                    .spawn_scoped(scope, move || self.scan(chunk, budget / workers))
                {
                    Ok(handle) => handles.push(handle),
                    Err(e) => {
                        error = Some(EvalError::JoinWorker(e.to_string()));
                        break;
                    }
                }
            }
            // Always join every worker. Merge by chunk, never by completion order.
            let mut merged = Some(Vec::new());
            for handle in handles {
                match handle.join() {
                    Ok(Ok(Some(rows))) => {
                        if let Some(out) = &mut merged {
                            out.extend(rows)
                        }
                    }
                    Ok(Ok(None)) => merged = None,
                    Ok(Err(e)) => error = Some(e),
                    Err(_) => error = Some(EvalError::JoinWorker("worker panicked".into())),
                }
            }
            if let Some(e) = error {
                Err(e)
            } else {
                Ok(merged)
            }
        })
    }
}

impl Engine {
    /// Select the compact i32 join path. Enabled by default. JIT routing comes first.
    pub fn set_compact_joins(&mut self, enabled: bool) {
        self.joins.enabled = enabled;
    }

    /// Maximum workers per eligible rule, including the serial case. Default 1.
    pub fn set_join_workers(&mut self, workers: usize) -> Result<(), EvalError> {
        if !(1..=MAX_WORKERS).contains(&workers) {
            return Err(EvalError::JoinWorker("expected 1 to 32 workers".into()));
        }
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
        let eligible = |name: &str| {
            self.column_types
                .get(name)
                .is_some_and(|cols| cols.iter().all(|col| col.as_deref() == Some("i32")))
                && !matches!(self.relations.get(name),Some(Relation::Generic(rel)) if rel.is_lattice)
        };
        if !eligible(&head.relation) {
            return Ok(false);
        }
        let mut inputs = Vec::with_capacity(3);
        for item in &rule.body {
            let CBodyItem::Clause(c) = item else {
                return Ok(false);
            };
            if !eligible(&c.relation) {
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
        let mut rows = Vec::new();
        let mut peak = 1;
        let mut sparse = 0;
        // A full evaluation has one pass. Delta passes select one recent
        // input at a time, preserving the generic evaluator's rule ordering.
        for step in 0..if recent { inputs.len() } else { 1 } {
            if recent && inputs[step].recent_indices().is_empty() {
                continue;
            }
            let read = |idx: usize| snapshot(inputs[idx], recent && step == idx, self.timer);
            let mut temp_left = None;
            let left = if round.static_side == Some(0) && !(recent && step == 0) {
                &mut round.left
            } else {
                &mut temp_left
            };
            let left = if let Some(rows) = left {
                self.joins.stats.snapshot_reuses += 1;
                rows
            } else {
                let Some(rows) = read(0)? else {
                    return Ok(false);
                };
                left.insert(rows)
            };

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
                let Some(right) = read(1)? else {
                    return Ok(false);
                };
                let index = Adjacency::new(&right, plan.right_key, self.timer)?;
                self.joins.stats.adjacency_builds += 1;
                sparse += usize::from(matches!(index.keys, Keys::Sparse(_)));
                slot.insert(index)
            };
            let membership = if inputs.len() == 3 {
                let Some(pairs) = read(2)? else {
                    return Ok(false);
                };
                let mut set = FxHashSet::default();
                set.reserve(pairs.len());
                for block in pairs.chunks(1024) {
                    self.timer.check()?;
                    set.extend(block.iter().copied());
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
            let Some(output) = probe.execute(left, workers, MAX_OUTPUT - rows.len())? else {
                self.timer.check()?;
                self.joins.stats.capacity_fallbacks += 1;
                return Ok(false);
            };
            rows.extend(output);
        }
        self.timer.check()?;
        let stats = &mut self.joins.stats;
        stats.evaluations += 1;
        stats.parallel_evaluations += usize::from(peak > 1);
        stats.peak_workers = stats.peak_workers.max(peak);
        stats.sparse_indices += sparse;
        let dest = self
            .relations
            .get_mut(&head.relation)
            .expect("known join head");
        let width = head.args.len();
        #[cfg(feature = "specialized")]
        if let Relation::Packed(packed) = dest {
            for row in rows {
                packed.insert_packed_raw(&row.map(|v| v as u32)[..width]);
            }
            packed.ensure_interp_synced();
            return Ok(true);
        }
        for row in rows {
            dest.insert(row[..width].iter().copied().map(Value::I32).collect());
        }
        Ok(true)
    }
}
