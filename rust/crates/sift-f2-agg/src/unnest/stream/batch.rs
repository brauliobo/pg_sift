//! Rows of whole facts, copied out of the scan so that another thread can fold them.

use super::cells::{Groups, KeyReader, Stop};
use super::outer::OuterBatch;
use super::slice::{InputRow, StreamSlice};
use super::{MAX_AGGS, Scores, StreamRow, StreamShape, Words, bits, has_bit, set_bit};
use crate::unnest::parallel_streams::{copy_bits_shifted, hash_key, same_key};
use core::ops::Range;
use sift_vec::{VEC_LEN, VEC_WORDS};

type Bitmap = [u64; VEC_WORDS];

#[derive(Debug)]
struct KeyColumn {
    words: Vec<i64>,
    valid: Bitmap,
}

/// The copied rows, without gaps.
#[derive(Debug)]
pub(crate) struct BatchRows {
    keys: Vec<KeyColumn>,
    scores: Vec<Vec<f64>>,
    takes: [Bitmap; MAX_AGGS],
    /// The first row of each fact.
    pub(crate) facts: Vec<usize>,
    pub(crate) len: usize,
    last_id: Option<i64>,
}

impl BatchRows {
    fn new(shape: &StreamShape) -> Self {
        let column = |_| KeyColumn { words: vec![0; VEC_LEN], valid: [0; VEC_WORDS] };
        let scores = |agg| if shape.folding.is_average(agg) { vec![0.0; VEC_LEN] } else { Vec::new() };
        Self {
            keys: (0..shape.nkeys).map(column).collect(),
            scores: (0..shape.folding.count).map(scores).collect(),
            takes: [[0; VEC_WORDS]; MAX_AGGS],
            facts: Vec::with_capacity(VEC_LEN),
            len: 0,
            last_id: None,
        }
    }

    fn clear(&mut self) {
        self.keys.iter_mut().for_each(|key| key.valid = [0; VEC_WORDS]);
        self.takes = [[0; VEC_WORDS]; MAX_AGGS];
        self.facts.clear();
        self.len = 0;
    }

    pub(crate) fn ends_with(&self, id: Option<i64>) -> bool {
        self.len > 0 && self.last_id == id
    }

    pub(crate) fn fact(&self, at: usize) -> Range<usize> {
        self.facts[at]..self.facts.get(at + 1).map_or(self.len, |&next| next)
    }

    /// Copies the rows of the runs; the first of them may go on with the last fact.
    pub(crate) fn append(&mut self, slice: &StreamSlice<'_>, runs: Range<usize>) {
        let (Some(first), Some(last)) = (slice.runs.get(runs.start), slice.runs.get(runs.end - 1)) else {
            return;
        };
        let (base, skip) = (self.len, usize::from(self.ends_with(first.id)));
        self.facts.extend(slice.runs[runs.clone()].iter().skip(skip).map(|run| base + run.start - first.start));
        self.last_id = last.id;
        let rows = &slice.rows[first.start..slice.end(runs.end - 1)];
        self.len = base + rows.len();
        for (to, from) in self.keys.iter_mut().zip(&slice.keys) {
            for (at, &row) in rows.iter().enumerate() {
                if let Some(word) = from.int_at(usize::from(row)) {
                    to.words[base + at] = word;
                    set_bit(&mut to.valid, base + at);
                }
            }
        }
        for (agg, (to, from)) in self.scores.iter_mut().zip(&slice.scores).enumerate() {
            for (at, &row) in rows.iter().enumerate() {
                if has_bit(&slice.takes[agg], usize::from(row)) {
                    set_bit(&mut self.takes[agg], base + at);
                    if let Some(&score) = from.get(usize::from(row)) {
                        to[base + at] = score;
                    }
                }
            }
        }
    }

    /// Moves the rows from `start` on to an empty batch, as one fact.
    fn split_off(&mut self, start: usize, to: &mut Self) {
        let len = self.len - start;
        if len == 0 {
            return;
        }
        for (to, from) in to.keys.iter_mut().zip(&self.keys) {
            to.words[..len].copy_from_slice(&from.words[start..self.len]);
            copy_bits_shifted(&mut to.valid, &from.valid, start, len);
        }
        for (to, from) in to.scores.iter_mut().zip(&self.scores).filter(|(_, from)| !from.is_empty()) {
            to[..len].copy_from_slice(&from[start..self.len]);
        }
        for (to, from) in to.takes.iter_mut().zip(&self.takes) {
            copy_bits_shifted(to, from, start, len);
        }
        to.facts.push(0);
        (to.len, to.last_id) = (len, self.last_id);
        self.len = start;
        self.facts.pop();
    }

    fn valid(&self, row: usize) -> u32 {
        self.keys
            .iter()
            .enumerate()
            .fold(0, |valid, (key, column)| valid | u32::from(has_bit(&column.valid, row)) << key)
    }

    /// The keys of a row, for the ones that `valid` names.
    fn words(&self, row: usize, valid: u32) -> Words {
        let mut words = [0; _];
        bits(u64::from(valid)).for_each(|key| words[key] = self.keys[key].words[row]);
        words
    }

