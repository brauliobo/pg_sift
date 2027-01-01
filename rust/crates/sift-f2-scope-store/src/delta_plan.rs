//! Safe overlay, delta-serving range planner, DV prefix-cache matcher,
//! CSR run-to-key index builder, and unnamed-relation transaction tracker
//! for Format 2.5 scopes (`#![forbid(unsafe_code)]`).

use sift_f2_cube::shape::{
    scope_day_end, scope_day_of, scope_day_start, scope_month_end, scope_month_first, scope_month_of,
    scope_month_start, scope_year_end, scope_year_of, scope_year_start,
};

/// Safe mirror of `SiftScopeSpan`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SpanBounds {
    pub lo: i64,
    pub hi: i64,
    pub all: bool,
    pub hi_open: bool,
}

impl SpanBounds {
    pub const ALL: Self = Self { lo: 0, hi: 0, all: true, hi_open: false };

    #[inline]
    pub const fn has(&self, time: i64, time_null: bool) -> bool {
        self.all || (!time_null && time >= self.lo && (self.hi_open || time < self.hi))
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        !self.all && !self.hi_open && self.lo >= self.hi
    }

    #[inline]
    pub fn union(self, other: Self) -> Self {
        if self.all || other.all {
            return Self::ALL;
        }
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            lo: self.lo.min(other.lo),
            hi: self.hi.max(other.hi),
            all: false,
            hi_open: self.hi_open || other.hi_open,
        }
    }

    #[inline]
    pub const fn from_month(month: i32) -> Self {
        if month == i32::MIN {
            return Self::ALL;
        }
        Self {
            lo: scope_month_first(month),
            hi: scope_month_end(month),
            all: false,
            hi_open: month >= scope_month_of(i64::MAX),
        }
    }
}

/// CSR inverted index mapping sorted unique scope keys to rowset run indices.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct KeyRunIndex {
    pub key_val: Vec<i64>,
    pub key_off: Vec<u32>,
    pub key_run: Vec<u32>,
}

/// Sorts `(scope_key, run_idx)` pairs and constructs a CSR inverted index.
pub fn build_key_run_index(pairs: &mut [(i64, u32)]) -> KeyRunIndex {
    pairs.sort_unstable();
    let n = pairs.len();
    let mut nkeys = 0usize;
    for i in 0..n {
        if i == 0 || pairs[i].0 != pairs[i - 1].0 {
            nkeys += 1;
        }
    }
    let mut key_val = Vec::with_capacity(nkeys);
    let mut key_off = Vec::with_capacity(nkeys + 1);
    let mut key_run = Vec::with_capacity(n);
    for (i, &(key, run)) in pairs.iter().enumerate() {
        if i == 0 || key != pairs[i - 1].0 {
            key_val.push(key);
            key_off.push(i as u32);
        }
        key_run.push(run);
    }
    key_off.push(n as u32);
    KeyRunIndex { key_val, key_off, key_run }
}

/// Decomposed day bounds for a half-open timestamp range `[c_lo, c_hi)`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RangeDayBounds {
    pub d_lo: i32,
    pub w_dlo: i32,
    pub d_hi: i32,
    pub w_dhi: i32,
    pub whole_lo: i64,
    pub whole_hi: i64,
}

impl RangeDayBounds {
    /// Splits `[c_lo, c_hi)` into outer day bounds `(d_lo, d_hi)` and maximal
    /// whole-day interior `[w_dlo, w_dhi]` with timestamps `[whole_lo, whole_hi)`.
    #[inline]
    pub const fn from_timestamps(c_lo: i64, c_hi: i64) -> Self {
        let d_lo = scope_day_of(c_lo);
        let w_dlo = if c_lo == scope_day_start(d_lo) { d_lo } else { d_lo + 1 };
        let d_hi = scope_day_of(c_hi - 1);
        let w_dhi = if c_hi >= scope_day_end(d_hi) { d_hi } else { d_hi - 1 };
        Self { d_lo, w_dlo, d_hi, w_dhi, whole_lo: scope_day_start(w_dlo), whole_hi: scope_day_end(w_dhi) }
    }

