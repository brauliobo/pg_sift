//! Hybrid month/day range-dimension splitting & stitching
//! (`src/col/f2/agg/map_preagg_month_day.{h,c}`).
//!
//! Splits non-month-aligned disjoint date periods into interior full calendar
//! months (served from a compact month-grain cube) and partial boundary edge
//! days (served from a day-grain cube), stitching both without double-counting.

use sift_f2_part::{SIFT_ZONE_FLOAT, SIFT_ZONE_NONE, SiftZone};
use sift_f2_preagg::{PreaggCell, date_month, month_first_day};

/// Inclusive PostgreSQL DATE span belonging to period row `row` (`MapRangeSubSpan`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct MapRangeSubSpan {
    pub lo: i32,
    pub hi: i32,
    pub row: u32,
}

impl MapRangeSubSpan {
    #[inline]
    pub const fn days(self) -> i64 {
        if self.hi < self.lo {
            0
        } else {
            (self.hi as i64) - (self.lo as i64) + 1
        }
    }

    #[inline]
    pub const fn contains(self, day: i32) -> bool {
        day >= self.lo && day <= self.hi
    }
}

/// Partition of a range dimension into interior full calendar months + boundary edge days
/// (`MapRangeMonthDaySplit`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MapRangeMonthDaySplit {
    pub interior: Vec<MapRangeSubSpan>,
    pub boundary: Vec<MapRangeSubSpan>,
    pub interior_full_months: u32,
    pub boundary_days: i64,
}

impl MapRangeMonthDaySplit {
    /// Shared cover decision (`sift_agg_map_month_day_split_ok`):
    /// hybrid month+day wins when interior full calendar months are non-empty,
    /// boundary days are non-empty, and full interior month days strictly exceed
    /// boundary edge days.
    #[inline]
    pub fn is_beneficial(&self) -> bool {
        if self.interior.is_empty() || self.boundary.is_empty() {
            return false;
        }
        let interior_days: i64 = self.interior.iter().map(|s| s.days()).sum();
        interior_days > self.boundary_days
    }
}

/// Splits disjoint inclusive date periods `[lo, hi]` into interior full calendar
/// month spans and partial boundary-day spans (`sift_agg_map_split_range_dim`).
///
/// Returns `None` if periods overlap, are already month-aligned (zero boundary days),
/// have no interior full months, or interior full month days do not exceed boundary days.
pub fn split_range_dim_month_day(periods: &[MapRangeSubSpan]) -> Option<MapRangeMonthDaySplit> {
    if periods.is_empty() {
        return None;
    }
    let mut sorted = periods.to_vec();
    sorted.sort_unstable_by_key(|p| (p.lo, p.hi));

    // Must be strictly disjoint.
    for w in sorted.windows(2) {
        if w[0].hi >= w[1].lo {
            return None;
        }
    }

    let mut out = MapRangeMonthDaySplit::default();
    for p in sorted {
        if p.hi < p.lo {
            continue;
        }
        let m_lo = date_month(p.lo);
        let m_hi = date_month(p.hi);

        // First full calendar month inside [p.lo, p.hi].
        let first_full_m = if month_first_day(m_lo) == p.lo {
            m_lo
        } else {
            m_lo + 1
        };
        // Last full calendar month inside [p.lo, p.hi].
        let last_full_m = if month_first_day(m_hi + 1) - 1 == p.hi {
            m_hi
        } else {
            m_hi - 1
        };

        if first_full_m > last_full_m {
            // Period does not contain a full calendar month; entirely boundary days.
            out.boundary_days += p.days();
            out.boundary.push(p);
            continue;
        }

        let int_lo = month_first_day(first_full_m);
        let int_hi = month_first_day(last_full_m + 1) - 1;

        if p.lo < int_lo {
            let left = MapRangeSubSpan {
                lo: p.lo,
                hi: int_lo - 1,
                row: p.row,
            };
            out.boundary_days += left.days();
            out.boundary.push(left);
        }
        out.interior.push(MapRangeSubSpan {
            lo: int_lo,
            hi: int_hi,
            row: p.row,
        });
        out.interior_full_months += (last_full_m - first_full_m + 1) as u32;

        if int_hi < p.hi {
            let right = MapRangeSubSpan {
                lo: int_hi + 1,
                hi: p.hi,
                row: p.row,
            };
            out.boundary_days += right.days();
            out.boundary.push(right);
        }
    }

    if out.is_beneficial() { Some(out) } else { None }
}

/// Per-granule routing choice for a split month/day range dimension
/// (`sift_agg_map_classify_range_zone`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RangeZoneDecision {
    pub skip_granule: bool,
    pub skip_month: bool,
    pub prefer_month: bool,
    pub try_combine: bool,
}

/// Classifies a granule's DATE zone against `split` to choose direct month-grain,
/// direct day-grain, hybrid month+day stitching, or granule skip.
pub fn classify_range_zone(split: &MapRangeMonthDaySplit, zone: &SiftZone) -> RangeZoneDecision {
    if (zone.flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) != 0 {
        return RangeZoneDecision {
            skip_granule: true,
            ..RangeZoneDecision::default()
        };
    }
    let zlo = zone.min_i64() as i32;
    let zhi = zone.max_i64() as i32;

    let hits_interior = split.interior.iter().any(|s| s.lo <= zhi && zlo <= s.hi);
    let hits_boundary = split.boundary.iter().any(|s| s.lo <= zhi && zlo <= s.hi);

    match (hits_interior, hits_boundary) {
        (false, false) => RangeZoneDecision {
            skip_granule: true,
            skip_month: true,
            prefer_month: false,
            try_combine: false,
        },
        (true, false) => RangeZoneDecision {
            skip_granule: false,
            skip_month: false,
            prefer_month: true,
            try_combine: false,
        },
        (false, true) => RangeZoneDecision {
            skip_granule: false,
            skip_month: true,
            prefer_month: false,
            try_combine: false,
        },
        (true, true) => RangeZoneDecision {
            skip_granule: false,
            skip_month: false,
            prefer_month: false,
            try_combine: true,
        },
    }
}

/// Selects matching cells from a month-grain cube (`month_cells`, keyed by `month_id` at
/// `time_dim`) and a day-grain cube (`day_cells`, keyed by PostgreSQL DATE at `time_dim`)
/// according to `split`, returning `(period_row, cell)` pairs with zero overlap.
pub fn stitch_month_day_cells<'a>(
    split: &MapRangeMonthDaySplit,
    time_dim: usize,
    month_cells: &'a [PreaggCell],
    day_cells: &'a [PreaggCell],
) -> Vec<(u32, &'a PreaggCell)> {
    let mut out = Vec::new();

    for c in month_cells {
        if ((c.hdr.dim_null_mask >> time_dim) & 1) != 0 {
            continue;
        }
        let m_id = c.hdr.keys[time_dim] as i32;
        let m_lo = month_first_day(m_id);
        let m_hi = month_first_day(m_id + 1) - 1;
        if let Some(span) = split.interior.iter().find(|s| s.lo <= m_lo && m_hi <= s.hi) {
            out.push((span.row, c));
        }
    }

    for c in day_cells {
        if ((c.hdr.dim_null_mask >> time_dim) & 1) != 0 {
            continue;
        }
        let day = c.hdr.keys[time_dim] as i32;
        if let Some(span) = split.boundary.iter().find(|s| s.contains(day)) {
            out.push((span.row, c));
        }
    }

    out
}
