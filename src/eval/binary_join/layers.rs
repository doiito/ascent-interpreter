//! Parallel full passes over independent, non-recursive join strata.
#![forbid(unsafe_code)]

use super::super::{Stratification, profile};
use super::*;
use std::time::{Duration, Instant};

struct Task<'a> {
    plan: &'a Shape,
    left: &'a [Pair],
    right: &'a [Pair],
}

struct Completed {
    rows: Output,
    sparse: bool,
    elapsed: Duration,
}

impl Task<'_> {
    fn execute(
        self,
        timer: RunTimer,
        measure: bool,
        used: &AtomicUsize,
    ) -> Result<Option<Completed>, EvalError> {
        let start = measure.then(Instant::now);
        timer.check()?;
        let index = Adjacency::new(self.right, self.plan.right_key, timer)?;
        let probe = Probe {
            shape: self.plan,
            index: &index,
            membership: FxHashSet::default(),
            timer,
        };
        let rows = probe.scan(Part::full(self.left), MAX_OUTPUT, Some(used))?;
        Ok(rows.map(|rows| Completed {
            rows,
            sparse: matches!(index.keys, Keys::Sparse(_)),
            elapsed: start.map_or(Duration::ZERO, |s| s.elapsed()),
        }))
    }
}

// Join every worker even on spawn failure. Nothing borrowed from an Engine
// except immutable pairs is visible to worker threads.
fn collect(
    tasks: Vec<Task<'_>>,
    timer: RunTimer,
    measure: bool,
) -> Result<Option<Vec<Completed>>, EvalError> {
    let used = AtomicUsize::new(0);
    let counter = &used;
    thread::scope(|scope| {
        let mut pending = Vec::with_capacity(tasks.len());
        let mut failed = None;
        for task in tasks {
            match thread::Builder::new()
                .spawn_scoped(scope, move || task.execute(timer, measure, counter))
            {
                Ok(handle) => pending.push(handle),
                Err(e) => {
                    failed = Some(EvalError::JoinWorker(e.to_string()));
                    break;
                }
            }
        }
        let mut result = Vec::with_capacity(pending.len());
        for handle in pending {
            match handle.join() {
                Ok(Ok(rows)) => result.push(rows),
                Ok(Err(e)) => failed = Some(e),
                Err(_) => failed = Some(EvalError::JoinWorker("layer worker panicked".into())),
            }
        }
        if let Some(error) = failed {
            return Err(error);
        }
        timer.check()?;
        Ok(result.into_iter().collect())
    })
}

impl Engine {
    /// Set the maximum number of simultaneous independent interpreted strata.
    /// The default of one preserves serial dispatch. Never nests join workers.
    pub fn set_layer_workers(&mut self, workers: usize) -> Result<(), EvalError> {
        check_workers(workers)?;
        self.joins.layer_workers = workers;
        Ok(())
    }

    // A non-eligible layer is a barrier. Never skip ahead past it, even if
    // some later output appears independent of this batch.
    fn layer_width(&self, plan: &Stratification, start: usize) -> usize {
        let mut reads = FxHashSet::default();
        let mut writes = FxHashSet::default();
        let mut rows = 0usize;
        let mut width = 0;
        for key in start..plan.sccs.len().min(start + self.joins.layer_workers) {
            let [index] = plan.sccs[key].as_slice() else {
                break;
            };
            let rule = &plan.compiled[*index];
            let [CBodyItem::Clause(a), CBodyItem::Clause(b)] = rule.body.as_slice() else {
                break;
            };
            let inputs = &plan.scc_reads[key];
            let outputs = &plan.scc_writes[key];
            if rule.join.is_none()
                || !plan.scc_is_monotone[key]
                || !inputs.is_disjoint(outputs)
                || inputs.iter().any(|s| writes.contains(s.as_str()))
                || outputs
                    .iter()
                    .any(|s| reads.contains(s.as_str()) || writes.contains(s.as_str()))
                || !inputs.union(outputs).all(|s| self.i32_join_relation(s))
            {
                break;
            }
            let left = self.relations[&a.relation].len();
            let right = self.relations[&b.relation].len();
            rows = rows.saturating_add(left).saturating_add(right);
            if left == 0 || right == 0 || left.max(right) < ROWS_PER_WORKER || rows > MAX_ROWS {
                break;
            }
            reads.extend(inputs.iter().map(String::as_str));
            writes.extend(outputs.iter().map(String::as_str));
            width += 1;
        }
        width
    }

