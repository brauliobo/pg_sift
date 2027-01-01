pub(crate) use crate::leaf::ops::sift_f2e_pg_tz_date_trunc_eq;
pub mod plan;
use crate::preagg::dist::bind::sift_agg_preagg_month_pred_verdict;
use crate::preagg::elem::range::{sift_agg_preagg_load_range_zone, whole_months};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
pub use plan::*;
use sift_abi::col::{
    SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COLS_INT, SIFT_COLT_DATE,
};
pub use sift_abi::format::{SIFT_PDIM_DICT32, SIFT_PDIM_INT64};
use sift_pg_agg_plan::plan::views::{Period, StarDimView};
pub use sift_pg_f2_storage::consts::{SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN};
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_table::col::api::SiftColSchema;
pub const SIFT_TS_MIN_VALID: i64 = -211_813_488_000_000_000;
pub const SIFT_TS_END_VALID: i64 = 9_223_371_331_200_000_000;
use crate::consts::SIFT_PPRED_UNRESOLVED;
pub use crate::consts::SIFT_PREAGG_MAX_DIST;
pub use crate::consts::{
    SIFT_DATEBIN_DAY, SIFT_DATEBIN_MONTH, SIFT_DATEBIN_QUARTER, SIFT_DATEBIN_WEEK, SIFT_DATEBIN_YEAR,
};
pub use crate::consts::{
    SIFT_PDIM_DATE_DAY, SIFT_PDIM_DATE_MONTH, SIFT_PDIM_DATE_YEAR, SIFT_PDIM_MONTH, SIFT_PDIM_TS_MONTH,
};
pub use sift_pg_f2_storage::host::{CSiftF2GranOffer, CSiftPartDescHead};
pub use sift_pg_f2_storage::storage::abi::consts::{SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS};
/// C-ABI mirror of `SiftPreaggCubeDesc` (`src/col/f2/preagg/v2.h`, 152 bytes).
pub use sift_pg_f2_storage::storage::compact::hybrid::splice::CSiftPreaggCubeDesc;
/// C-ABI mirror of `SiftPreaggDateSpan` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggDateSpan {
    pub lo: i32,
    pub hi: i32,
}
/// C-ABI mirror of `SiftPreaggMonthDaySplit` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggMonthDaySplit {
    pub has_interior: bool,
    pub first_month: i32,
    pub last_month: i32,
    pub interior_lo: i32,
    pub interior_hi: i32,
    pub nboundary: c_int,
    pub boundary: [CSiftPreaggDateSpan; 2],
}
/// C-ABI mirror of `SiftPreaggMonthPlan` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggMonthPlan {
    pub partial: bool,
    pub any_boundary: bool,
    pub month_dim: c_int,
    pub date_leaf: c_int,
    pub nmonths: c_int,
    pub months: *mut i32,
}
const _: () = {
    assert!(size_of::<CSiftPreaggCubeDesc>() == 152);
    assert!(size_of::<CSiftF2GranOffer>() == 168);
    assert!(offset_of!(CSiftPartDescHead, level) == 8);
    assert!(offset_of!(CSiftPartDescHead, nrows) == 56);
};
use crate::preagg::core::pred::sift_agg_preagg_vqual_month;
unsafe extern "C" {
    static session_timezone: *const c_void;
}
#[inline(always)]
pub(crate) const fn pag_floor_div(a: i64, b: i64) -> i64 {
    if b > 0 {
        a.div_euclid(b)
    } else {
        let q = a / b;
        if (a % b != 0) && ((a < 0) != (b < 0)) { q - 1 } else { q }
    }
}
#[inline(always)]
pub(crate) const fn pag_date_month(day: i32) -> i32 {
    let z = (day as i64) + 10_957 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    ((y - 2000) * 12 + (m - 1)) as i32
}
#[inline(always)]
pub(crate) const fn pag_month_first_day(month_id: i32) -> i32 {
    let fm = (month_id as i64).div_euclid(12);
    let mut y = 2000 + fm;
    let m = ((month_id as i64) - fm * 12) + 1;
    if m <= 2 {
        y -= 1;
    }
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468 - 10_957) as i32
}
#[inline]
pub(crate) const fn calendar_date_timestamp(day: i64) -> Option<i64> {
    if day == (i32::MIN as i64) {
        Some(i64::MIN)
    } else if day == (i32::MAX as i64) {
        Some(i64::MAX)
    } else if day < SIFT_TS_MIN_VALID / SIFT_DATEBIN_DAY || day >= SIFT_TS_END_VALID / SIFT_DATEBIN_DAY {
        None
    } else {
        Some(day * SIFT_DATEBIN_DAY)
    }
}
use crate::preagg::elem::is_month_dim;
#[inline]
const fn is_any_month_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_MONTH || kind == SIFT_PDIM_DATE_MONTH || kind == SIFT_PDIM_TS_MONTH
}
use crate::preagg::dist::{is_date_day_dim, trunc_is_date};
#[inline]
pub(crate) const fn day_is_month_start(day: i64) -> bool {
    day >= SIFT_PAG_MONTH_DAY_MIN
        && day <= SIFT_PAG_MONTH_DAY_MAX
        && (pag_month_first_day(pag_date_month(day as i32)) as i64) == day
}
#[inline]
pub(crate) const fn day_is_month_end(day: i64) -> bool {
    day >= SIFT_PAG_MONTH_DAY_MIN
        && day <= SIFT_PAG_MONTH_DAY_MAX
        && (pag_month_first_day(pag_date_month(day as i32) + 1) as i64) - 1 == day
}
use crate::map::month_day::pred_is_bound;
use crate::preagg::dist::zone_has_int_range;
use crate::preagg::elem::def_has_kinds;
/// The whole months of the days `lo..=hi`, and the days before and after them.
pub(crate) fn split_month_day(lo: i32, hi: i32) -> Option<CSiftPreaggMonthDaySplit> {
    if lo > hi || i64::from(lo) < SIFT_PAG_MONTH_DAY_MIN || i64::from(hi) > SIFT_PAG_MONTH_DAY_MAX {
        return None;
    }
    let mut res = CSiftPreaggMonthDaySplit::default();
    let add_boundary = |res: &mut CSiftPreaggMonthDaySplit, lo, hi| {
        if lo <= hi {
            res.boundary[res.nboundary as usize] = CSiftPreaggDateSpan { lo, hi };
            res.nboundary += 1;
        }
    };
    let (first, last) = (pag_date_month(lo), pag_date_month(hi));
    let first = first + i32::from(lo != pag_month_first_day(first));
    let last = last - i32::from(hi != pag_month_first_day(last + 1) - 1);
    if first > last {
        add_boundary(&mut res, lo, hi);
        return Some(res);
    }
    res.has_interior = true;
    (res.first_month, res.last_month) = (first, last);
    (res.interior_lo, res.interior_hi) = (pag_month_first_day(first), pag_month_first_day(last + 1) - 1);
    let (before, after) = (res.interior_lo - 1, res.interior_hi + 1);
    add_boundary(&mut res, lo, before);
    add_boundary(&mut res, after, hi);
    Some(res)
}
pub unsafe fn sift_agg_preagg_find_date_span(
    preds: *const SiftColPred,
    npred: c_int,
    schema: *const SiftColSchema,
    lo_idx_out: &mut c_int,
    hi_idx_out: &mut c_int,
    date_leaf_out: &mut c_int,
    split_out: *mut CSiftPreaggMonthDaySplit,
) -> bool {
    unsafe {
        if preds.is_null() || npred < 2 || schema.is_null() {
            return false;
        }
        let (ps, cols) = (sift_pg_base::guard::opt_slice(preds, npred as usize), (*schema).cols_ptr());
        let mut lo_idx = -1i32;
        let mut hi_idx = -1i32;
        let mut date_leaf = -1i32;
        let mut lo_day = 0i32;
        let mut hi_day = 0i32;
        for (i, p) in ps.iter().enumerate() {
            if p.col < 0 || p.nvals != 1 || p.vals.is_null() || !pred_is_bound(p.op) {
                continue;
            }
            if (*cols.add(p.col as usize)).col_type != SIFT_COLT_DATE {
                continue;
            }
            if date_leaf >= 0 && p.col != date_leaf {
                return false;
            }
            date_leaf = p.col;
            let v = (*p.vals).v.i as i32;
            if p.op == SIFT_COL_CMP_GE || p.op == SIFT_COL_CMP_GT {
                if lo_idx >= 0 {
                    return false;
                }
                lo_idx = i as i32;
                lo_day = v + i32::from(p.op == SIFT_COL_CMP_GT);
            } else {
                if hi_idx >= 0 {
                    return false;
                }
                hi_idx = i as i32;
                hi_day = v - i32::from(p.op == SIFT_COL_CMP_LT);
            }
        }
        if lo_idx < 0 || hi_idx < 0 {
            return false;
        }
        let Some(split) = split_month_day(lo_day, hi_day).filter(|sp| sp.has_interior && sp.nboundary > 0) else {
            return false;
        };
        *split_out = split;
        *lo_idx_out = lo_idx;
        *hi_idx_out = hi_idx;
        *date_leaf_out = date_leaf;
        true
    }
}
pub fn sift_agg_preagg_cube_is_month_for_leaf(cd: &CSiftPreaggCubeDesc, date_leaf: c_int) -> bool {
    let cdr = cd;
    let (mut has_month, mut has_day) = (false, false);
    for d in 0..usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS) {
        if c_int::from(cdr.dim_leaf[d]) != date_leaf {
            continue;
        }
        if is_date_day_dim(cdr.dim_kind[d]) {
            has_day = true;
        } else if is_month_dim(cdr.dim_kind[d]) {
            has_month = true;
        }
    }
    has_month && !has_day
}
pub fn sift_agg_preagg_cube_is_day_for_leaf(cd: &CSiftPreaggCubeDesc, date_leaf: c_int) -> bool {
    let cdr = cd;
    for d in 0..usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS) {
        if c_int::from(cdr.dim_leaf[d]) == date_leaf && is_date_day_dim(cdr.dim_kind[d]) {
            return true;
        }
    }
    false
}
pub(crate) fn sift_agg_preagg_full_month_days(lo: i64, hi: i64) -> i64 {
    if lo > hi || lo < SIFT_PAG_MONTH_DAY_MIN || hi > SIFT_PAG_MONTH_DAY_MAX {
        return 0;
    }
    let mut first = pag_date_month(lo as i32);
    if i64::from(pag_month_first_day(first)) < lo {
        first += 1;
    }
    let mut last = pag_date_month(hi as i32);
    if i64::from(pag_month_first_day(last + 1)) - 1 > hi {
        last -= 1;
    }
    if last < first { 0 } else { i64::from(pag_month_first_day(last + 1)) - i64::from(pag_month_first_day(first)) }
}
pub fn sift_agg_preagg_cube_has_month_dim(cdr: &CSiftPreaggCubeDesc) -> bool {
    for d in 0..usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS) {
        if is_any_month_dim(cdr.dim_kind[d]) {
            return true;
        }
    }
    false
}
pub unsafe fn sift_agg_preagg_date_bounds_month_viable(
    rdim: Option<StarDimView<'_>>,
    range_leaf: c_int,
    preds: *const SiftColPred,
    npred: c_int,
    date_leaf: c_int,
    allow_partial: bool,
    decided: &mut bool,
) -> bool {
    unsafe {
        *decided = false;
        if let Some(rdim) = rdim.filter(|_| range_leaf == date_leaf) {
            *decided = true;
            let has_month = |p: Period| sift_agg_preagg_full_month_days(p.lo, p.hi) > 0;
            return whole_months(rdim) || (allow_partial && rdim.periods().any(has_month));
        }
        if npred > 0 && !preds.is_null() {
            let ps = sift_pg_base::guard::opt_slice(preds, npred as usize);
            let mut has_lo = false;
            let mut has_hi = false;
            let mut lo_aligned = false;
            let mut hi_aligned = false;
            let mut lo = 0i64;
            let mut hi = 0i64;
            for pr in ps {
                if pr.col != date_leaf || pr.nvals != 1 || pr.vals.is_null() {
                    continue;
                }
                let v0 = &*pr.vals;
                if v0.isnull || v0.overflow {
                    continue;
                }
                let vi = v0.v.i;
                if pr.op == SIFT_COL_CMP_GE || pr.op == SIFT_COL_CMP_GT {
                    let d = vi + i64::from(pr.op == SIFT_COL_CMP_GT);
                    if !has_lo || d > lo {
                        lo = d;
                        has_lo = true;
                        lo_aligned = day_is_month_start(d);
                    }
                } else if pr.op == SIFT_COL_CMP_LE || pr.op == SIFT_COL_CMP_LT {
                    let d = vi - i64::from(pr.op == SIFT_COL_CMP_LT);
                    if !has_hi || d < hi {
                        hi = d;
                        has_hi = true;
                        hi_aligned = day_is_month_end(d);
                    }
                }
            }
            if has_lo && has_hi {
                *decided = true;
                if lo_aligned && hi_aligned {
                    return true;
                }
                return sift_agg_preagg_full_month_days(lo, hi) > 0;
            }
        }
        true
    }
}