    /// The aggregates that count a row, and the numbers they average.
    #[inline]
    fn takes(&self, row: usize) -> (u32, Scores) {
        let (mut takes, mut scores) = (0, [0.0; _]);
        for (agg, column) in self.scores.iter().enumerate() {
            if has_bit(&self.takes[agg], row) {
                takes |= 1 << agg;
                if let Some(&score) = column.get(row) {
                    scores[agg] = score;
                }
            }
        }
        (takes, scores)
    }

    fn numbered(&self, row: usize) -> InputRow<u16> {
        let (takes, scores) = self.takes(row);
        InputRow { key: row as u16, valid: self.valid(row), takes, scores }
    }

    pub(crate) fn row(&self, row: usize) -> InputRow {
        let InputRow { valid, takes, scores, .. } = self.numbered(row);
        InputRow { key: self.words(row, valid), valid, takes, scores }
    }
}

/// Reads keys that are the number of a row.
impl KeyReader<u16> for BatchRows {
    #[inline]
    fn same(&self, a: &u16, b: &u16, compare: u32) -> bool {
        same_key(compare, |key| self.keys[key].words[usize::from(*a)] == self.keys[key].words[usize::from(*b)])
    }

    #[inline]
    fn hash(&self, row: &u16, valid: u32, compare: u32) -> u64 {
        hash_key(valid, compare, |key| self.keys[key].words[usize::from(*row)])
    }
}

/// How a fact that does not fit in one batch goes on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Piece {
    First,
    Middle,
    Last,
}

/// What a thread found out about a fact.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Folded {
    /// Its groups end here within the groups of the batch.
    Until(usize),
    /// It has more groups than the thread can hold.
    TooMany,
}

/// Rows and, once a thread has folded them, their groups.
#[derive(Debug)]
pub(crate) struct StreamBatch {
    pub(crate) rows: BatchRows,
    /// The piece of a long fact and its place in the order of all pieces.
    pub(crate) piece: Option<(Piece, u64)>,
    pub(crate) folded: Vec<Folded>,
    pub(crate) groups: Vec<StreamRow<u16>>,
    /// The groups of a long fact whose last piece this is.
    pub(crate) long_groups: Vec<StreamRow<Words>>,
    pub(crate) outer: Option<OuterBatch>,
    pub(crate) rejected: bool,
}

impl StreamBatch {
    pub(crate) fn new(shape: &StreamShape, outer: Option<OuterBatch>) -> Self {
        Self {
            rows: BatchRows::new(shape),
            piece: None,
            folded: Vec::with_capacity(VEC_LEN),
            groups: Vec::with_capacity(shape.arms.len() * VEC_LEN),
            long_groups: Vec::new(),
            outer,
            rejected: false,
        }
    }

    /// The memory of a batch, without that of the outer groups.
    pub(crate) const fn bytes(shape: &StreamShape) -> usize {
        let columns = shape.nkeys + shape.folding.count;
        size_of::<Self>()
            + shape.arms.len() * VEC_LEN * size_of::<StreamRow<u16>>()
            + VEC_LEN * 8 * (columns + 2)
            + columns * (VEC_WORDS * 8 + 128)
    }

    pub(crate) fn clear(&mut self) {
        self.rows.clear();
        self.piece = None;
        self.folded.clear();
        self.groups.clear();
        self.long_groups.clear();
        self.rejected = false;
    }

    /// Leaves only whole facts here and moves the last one to `next`, because the scan may go on with it.
    pub(crate) fn keep_whole_facts(&mut self, next: &mut Self) {
        if let Some(&start) = self.rows.facts.last() {
            self.rows.split_off(start, &mut next.rows);
        }
    }

    pub(crate) fn fold(&mut self, shape: &StreamShape, groups: &mut Groups<u16>) {
        if let Some(outer) = &mut self.outer {
            outer.reset();
        }
        for at in 0..self.rows.facts.len() {
            let result = self.fold_fact(shape, groups, at);
            groups.reset();
            match result {
                Ok(()) => self.folded.push(Folded::Until(self.groups.len())),
                Err(Stop::Full) => self.folded.push(Folded::TooMany),
                Err(Stop::Inexact) => {
                    self.rejected = true;
                    return;
                }
            }
        }
    }

    fn fold_fact(&mut self, shape: &StreamShape, groups: &mut Groups<u16>, at: usize) -> Result<(), Stop> {
        let rows = &self.rows;
        for row in rows.fact(at) {
            groups.add(shape, rows, &rows.numbered(row), None)?;
        }
        groups.roll_up(shape, rows, None)?;
        if let Some(outer) = &mut self.outer {
            outer.begin_fact(groups.len());
        }
        for group in groups.finished(&shape.folding) {
            if let Some(outer) = &mut self.outer {
                outer.add(&group, |key| rows.keys[key].words[usize::from(group.key)], at as u16 + 1);
            }
            self.groups.push(group);
        }
        Ok(())
    }
}

impl StreamRow<u16> {
    /// The group with its keys, read from the rows it was made of.
    pub(crate) fn with_words(&self, rows: &BatchRows) -> StreamRow<Words> {
        let &Self { arm, key, key_valid, values, values_valid } = self;
        StreamRow { arm, key: rows.words(usize::from(key), key_valid), key_valid, values, values_valid }
    }
}
