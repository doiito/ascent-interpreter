//! Lazy reverse dependencies for incremental scheduling.
#![forbid(unsafe_code)]

use super::{EvalError, FxHashMap, FxHashSet, RunTimer, Stratification};

#[derive(Clone, Debug, Default)]
struct Access {
    readers: Vec<usize>,
    writers: Vec<usize>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Index(FxHashMap<String, Access>);

impl Index {
    fn build(plan: &Stratification) -> Self {
        let mut result = Self::default();
        for (id, reads) in plan.scc_reads.iter().enumerate() {
            for name in reads {
                result.0.entry(name.clone()).or_default().readers.push(id);
            }
            for name in &plan.scc_writes[id] {
                result.0.entry(name.clone()).or_default().writers.push(id);
            }
        }
        result
    }
}

#[derive(Default)]
struct Work {
    // A monotone layer may be upgraded once if another input is later invalidated.
    states: FxHashMap<usize, bool>,
    pending: Vec<(usize, bool)>,
}

impl Work {
    fn enqueue(&mut self, id: usize, rebuild: bool) {
        match self.states.get(&id) {
            Some(true) => return,
            Some(false) if !rebuild => return,
            _ => {}
        }
        self.states.insert(id, rebuild);
        self.pending.push((id, rebuild));
    }
}

impl Stratification {
    pub(super) fn affected<'a>(
        &'a self,
        dirty: &[&str],
        retracted: &[&str],
        timer: RunTimer,
    ) -> Result<(Vec<usize>, FxHashSet<&'a str>), EvalError> {
        let index = self.dependencies.get_or_init(|| Index::build(self));
        timer.check()?;
        let mut work = Work::default();
        for (inputs, removed) in [(retracted, true), (dirty, false)] {
            for name in inputs {
                if let Some(access) = index.0.get(*name) {
                    for &id in &access.readers {
                        work.enqueue(id, removed || !self.scc_is_monotone[id]);
                    }
                }
            }
        }
        let mut rebuild = FxHashSet::default();
        while let Some((id, invalidate)) = work.pending.pop() {
            timer.check()?;
            if !invalidate && work.states[&id] {
                continue;
            }
            for output in &self.scc_writes[id] {
                let access = &index.0[output];
                // A clear discards every producer's rows, including facts
                // from earlier layers and rules with additional outputs.
                if invalidate && rebuild.insert(output.as_str()) {
                    for &writer in &access.writers {
                        work.enqueue(writer, true);
                    }
                }
                for &reader in &access.readers {
                    work.enqueue(reader, invalidate || !self.scc_is_monotone[reader]);
                }
            }
        }
        let mut layers: Vec<_> = work.states.into_keys().collect();
        layers.sort_unstable();
        Ok((layers, rebuild))
    }
}
