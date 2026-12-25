//! Range-join period selectivity (`col <@ periods.range`, `src/agg/cost/range_join*.c`).

use crate::card_est::card_estimate_from;
use crate::card_stats::{
    CSTAT_HAS_HIST, CSTAT_HAS_RANGE, CardPredKind, CardPredRef, CardQuerySource, CardStatsSource,
    ColCardStatsSource, hist_range,
};

/// Single constant period range `[lo, hi]` (inclusive integer bounds).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct PeriodRange {
    pub empty: bool,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
}

impl PeriodRange {
    pub const fn closed(lo: i64, hi: i64) -> Self {
        Self {
            empty: lo > hi,
            has_lo: true,
            has_hi: true,
            lo,
            hi,
        }
    }
}

/// Estimates the selectivity of one range against column stats.
fn range_sel_on_col<C: ColCardStatsSource>(cs: &C, r: &PeriodRange) -> f64 {
    let flags = cs.flags();
    if r.empty || (flags & CSTAT_HAS_RANGE) == 0 {
        return 0.0;
    }
    let min_v = cs.min_i64();
    let max_v = cs.max_i64();
    let lo = if r.has_lo { r.lo.max(min_v) } else { min_v };
    let hi = if r.has_hi { r.hi.min(max_v) } else { max_v };
    if lo > hi {
        return 0.0;
    }
    let total_rows = cs.total_rows();
    let nonnull = if total_rows > 0 {
        1.0 - ((cs.null_rows() as f64) / (total_rows as f64)).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let fences = cs.hist_fences();
    if (flags & CSTAT_HAS_HIST) != 0 && fences.len() > 1 {
        (nonnull * hist_range(fences, lo, hi)).clamp(0.0, 1.0)
    } else if max_v > min_v {
        let frac = ((hi as f64) - (lo as f64) + 1.0) / ((max_v as f64) - (min_v as f64) + 1.0);
        (nonnull * frac).clamp(0.0, 1.0)
    } else {
        nonnull
    }
}

/// Computes `norm_selec` for `col <@ range` over constant period ranges
/// (`range_join_clause` in `src/agg/cost/range_join.c`).
///
/// When `base_implies_union` is true (the table's own `WHERE` already restricts
/// rows to the union of the periods), selectivity is `max(sum(s_i) / union_s, 1.0) / n_ranges`.
pub fn range_join_period_selectivity<C: ColCardStatsSource>(
    cs: &C,
    periods: &[PeriodRange],
    base_sel: f64,
    base_implies_union: bool,
) -> f64 {
    if periods.is_empty() || base_sel <= 0.0 {
        return 0.0;
    }
    let together = if base_implies_union {
        let sum_individual: f64 = periods.iter().map(|r| range_sel_on_col(cs, r)).sum();
        let union_sel = union_periods_sel(cs, periods);
        if union_sel > 0.0 {
            (sum_individual / union_sel).max(1.0)
        } else {
            0.0
        }
    } else {
        periods
            .iter()
            .map(|r| (range_sel_on_col(cs, r) / base_sel).min(1.0))
            .sum()
    };
    (together / (periods.len() as f64)).max(0.0)
}

fn union_periods_sel<C: ColCardStatsSource>(cs: &C, periods: &[PeriodRange]) -> f64 {
    let min_v = cs.min_i64();
    let max_v = cs.max_i64();
    let mut intervals: Vec<(i64, i64)> = periods
        .iter()
        .filter(|r| !r.empty)
        .map(|r| {
            (
                if r.has_lo { r.lo } else { min_v },
                if r.has_hi { r.hi } else { max_v },
            )
        })
        .filter(|(lo, hi)| lo <= hi)
        .collect();
    if intervals.is_empty() {
        return 0.0;
    }
    intervals.sort_unstable();
    let mut sum = 0.0f64;
    let mut cur = intervals[0];
    for (lo, hi) in intervals.into_iter().skip(1) {
        if lo <= cur.1.saturating_add(1) {
            cur.1 = cur.1.max(hi);
        } else {
            sum += range_sel_on_col(cs, &PeriodRange::closed(cur.0, cur.1));
            cur = (lo, hi);
        }
    }
    sum += range_sel_on_col(cs, &PeriodRange::closed(cur.0, cur.1));
    sum.clamp(0.0, 1.0)
}

struct SingleRangeQuery {
    pred: CardPredRef<'static>,
}

impl CardQuerySource for SingleRangeQuery {
    fn npreds(&self) -> usize {
        1
    }
    fn pred(&self, _idx: usize) -> CardPredRef<'_> {
        self.pred
    }
    fn has_window(&self) -> bool {
        false
    }
    fn win_lo(&self) -> i64 {
        0
    }
    fn win_hi(&self) -> i64 {
        0
    }
    fn lead_col(&self) -> Option<u16> {
        None
    }
    fn payload_cols(&self) -> &[u16] {
        &[]
    }
    fn has_uncovered(&self) -> bool {
        false
    }
}

/// Estimates granule prune share across the union bounding span of `periods`
/// (`sift_agg_range_join_prune`).
pub fn range_join_prune_share<S: CardStatsSource>(
    view: &S,
    col: u16,
    periods: &[PeriodRange],
) -> f64 {
    let total_granules = view.total_granules();
    if total_granules == 0 {
        return 1.0;
    }
    let mut any = false;
    let mut has_lo = true;
    let mut has_hi = true;
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    for r in periods.iter().filter(|r| !r.empty) {
        any = true;
        has_lo &= r.has_lo;
        has_hi &= r.has_hi;
        lo = lo.min(r.lo);
        hi = hi.max(r.hi);
    }
    if !any {
        return 1.0;
    }
    let q = SingleRangeQuery {
        pred: CardPredRef {
            kind: CardPredKind::Range,
            col,
            has_lo,
            has_hi,
            lo,
            hi,
            ..CardPredRef::EMPTY
        },
    };
    let est = card_estimate_from(view, &q);
    (est.g_eff / (total_granules as f64)).clamp(0.0, 1.0)
}