    pub(in crate::eval::engine) fn run_layers(
        &mut self,
        plan: &Stratification,
        start: usize,
    ) -> Result<usize, EvalError> {
        if !self.joins.enabled || self.budget.is_some() || self.max_iterations == 0 {
            return Ok(0);
        }
        #[cfg(all(
            feature = "jit-asm",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        if self.jit.is_some() {
            return Ok(0);
        }
        let width = self.layer_width(plan, start);
        if width < 2 {
            return Ok(0);
        }
        self.timer.check()?;
        for key in start..start + width {
            self.sync_layer(&plan.scc_reads[key], &plan.scc_writes[key]);
        }
        let mut buffers = vec![[None, None]; width];
        let mut tasks = Vec::with_capacity(width);
        for (offset, [l, r]) in buffers.iter_mut().enumerate() {
            let rule = &plan.compiled[plan.sccs[start + offset][0]];
            let [CBodyItem::Clause(a), CBodyItem::Clause(b)] = rule.body.as_slice() else {
                return Ok(0);
            };
            let Some(left) = snapshot(
                &self.relations[&a.relation],
                false,
                self.timer,
                l,
                &mut self.joins.stats,
            )?
            else {
                return Ok(0);
            };
            let Some(right) = snapshot(
                &self.relations[&b.relation],
                false,
                self.timer,
                r,
                &mut self.joins.stats,
            )?
            else {
                return Ok(0);
            };
            tasks.push(Task {
                plan: rule.join.as_ref().expect("validated join shape"),
                left,
                right,
            });
        }
        let Some(batch) = collect(tasks, self.timer, self.profile.is_some())? else {
            self.joins.stats.layer_capacity_fallbacks += 1;
            return Ok(0);
        };
        // All candidate rows have the verified shape and i32 type. Readers are
        // independent of every head, so no second delta pass can add a row.
        self.timer.check()?;
        for (offset, result) in batch.into_iter().enumerate() {
            let key = start + offset;
            let index = plan.sccs[key][0];
            let head = &plan.compiled[index].heads[0];
            let dest = self
                .relations
                .get_mut(&head.relation)
                .expect("validated destination");
            write_rows(dest, head.args.len(), result.rows.into_iter());
            dest.finish_input();
            for input in &plan.scc_reads[key] {
                self.relations
                    .get_mut(input)
                    .expect("validated input")
                    .finish_input();
            }
            self.joins.stats.sparse_indices += usize::from(result.sparse);
            if let Some(profile) = &mut self.profile {
                profile.strata.push(profile::StratumProfile {
                    stratum: key,
                    path: profile::ExecutionPath::Interpreter,
                    elapsed: result.elapsed,
                    failed: false,
                    rules: vec![profile::RuleProfile {
                        rule_index: index,
                        timing: Some(profile::RuleTiming {
                            attempts: 1,
                            elapsed: result.elapsed,
                        }),
                    }],
                });
            }
        }
        let stats = &mut self.joins.stats;
        stats.layer_batches += 1;
        stats.parallel_strata += width;
        stats.peak_layer_workers = stats.peak_layer_workers.max(width);
        stats.adjacency_builds += width;
        stats.evaluations += width;
        stats.peak_workers = stats.peak_workers.max(1);
        Ok(width)
    }
}
