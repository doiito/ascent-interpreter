//! Optional, engine-wide bounds on committed rows and pending rule output.
use super::*;
use hashbrown::HashTable;
use std::hash::{Hash, Hasher};
use std::mem::size_of;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Budget {
    max_rows: Option<usize>,
    max_bytes: Option<usize>,
    rows: usize,
    bytes: usize,
}

// Charge a logical copy for each value, including shared strings and nested
// payloads. Capacity, hash tables, host code and the compiler are separate.
fn value_bytes(value: &Value) -> Result<usize, EvalError> {
    let extra = match value {
        Value::Interned(..) => value.as_str().ok_or(EvalError::OpaquePayload)?.len(),
        Value::Custom(_) => return Err(EvalError::OpaquePayload),
        Value::Option(Some(v)) | Value::Dual(v) => value_bytes(v)?,
        Value::Tuple(items) => tuple_bytes(items)?,
        Value::Range { start, end, .. } => value_bytes(start)?.saturating_add(value_bytes(end)?),
        _ => 0,
    };
    Ok(size_of::<Value>().saturating_add(extra))
}

fn tuple_bytes(row: &[Value]) -> Result<usize, EvalError> {
    row.iter().try_fold(size_of::<Tuple>(), |size, value| {
        Ok(size.saturating_add(value_bytes(value)?))
    })
}

impl Budget {
    fn charge(&mut self, old: Option<&[Value]>, row: &[Value]) -> Result<(), EvalError> {
        let rows = self.rows.saturating_add(usize::from(old.is_none()));
        if let Some(limit) = self.max_rows
            && rows > limit
        {
            return Err(EvalError::RelationLimit {
                resource: "rows",
                limit,
            });
        }
        if let Some(limit) = self.max_bytes {
            let freed = old.map(tuple_bytes).transpose()?.unwrap_or(0);
            let bytes = self
                .bytes
                .saturating_sub(freed)
                .saturating_add(tuple_bytes(row)?);
            if bytes > limit {
                return Err(EvalError::RelationLimit {
                    resource: "bytes",
                    limit,
                });
            }
            self.bytes = bytes;
        }
        self.rows = rows;
        Ok(())
    }

    // For a lattice, only a winning candidate replaces the existing payload.
    pub(super) fn admit(
        &mut self,
        old: Option<&[Value]>,
        row: &[Value],
        lattice: bool,
    ) -> Result<bool, EvalError> {
        if let Some(previous) = old {
            if !lattice {
                return Ok(false);
            }
            let last = row.len() - 1;
            if previous[last]
                .lattice_join(&row[last])
                .is_none_or(|v| v == previous[last])
            {
                return Ok(false);
            }
        }
        self.charge(old, row)?;
        Ok(true)
    }
}

impl Engine {
    /// Bound total live rows and logical tuple bytes across every relation.
    /// Both limits are optional. Setting a limit checks existing contents first.
    /// A rejected configuration preserves the previous limits. While enabled,
    /// direct mutable relation access, JIT emission and compact joins are disabled.
    ///
    /// A row costs one tuple header plus its Value slots, nested payloads and
    /// string bytes. Opaque custom payloads require a row-only limit. This does
    /// not bound process memory, index capacity or allocations by host code.
    pub fn set_relation_limits(
        &mut self,
        max_rows: Option<usize>,
        max_bytes: Option<usize>,
    ) -> Result<(), EvalError> {
        if max_rows.is_none() && max_bytes.is_none() {
            self.budget = None;
            return Ok(());
        }
        self.materialize();
        let mut budget = Budget {
            max_rows,
            max_bytes,
            ..Budget::default()
        };
        for rel in self.relations.values() {
            for row in rel.iter_full() {
                budget.charge(None, row)?;
            }
        }
        self.budget = Some(budget);
        Ok(())
    }

    // Only called after deleting rows. Every remaining payload was admitted
    // previously, so its size is known and the totals can only decrease.
    pub(super) fn recount_after_delete(&mut self) {
        if let Some(budget) = &mut self.budget {
            budget.rows = 0;
            budget.bytes = 0;
            for rel in self.relations.values() {
                budget.rows += rel.len();
                if budget.max_bytes.is_some() {
                    for row in rel.iter_full() {
                        budget.bytes = budget
                            .bytes
                            .saturating_add(tuple_bytes(row).unwrap_or(usize::MAX));
                    }
                }
            }
        }
    }
}

// Keep offsets only. Rehashing reads immutable keys from the ordered row
// vector, avoiding a second copy of every tuple for duplicate suppression.
struct Pending {
    budget: Budget,
    keys: HashTable<usize>,
}

pub(super) struct Batch<'a> {
    rows: Vec<(&'a str, Tuple)>,
    pending: Option<Box<Pending>>,
}

impl<'a> Batch<'a> {
    pub(super) fn new(budget: Option<Budget>) -> Self {
        Self {
            rows: Vec::new(),
            pending: budget.map(|budget| {
                Box::new(Pending {
                    budget,
                    keys: HashTable::new(),
                })
            }),
        }
    }

    pub(super) fn push(
        &mut self,
        engine: &Engine,
        name: &'a str,
        row: Tuple,
    ) -> Result<(), EvalError> {
        engine.validate_row(name, &row)?;
        if let Some(pending) = &mut self.pending {
            let rel = &engine.relations[name];
            let lattice = rel.has_lattice_key();
            let key_len = row.len() - usize::from(lattice);
            let hash = |name: &str, key: &[Value]| {
                let mut hasher = rustc_hash::FxHasher::default();
                (name, key).hash(&mut hasher);
                hasher.finish()
            };
            let key = &row[..key_len];
            let code = hash(name, key);
            if let Some(&index) = pending.keys.find(code, |&i| {
                self.rows[i].0 == name && &self.rows[i].1[..key_len] == key
            }) {
                if pending
                    .budget
                    .admit(Some(&self.rows[index].1), &row, lattice)?
                {
                    self.rows[index].1 = row;
                }
                return Ok(());
            }
            if !pending
                .budget
                .admit(rel.existing_row(&row), &row, lattice)?
            {
                return Ok(());
            }
            pending.keys.insert_unique(code, self.rows.len(), |&i| {
                let (name, row) = &self.rows[i];
                let end = row.len() - usize::from(engine.relations[*name].has_lattice_key());
                hash(name, &row[..end])
            });
        }
        self.rows.push((name, row));
        Ok(())
    }

    pub(super) fn commit(self, engine: &mut Engine, source: SourceId) {
        for (name, row) in self.rows {
            engine
                .relations
                .get_mut(name)
                .expect("validated rule head")
                .insert_with_source(row, source);
        }
        if let Some(pending) = self.pending {
            engine.budget = Some(pending.budget);
        }
    }
}