    /// True if both endpoints align cleanly to day boundaries.
    #[inline]
    pub const fn is_whole_days(&self) -> bool {
        self.w_dlo == self.d_lo && self.w_dhi == self.d_hi
    }

    /// Optional partial-day leading slice `[c_lo, min(c_hi, day_end(d_lo)))`.
    #[inline]
    pub fn leading_edge_slice(&self, c_lo: i64, c_hi: i64) -> Option<(i64, i64)> {
        if self.w_dlo > self.d_lo {
            let sub_hi = c_hi.min(scope_day_end(self.d_lo));
            if c_lo < sub_hi {
                return Some((c_lo, sub_hi));
            }
        }
        None
    }

    /// Optional partial-day trailing slice `[max(c_lo, day_start(d_hi)), c_hi)`.
    #[inline]
    pub fn trailing_edge_slice(&self, c_lo: i64, c_hi: i64) -> Option<(i64, i64)> {
        if self.w_dhi < self.d_hi {
            let sub_lo = c_lo.max(scope_day_start(self.d_hi));
            if (self.w_dlo <= self.d_lo || sub_lo >= scope_day_end(self.d_lo)) && sub_lo < c_hi {
                return Some((sub_lo, c_hi));
            }
        }
        None
    }
}

/// One hierarchical calendar step covering a sub-interval of `[w_dlo, w_dhi]`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RangePeriodStep {
    Year(i32),
    Month(i32),
    DayBlock { lo_day: i32, hi_day: i32 },
}

/// Decomposes inclusive whole-day range `[w_dlo, w_dhi]` into maximal L2 year,
/// L2 month, and DayBlock reads.
pub fn decompose_range_periods(w_dlo: i32, w_dhi: i32, has_l2_year: bool) -> Vec<RangePeriodStep> {
    let mut steps = Vec::new();
    let mut cur = w_dlo;
    while cur <= w_dhi {
        let m_id = scope_month_of(scope_day_start(cur));
        let yr = scope_year_of(m_id);
        let yr_d0 = scope_day_of(scope_year_start(yr));
        let yr_d1 = scope_day_of(scope_year_end(yr) - 1);
        let mo_d0 = scope_day_of(scope_month_start(m_id));
        let mo_d1 = scope_day_of(scope_month_end(m_id) - 1);
        if has_l2_year && cur == yr_d0 && w_dhi >= yr_d1 {
            steps.push(RangePeriodStep::Year(yr));
            cur = yr_d1 + 1;
        } else if cur == mo_d0 && w_dhi >= mo_d1 {
            steps.push(RangePeriodStep::Month(m_id));
            cur = mo_d1 + 1;
        } else {
            let sub_hi = w_dhi.min(mo_d1);
            if let Some(RangePeriodStep::DayBlock { hi_day, .. }) = steps.last_mut() {
                *hi_day = sub_hi;
            } else {
                steps.push(RangePeriodStep::DayBlock { lo_day: cur, hi_day: sub_hi });
            }
            cur = sub_hi + 1;
        }
    }
    steps
}

/// Computes the contiguous inclusive candidate month range `(mo_lo, mo_hi)`
/// for distinct-day queries (`(i32::MIN, i32::MIN)` when > 12 months).
#[inline]
pub fn distinct_candidate_month_range(w_dlo: i32, w_dhi: i32) -> (i32, i32) {
    let mo_lo = scope_month_of(scope_day_start(w_dlo));
    let mo_hi = scope_month_of(scope_day_start(w_dhi));
    if i64::from(mo_hi) - i64::from(mo_lo) > 12 { (i32::MIN, i32::MIN) } else { (mo_lo, mo_hi) }
}

