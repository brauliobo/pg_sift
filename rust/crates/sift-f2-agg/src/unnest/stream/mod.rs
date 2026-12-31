//! Several aggregate queries over the same unnested rows, folded in one scan: each query is an arm.
//!
//! A fact is a run of rows with the same id. Its groups are kept only until it ends, then they go to the outer query.

pub mod batch;
pub mod cells;
pub mod crew;
pub mod fold;
pub mod outer;
pub mod slice;

use cells::Stop;
use sift_abi::acc::Acc;
use sift_abi::float::NanRule;

/// The most keys and the most arms: one bit of a mask each.
pub const MAX_KEYS: usize = u32::BITS as usize;
/// The most aggregates of an arm.
pub const MAX_AGGS: usize = 8;
/// The highest exponent bin with which a sum of `float8` still cannot overflow.
const SAFE_TOP: i32 = 79;

pub type Words = [i64; MAX_KEYS];
pub type Scores = [f64; MAX_AGGS];
pub type Sums = [Acc; MAX_AGGS];

/// The positions of the bits of a mask, lowest first.
#[inline]
pub(crate) fn bits(mask: u64) -> impl Iterator<Item = usize> {
    core::iter::successors((mask != 0).then_some(mask), |m| Some(m & (m - 1)).filter(|&m| m != 0))
        .map(|m| m.trailing_zeros() as usize)
}

#[inline]
pub(crate) fn has_bit(words: &[u64], at: usize) -> bool {
    words[at >> 6] >> (at & 63) & 1 != 0
}

#[inline]
pub(crate) fn set_bit(words: &mut [u64], at: usize) {
    words[at >> 6] |= 1 << (at & 63);
}

/// The aggregates that every arm computes: counts and averages of `float8`.
#[derive(Clone, Copy, Debug)]
pub struct Folding {
    pub count: usize,
    /// The aggregates that are averages.
    pub averages: u32,
    /// The rows after which an average is no longer exact.
    pub max_rows: i64,
}

impl Folding {
    #[inline]
    pub const fn is_average(&self, agg: usize) -> bool {
        self.averages >> agg & 1 != 0
    }

    const fn exact(&self, sum: &Acc) -> Result<(), Stop> {
        if sum.fsum_top() < SAFE_TOP && sum.fsum_rows() < self.max_rows { Ok(()) } else { Err(Stop::Inexact) }
    }

    #[inline]
    pub(crate) fn add(&self, sums: &mut Sums, takes: u32, scores: &Scores) -> Result<(), Stop> {
        for agg in bits(u64::from(takes)) {
            sums[agg].n += 1;
            if self.is_average(agg) {
                sums[agg].add_f64(scores[agg], NanRule::default());
                self.exact(&sums[agg])?;
            }
        }
        Ok(())
    }

    #[inline]
    pub(crate) fn merge(&self, into: &mut Sums, from: &Sums) -> Result<(), Stop> {
        for (agg, (into, from)) in into.iter_mut().zip(from).enumerate().take(self.count) {
            if !self.is_average(agg) {
                into.n += from.n;
            } else if from.fsum_rows() != 0 {
                into.fsum_merge(from, NanRule::default());
                self.exact(into)?;
            }
        }
        Ok(())
    }

    /// The results as datums, and which of them are not null.
    pub(crate) fn finish(&self, sums: &Sums) -> ([usize; MAX_AGGS], u32) {
        let (mut values, mut valid) = ([0; MAX_AGGS], 0);
        for (agg, (value, sum)) in values.iter_mut().zip(sums).enumerate().take(self.count) {
            if !self.is_average(agg) {
                *value = sum.n as usize;
            } else if sum.fsum_rows() > 0 {
                *value = ((sum.fsum_total() + 0.0) / sum.fsum_rows() as f64).to_bits() as usize;
            } else {
                continue;
            }
            valid |= 1 << agg;
        }
        (values, valid)
    }
}

/// The keys of the widest arm that another arm groups by, and those that must not be null in it.
#[derive(Clone, Copy, Debug, Default)]
pub struct ArmKeys {
    pub keys: u32,
    pub not_null: u32,
}

/// What the fold needs to know about the arms.
#[derive(Clone, Debug)]
pub struct StreamShape {
    pub nkeys: usize,
    /// The key that tells the facts apart.
    pub id: usize,
    pub arms: Vec<ArmKeys>,
    /// The arms that are filled from the rows.
    pub roots: Vec<usize>,
    /// The other arms, each with the arm whose groups contain its own.
    pub children: Vec<(usize, usize)>,
    pub folding: Folding,
}

impl StreamShape {
    /// The keys that can differ within a fact.
    #[inline]
    pub(crate) const fn varying(&self) -> u32 {
        !(1 << self.id)
    }
}

/// A finished group of one arm and one fact.
#[derive(Clone, Copy, Debug)]
pub struct StreamRow<K> {
    pub arm: u8,
    pub key: K,
    pub key_valid: u32,
    pub values: [usize; MAX_AGGS],
    pub values_valid: u32,
}
