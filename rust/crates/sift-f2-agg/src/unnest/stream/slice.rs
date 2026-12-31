//! The rows that one step of the scan delivers.

use super::{MAX_AGGS, Scores, StreamShape, Words, bits, has_bit};
use sift_vec::{ColVec, VEC_WORDS};

/// A row with its keys, the aggregates that count it, and the numbers they average.
#[derive(Clone, Copy, Debug)]
pub(crate) struct InputRow<K = Words> {
    pub(crate) key: K,
    pub(crate) valid: u32,
    pub(crate) takes: u32,
    pub(crate) scores: Scores,
}

/// The rows of a fact within a slice: from `start` to the start of the next one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Run {
    pub(crate) id: Option<i64>,
    pub(crate) start: usize,
}

/// The active rows of a slice, with the columns of the widest arm.
#[derive(Debug)]
pub struct StreamSlice<'a> {
    pub(crate) keys: Vec<ColVec<'a>>,
    /// Empty for an aggregate that only counts.
    pub(crate) scores: Vec<&'a [f64]>,
    /// The rows that each aggregate counts.
    pub(crate) takes: [[u64; VEC_WORDS]; MAX_AGGS],
    pub(crate) rows: Vec<u16>,
    pub(crate) runs: Vec<Run>,
}

impl<'a> StreamSlice<'a> {
    pub fn new(
        shape: &StreamShape,
        active: &[u64; VEC_WORDS],
        keys: Vec<ColVec<'a>>,
        scores: Vec<&'a [f64]>,
        takes: [[u64; VEC_WORDS]; MAX_AGGS],
    ) -> Self {
        let ids = &keys[shape.id];
        let mut rows = Vec::with_capacity(active.iter().map(|w| w.count_ones() as usize).sum());
        let mut runs: Vec<Run> = Vec::new();
        for (at, &word) in active.iter().enumerate() {
            for bit in bits(word) {
                let row = at * 64 + bit;
                let id = ids.int_at(row);
                if runs.last().is_none_or(|run| run.id != id) {
                    runs.push(Run { id, start: rows.len() });
                }
                rows.push(row as u16);
            }
        }
        Self { keys, scores, takes, rows, runs }
    }

    /// The end of a run within the rows.
    pub(crate) fn end(&self, run: usize) -> usize {
        self.runs.get(run + 1).map_or(self.rows.len(), |next| next.start)
    }

    #[inline]
    pub(crate) fn row(&self, row: usize) -> InputRow {
        let mut out = InputRow { key: [0; _], valid: 0, takes: 0, scores: [0.0; _] };
        for (key, column) in self.keys.iter().enumerate() {
            if let Some(word) = column.int_at(row) {
                out.key[key] = word;
                out.valid |= 1 << key;
            }
        }
        for (agg, scores) in self.scores.iter().enumerate() {
            if has_bit(&self.takes[agg], row) {
                out.takes |= 1 << agg;
                if let Some(&score) = scores.get(row) {
                    out.scores[agg] = score;
                }
            }
        }
        out
    }
}