/// Computes the candidate month list for distinct-day queries (`[i32::MIN]` when > 12 months).
pub fn distinct_candidate_months(w_dlo: i32, w_dhi: i32) -> Vec<i32> {
    let (mo_lo, mo_hi) = distinct_candidate_month_range(w_dlo, w_dhi);
    if mo_lo == i32::MIN { vec![i32::MIN] } else { (mo_lo..=mo_hi).collect() }
}

/// Matches gone rows of granule `g` against sorted `prefix_sel` cache keys,
/// returning `(matches, missing)` where `matches[i] >= 0` is the decoded prefix
/// index, `-2` means cached-skipped, and `-1` means must decode (`missing`).
pub fn dv_match_prefix_granule(
    g: u32,
    rows: &[u16],
    prefix_sel: &[u64],
    p_sel: &mut usize,
    p_dec: &mut u32,
    matches_dst: &mut Vec<i32>,
    missing_dst: &mut Vec<u16>,
) {
    matches_dst.clear();
    missing_dst.clear();
    for &row in rows {
        let key = ((u64::from(g) << 16) | u64::from(row)) << 1;
        let mut res = -1i32;
        while *p_sel < prefix_sel.len() {
            let old = prefix_sel[*p_sel];
            if (old & !1u64) > key {
                break;
            }
            *p_sel += 1;
            if (old & !1u64) == key {
                res = if (old & 1) != 0 {
                    let idx = *p_dec as i32;
                    *p_dec += 1;
                    idx
                } else {
                    -2
                };
                break;
            } else if (old & 1) != 0 {
                *p_dec += 1;
            }
        }
        matches_dst.push(res);
        if res == -1 {
            missing_dst.push(row);
        }
    }
}

/// Appends non-zero TID entries from a pending-delete open-addressed hash table.
#[inline]
pub fn collect_htab_tids(htab: &[u64], out: &mut Vec<u64>) {
    for &v in htab {
        if v != 0 {
            out.push(v);
        }
    }
}

/// Binary-searches sorted granule list `grans` for `g`.
#[inline]
pub fn sorted_granules_hit(grans: &[u32], g: u32) -> bool {
    grans.binary_search(&g).is_ok()
}

use sift_abi::ffi::CRelFileLocator;

const UNNAMED_MAX: usize = 8;

#[derive(Debug, Default)]
pub struct UnnamedSummaries {
    pending: [Option<(CRelFileLocator, u32)>; UNNAMED_MAX],
}

impl UnnamedSummaries {
    pub const EMPTY: Self = Self { pending: [None; UNNAMED_MAX] };

    pub fn written(&mut self, loc: CRelFileLocator, subid: u32) -> Result<(), usize> {
        let key = Some((loc, subid));
        if !self.pending.contains(&key) {
            *self.pending.iter_mut().find(|slot| slot.is_none()).ok_or(UNNAMED_MAX + 1)? = key;
        }
        Ok(())
    }

    pub fn published(&mut self, loc: CRelFileLocator, subid: u32) {
        if let Some(slot) = self.pending.iter_mut().find(|slot| **slot == Some((loc, subid))) {
            *slot = None;
        }
    }

    pub fn release(&mut self, child: u32, parent: u32) {
        for i in 0..UNNAMED_MAX {
            if let Some((loc, subid)) = self.pending[i]
                && subid == child
            {
                let key = Some((loc, parent));
                self.pending[i] = if self.pending.contains(&key) { None } else { key };
            }
        }
    }

    pub fn abort(&mut self, subid: Option<u32>) -> impl Iterator<Item = CRelFileLocator> + use<> {
        let removed = std::array::from_fn::<_, UNNAMED_MAX, _>(|i| {
            let (loc, owner) = self.pending[i]?;
            if subid.is_some_and(|id| id != owner) {
                return None;
            }
            self.pending[i] = None;
            Some(loc)
        });
        removed.into_iter().flatten()
    }
}
