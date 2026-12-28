//! Divide the ordered probe stream, including cuts inside a neighbor range.
#![forbid(unsafe_code)]

use super::{EvalError, Pair, Probe};

const BLOCK: usize = 256;

/// The first and last rows can be partial. A zero end consumes the last
/// row in full. Adjacent parts never visit the same pair.
#[derive(Clone, Copy)]
pub(super) struct Part<'a> {
    pub left: &'a [Pair],
    pub skip: usize,
    pub end: usize,
}

impl<'a> Part<'a> {
    pub fn full(left: &'a [Pair]) -> Self {
        Self {
            left,
            skip: 0,
            end: 0,
        }
    }
}

pub(super) struct Schedule<'a> {
    pub parts: Vec<Part<'a>>,
    pub slots: u64,
    pub pairs: u64,
}

impl Probe<'_> {
    pub(super) fn schedule<'a>(
        &self,
        left: &'a [Pair],
        workers: usize,
    ) -> Result<Schedule<'a>, EvalError> {
        // At most 2^20 rows per input. A Cartesian product can exceed usize
        // on 32-bit builds. Charge one slot for a miss to balance empty scans.
        let degree = |row: &Pair| self.index.get(row[self.shape.left_key] as i32).len() as u64;
        let mut slots = 0;
        let mut pairs = 0;
        let mut ends = Vec::with_capacity(left.len().div_ceil(BLOCK));
        for block in left.chunks(BLOCK) {
            self.timer.check()?;
            for row in block {
                let n = degree(row);
                pairs += n;
                slots += n.max(1);
            }
            ends.push(slots);
        }

        let mut parts = Vec::with_capacity(workers);
        let (mut start, mut skip) = (0, 0);
        for cut in 1..workers {
            self.timer.check()?;
            let target = slots * cut as u64 / workers as u64;
            let block = ends.partition_point(|&end| end <= target);
            let mut offset = target - if block == 0 { 0 } else { ends[block - 1] };
            let mut row = block * BLOCK;
            loop {
                let weight = degree(&left[row]).max(1);
                if offset < weight {
                    break;
                }
                offset -= weight;
                row += 1;
            }
            parts.push(Part {
                left: &left[start..row + usize::from(offset != 0)],
                skip,
                end: offset as usize,
            });
            start = row;
            skip = offset as usize;
        }
        parts.push(Part {
            left: &left[start..],
            skip,
            end: 0,
        });
        Ok(Schedule {
            parts,
            slots,
            pairs,
        })
    }
}
