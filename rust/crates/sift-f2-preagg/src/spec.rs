//! Preagg cube specification, calendar truncation transforms, rollup prefixes,
//! `per_fact` rollups with fact-level shredded JSONB dimensions (`6e3157b1fd`),
//! cube family metadata (`SEC_PREAGG_FAMILY_META` `"PAFM"` ver 1/2), and
//! `SEC_PREAGG_CELL_COUNTS` (`"PACC"` v1).

use std::cell::Cell;

use crate::wire::{
    DimKind, PreaggCubeDesc, SIFT_PAG_HAS_PACKED_DIST, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_LIST,
    SIFT_PCUBE_PER_FACT,
};

pub(crate) const SIFT_TS_MIN_VALID: i64 = -211_813_488_000_000_000;
pub(crate) const SIFT_TS_END_VALID: i64 = 9_223_371_331_200_000_000;
pub(crate) const SIFT_DATEBIN_MINUTE: i64 = 60_000_000;
pub(crate) const SIFT_DATEBIN_HOUR: i64 = 3_600_000_000;
pub const SIFT_DATEBIN_DAY: i64 = 86_400_000_000;
pub const SIFT_DATEBIN_MONTH: i64 = -1;
pub(crate) const SIFT_DATEBIN_WEEK: i64 = -2;
pub const SIFT_DATEBIN_QUARTER: i64 = -3;
pub const SIFT_DATEBIN_YEAR: i64 = -4;

pub const SIFT_CFAM_CAP_ROW_COUNT: u32 = 1 << 0;
pub const SIFT_CFAM_CAP_MEASURES: u32 = 1 << 1;
pub(crate) const SIFT_CFAM_CAP_DISTINCT: u32 = 1 << 2;
pub(crate) const SIFT_CFAM_CAP_SKETCHES: u32 = 1 << 3;
pub(crate) const SIFT_CFAM_CAP_ELEMENTS: u32 = 1 << 4;
pub(crate) const SIFT_CFAM_CAP_LIST: u32 = 1 << 5;
pub(crate) const SIFT_CFAM_CAP_PER_FACT: u32 = 1 << 6;
pub(crate) const SIFT_CFAM_CAP_COND_STREAMS: u32 = 1 << 7;
pub(crate) const SIFT_CFAM_CAP_EXTREMA: u32 = 1 << 8;
pub(crate) const SIFT_CFAM_CAP_PACKED_DIST: u32 = 1 << 9;

/// Calendar floor division, month id, and month start matching `sift_pag_*`.
pub use sift_abi::calendar::{date_month, floor_div, month_first_day};

#[inline(always)]
pub const fn ts_finite(t: i64) -> bool {
    t != i64::MIN && t != i64::MAX
}

#[inline(always)]
pub const fn date_to_timestamp(day: i64) -> Option<i64> {
    const MIN_DAY: i64 = SIFT_TS_MIN_VALID / SIFT_DATEBIN_DAY;
    const END_DAY: i64 = SIFT_TS_END_VALID / SIFT_DATEBIN_DAY;
    match day {
        d if d == i32::MIN as i64 => Some(i64::MIN),
        d if d == i32::MAX as i64 => Some(i64::MAX),
        MIN_DAY..END_DAY => Some(day * SIFT_DATEBIN_DAY),
        _ => None,
    }
}

#[inline(always)]
pub const fn calendar_trunc(ts: i64, stride: i64) -> Option<i64> {
    let out = if !ts_finite(ts) {
        ts
    } else if stride > 0 {
        ts.div_euclid(stride) * stride
    } else {
        let day = ts.div_euclid(SIFT_DATEBIN_DAY);
        let first = match stride {
            SIFT_DATEBIN_WEEK => (day + 5).div_euclid(7) * 7 - 5,
            SIFT_DATEBIN_YEAR => {
                let month = (date_month(day as i32) as i64).div_euclid(12) * 12;
                month_first_day(month as i32) as i64
            }
            SIFT_DATEBIN_QUARTER => {
                let month = (date_month(day as i32) as i64).div_euclid(3) * 3;
                month_first_day(month as i32) as i64
            }
            _ => month_first_day(date_month(day as i32)) as i64,
        };
        first * SIFT_DATEBIN_DAY
    };
    if !ts_finite(out) || (out >= SIFT_TS_MIN_VALID && out < SIFT_TS_END_VALID) {
        Some(out)
    } else {
        None
    }
}

thread_local! {
    /// Last truncated calendar interval `(stride, lo, hi)` where every `ts` in `[lo, hi)`
    /// truncates to `lo`. Initialized to an empty interval `(0, 1, 0)`.
    static LAST_CAL_TRUNC: Cell<(i64, i64, i64)> = const { Cell::new((0, 1, 0)) };
}

/// Fast cached wrapper around [`calendar_trunc`] for hot preagg cell scans where consecutive
/// cells repeat the same date/month/week bucket.
#[inline(always)]
pub fn calendar_trunc_cached(ts: i64, stride: i64) -> Option<i64> {
    if !ts_finite(ts) {
        return Some(ts);
    }
    if let Some(hit) = LAST_CAL_TRUNC.with(|c| {
        let (cs, lo, hi) = c.get();
        (cs == stride && ts >= lo && ts < hi).then_some(lo)
    }) {
        return Some(hit);
    }
    calendar_trunc_slow(ts, stride)
}

