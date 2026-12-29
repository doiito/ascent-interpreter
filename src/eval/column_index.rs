//! Full interpreter indices are built on first use. A shared lookup can
//! initialize a column, while row changes require exclusive relation access.

use rustc_hash::FxHashMap;
use std::hash::Hash;
use std::sync::OnceLock;

#[derive(Debug, Clone)]
pub(crate) struct ColumnIndices<K> {
    columns: Vec<OnceLock<FxHashMap<K, Vec<usize>>>>,
}

impl<K: Clone + Eq + Hash> ColumnIndices<K> {
    pub(crate) fn new(arity: usize, lattice: bool) -> Self {
        let mut columns = vec![OnceLock::new(); arity];
        // A winning lattice update moves a row to the end of its new bucket.
        // Scanning rows later would lose this order.
        if lattice && let Some(last) = columns.last_mut() {
            *last = OnceLock::from(FxHashMap::default());
        }
        Self { columns }
    }

    pub(crate) fn initialized(&self) -> usize {
        self.columns
            .iter()
            .filter(|cell| cell.get().is_some())
            .count()
    }

    pub(crate) fn append(&mut self, tuple: &[K], row: usize) {
        for (cell, value) in self.columns.iter_mut().zip(tuple) {
            if let Some(map) = cell.get_mut() {
                map.entry(value.clone()).or_default().push(row);
            }
        }
    }

    pub(crate) fn replace_lattice(&mut self, old: &K, new: K, row: usize) {
        let map = self
            .columns
            .last_mut()
            .and_then(OnceLock::get_mut)
            .expect("lattice value index");
        if let Some(rows) = map.get_mut(old) {
            rows.retain(|&i| i != row);
        }
        map.entry(new).or_default().push(row);
    }

    pub(crate) fn lookup(&self, data: &[K], col: usize, key: &K) -> &[usize] {
        let Some(cell) = self.columns.get(col) else {
            return &[];
        };
        let map = cell.get_or_init(|| {
            let mut map = FxHashMap::default();
            for (row, tuple) in data.chunks_exact(self.columns.len()).enumerate() {
                map.entry(tuple[col].clone())
                    .or_insert_with(Vec::new)
                    .push(row);
            }
            map
        });
        map.get(key).map_or(&[], Vec::as_slice)
    }
}
