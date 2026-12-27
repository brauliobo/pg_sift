//! Exact ordered-set (`percentile_disc`, `percentile_cont`) and hypothetical-set
//! (`rank`, `dense_rank`) aggregates.
//!
//! Mirrors `src/agg/pct.c` and `src/agg/osa/`.

use std::cmp::Ordering;

use sift_host::SiftError;

use crate::spec::GroupVal;

/// Computes the two bracketing 0-based sorted indices `(lo, hi)` for `percentile_cont(q)`
/// over `n` rows (`sift_agg_pct_positions` in `src/agg/pct.c`).
#[inline]
pub fn pct_cont_positions(fraction: f64, n: usize) -> (usize, usize) {
    let at = fraction * ((n - 1) as f64);
    (at.floor() as usize, at.ceil() as usize)
}

/// Computes the 0-based sorted index for `percentile_disc(q)` over `n` rows
/// (`sift_agg_pct_disc_pos` in `src/agg/pct.c`).
#[inline]
pub fn pct_disc_position(fraction: f64, n: usize) -> usize {
    let pos = (fraction * (n as f64)).ceil() as i64;
    if pos <= 1 {
        0
    } else if (pos as usize) >= n {
        n - 1
    } else {
        (pos - 1) as usize
    }
}

/// Linearly interpolates between `first` and `second` at `fraction` over `n` rows
/// without `mul_add` (`sift_agg_pct_interpolate`).
#[inline]
pub(crate) fn pct_cont_interpolate(
    fraction: f64,
    n: usize,
    lo: usize,
    hi: usize,
    first: f64,
    second: f64,
) -> f64 {
    if lo == hi {
        return first;
    }
    let prop = (fraction * ((n - 1) as f64)) - (lo as f64);
    first + prop * (second - first)
}

/// Validates a percentile fraction `0.0 <= q <= 1.0`.
pub(crate) fn validate_fraction(q: f64) -> Result<f64, SiftError> {
    if !q.is_finite() || !(0.0..=1.0).contains(&q) {
        return Err(SiftError::InvalidParam {
            msg: format!("percentile value {q} is not between 0 and 1"),
        });
    }
    Ok(q)
}

/// Exact `percentile_disc` / `percentile_cont` accumulator buffering non-NULL values.
#[derive(Clone, Debug)]
pub struct PercentileState {
    pub fraction: f64,
    pub desc: bool,
    pub continuous: bool,
    pub vals: Vec<GroupVal>,
}

impl PercentileState {
    pub fn new(fraction: f64, desc: bool, continuous: bool) -> Result<Self, SiftError> {
        let q = validate_fraction(fraction)?;
        Ok(Self {
            fraction: q,
            desc,
            continuous,
            vals: Vec::new(),
        })
    }

    pub fn offer(&mut self, val: GroupVal) {
        if !val.is_null() {
            self.vals.push(val);
        }
    }

    pub fn merge(&mut self, other: &Self) {
        self.vals.extend(other.vals.iter().cloned());
    }

    /// Computes exact `percentile_disc` or `percentile_cont` matching PostgreSQL.
    pub fn finalize(&mut self) -> GroupVal {
        let n = self.vals.len();
        if n == 0 {
            return GroupVal::Null;
        }
        let desc = self.desc;
        self.vals.sort_by(|a, b| {
            let o = a.cmp_non_null(b);
            if desc { o.reverse() } else { o }
        });

        if !self.continuous {
            let idx = pct_disc_position(self.fraction, n);
            return self.vals[idx].clone();
        }

        let (lo, hi) = pct_cont_positions(self.fraction, n);
        let first = self.vals[lo].as_f64().unwrap_or(f64::NAN);
        let second = self.vals[hi].as_f64().unwrap_or(f64::NAN);
        GroupVal::F64(pct_cont_interpolate(
            self.fraction,
            n,
            lo,
            hi,
            first,
            second,
        ))
    }
}

/// Hypothetical-set `rank(arg)` / `dense_rank(arg)` accumulator.
#[derive(Clone, Debug)]
pub struct RankState {
    pub target: GroupVal,
    pub desc: bool,
    pub dense: bool,
    /// Number of observed rows strictly preceding `target` (for `rank`).
    before_count: i64,
    /// Distinct values strictly preceding `target` (for `dense_rank`).
    distinct_before: Vec<GroupVal>,
}

impl RankState {
    pub fn new(target: GroupVal, desc: bool, dense: bool) -> Self {
        Self {
            target,
            desc,
            dense,
            before_count: 0,
            distinct_before: Vec::new(),
        }
    }

    /// Offers an input row value; counts whether it sorts strictly before `target`.
    pub fn offer(&mut self, val: GroupVal) {
        if val.is_null() || self.target.is_null() {
            // Default PG NULLS LAST for ASC, NULLS FIRST for DESC.
            let val_before = match (val.is_null(), self.target.is_null()) {
                (false, true) => !self.desc,
                (true, false) => self.desc,
                _ => false,
            };
            if val_before {
                self.record_before(val);
            }
            return;
        }
        let ord = val.cmp_non_null(&self.target);
        let before = if self.desc {
            ord == Ordering::Greater
        } else {
            ord == Ordering::Less
        };
        if before {
            self.record_before(val);
        }
    }

    fn record_before(&mut self, val: GroupVal) {
        self.before_count += 1;
        if self.dense && !self.distinct_before.contains(&val) {
            self.distinct_before.push(val);
        }
    }

    pub fn merge(&mut self, other: &Self) {
        self.before_count += other.before_count;
        if self.dense {
            for v in &other.distinct_before {
                if !self.distinct_before.contains(v) {
                    self.distinct_before.push(v.clone());
                }
            }
        }
    }

    /// Returns 1-based PostgreSQL `rank` or `dense_rank`.
    pub fn finalize(&self) -> GroupVal {
        let r = if self.dense {
            (self.distinct_before.len() as i64) + 1
        } else {
            self.before_count + 1
        };
        GroupVal::I64(r)
    }
}