#[inline(never)]
fn calendar_trunc_slow(ts: i64, stride: i64) -> Option<i64> {
    let lo = calendar_trunc(ts, stride)?;
    if (SIFT_TS_MIN_VALID..SIFT_TS_END_VALID).contains(&ts) {
        let hi_opt = if stride > 0 {
            lo.checked_add(stride)
        } else {
            let day = lo.div_euclid(SIFT_DATEBIN_DAY);
            let next_day = if stride == SIFT_DATEBIN_WEEK {
                day.checked_add(7)
            } else {
                let step = match stride {
                    SIFT_DATEBIN_YEAR => 12i32,
                    SIFT_DATEBIN_QUARTER => 3i32,
                    _ => 1i32,
                };
                date_month(day as i32)
                    .checked_add(step)
                    .map(|nm| i64::from(month_first_day(nm)))
            };
            next_day.and_then(|nd| nd.checked_mul(SIFT_DATEBIN_DAY))
        };
        if let Some(hi) = hi_opt
            && hi > lo
            && hi <= SIFT_TS_END_VALID
        {
            LAST_CAL_TRUNC.with(|c| c.set((stride, lo, hi)));
        }
    }
    Some(lo)
}

/// Returns the calendar truncation stride for `kind`, or `0` if non-truncated (`sift_preagg_trunc_stride`).
#[inline]
pub const fn trunc_stride(kind: DimKind) -> i64 {
    match kind {
        DimKind::TsDay | DimKind::DateDay => SIFT_DATEBIN_DAY,
        DimKind::TsMonth | DimKind::DateMonth => SIFT_DATEBIN_MONTH,
        DimKind::TsMinute | DimKind::DateMinute => SIFT_DATEBIN_MINUTE,
        DimKind::TsHour | DimKind::DateHour => SIFT_DATEBIN_HOUR,
        DimKind::TsWeek | DimKind::DateWeek => SIFT_DATEBIN_WEEK,
        DimKind::TsQuarter | DimKind::DateQuarter => SIFT_DATEBIN_QUARTER,
        DimKind::TsYear | DimKind::DateYear => SIFT_DATEBIN_YEAR,
        _ => 0,
    }
}

/// True when `source` calendar truncation refines `target` (`sift_preagg_trunc_refines`).
#[inline]
pub const fn trunc_refines(source: i64, target: i64) -> bool {
    if source == target {
        return true;
    }
    if source > 0 && target > 0 {
        return target % source == 0;
    }
    if source > 0 {
        return SIFT_DATEBIN_DAY % source == 0;
    }
    (source == SIFT_DATEBIN_MONTH
        && (target == SIFT_DATEBIN_QUARTER || target == SIFT_DATEBIN_YEAR))
        || (source == SIFT_DATEBIN_QUARTER && target == SIFT_DATEBIN_YEAR)
}

/// Truncates a raw timestamp/date integer using `kind` (`sift_preagg_trunc_value`).
#[inline]
pub const fn trunc_value(kind: DimKind, raw: i64) -> Option<i64> {
    let ts = if kind.is_date_trunc() {
        match date_to_timestamp(raw) {
            Some(v) => v,
            None => return None,
        }
    } else {
        raw
    };
    calendar_trunc(ts, trunc_stride(kind))
}

/// True when `coarse` dimensions are a subset of `fine` dimensions (`sift_preagg_cube_dims_subset`).
pub fn cube_dims_subset(coarse: &PreaggCubeDesc, fine: &PreaggCubeDesc) -> bool {
    for d in 0..usize::from(coarse.ndims) {
        let leaf = coarse.dim_leaf[d];
        let kind = coarse.dim_kind[d];
        let mut found = false;
        for f in 0..usize::from(fine.ndims) {
            if fine.dim_leaf[f] == leaf && fine.dim_kind[f] == kind {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    true
}

/// Semantic state capability mask (`sift_preagg_cube_state_caps`).
pub fn cube_state_caps(cd: &PreaggCubeDesc, pag_flags: u32, ncond_streams: u16) -> u32 {
    let mut caps = SIFT_CFAM_CAP_ROW_COUNT;
    if cd.nmeasures > 0 {
        caps |= SIFT_CFAM_CAP_MEASURES | SIFT_CFAM_CAP_EXTREMA;
    }
    if cd.ndistinct > 0 {
        caps |= SIFT_CFAM_CAP_DISTINCT;
    }
    if cd.nsketches > 0 {
        caps |= SIFT_CFAM_CAP_SKETCHES;
    }
    if (cd.flags & SIFT_PCUBE_ELEMENTS) != 0 {
        caps |= SIFT_CFAM_CAP_ELEMENTS;
    }
    if (cd.flags & SIFT_PCUBE_LIST) != 0 {
        caps |= SIFT_CFAM_CAP_LIST;
    }
    if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 {
        caps |= SIFT_CFAM_CAP_PER_FACT;
    }
    if ncond_streams > 0 {
        caps |= SIFT_CFAM_CAP_COND_STREAMS;
    }
    if (pag_flags & SIFT_PAG_HAS_PACKED_DIST) != 0 {
        caps |= SIFT_CFAM_CAP_PACKED_DIST;
    }
    caps
}
