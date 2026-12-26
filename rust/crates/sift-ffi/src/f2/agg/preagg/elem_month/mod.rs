//! C-ABI FFI cutover for `src/col/f2/agg/preagg_elem_month.c` (`col/f2/agg/preagg_elem.h`):
//! partial-month planning, calendar start-date conversion, and range-period vector helpers.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_eb_vqual_active, sift_f2e_pg_pbind_pred_class, sift_f2e_pg_tz_date_trunc_eq,
};
pub(crate) mod plan;

pub use plan::*;

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::slice;

use crate::agg2_planner_ffi::star_probe::sift_star_gather_bits;
use crate::agg2_planner_ffi::star_probe::sift_star_gather_str;
use crate::agg2_planner_ffi::star_push::sift_star_dim_range;
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred, SiftZone};
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2e_f2agg_ffi::preagg_dist::bind::sift_agg_preagg_month_pred_verdict;
use crate::f2e_f2agg_ffi::preagg_elem::range::{
    sift_agg_preagg_load_range_zone, sift_agg_preagg_range_month_aligned,
    sift_agg_preagg_range_rows_distinct_ok,
};
use sift_abi::col::{
    SIFT_COLD_DERIVED, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_LE, SIFT_COLOP_LT, SIFT_COLS_INT,
    SIFT_COLS_VAR, SIFT_COLT_DATE,
};
pub use sift_abi::format::{SIFT_PDIM_DICT32, SIFT_PDIM_INT64};
use sift_abi::format::{SIFT_ZONE_FLOAT, SIFT_ZONE_NONE};

pub const SIFT_PAG_MONTH_DAY_MIN: i64 = -2_451_000;
pub const SIFT_PAG_MONTH_DAY_MAX: i64 = 106_751_000;
pub const SIFT_TS_MIN_VALID: i64 = -211_813_488_000_000_000;
pub const SIFT_TS_END_VALID: i64 = 9_223_371_331_200_000_000;
pub use crate::f2::agg::consts::SIFT_DATEBIN_DAY;
pub use crate::f2::agg::consts::SIFT_DATEBIN_MONTH;
pub use crate::f2::agg::consts::SIFT_DATEBIN_QUARTER;
pub use crate::f2::agg::consts::SIFT_DATEBIN_WEEK;
pub use crate::f2::agg::consts::SIFT_DATEBIN_YEAR;

pub use crate::f2::agg::consts::SIFT_PREAGG_MAX_DIST;
pub use crate::f2::storage::abi::consts::SIFT_PREAGG_MAX_DIMS;
pub use crate::f2::storage::abi::consts::SIFT_PREAGG_MAX_MEAS;

// SiftPreaggDimKind
pub use crate::f2::agg::consts::SIFT_PDIM_DATE_DAY;
pub use crate::f2::agg::consts::SIFT_PDIM_DATE_MONTH;
pub use crate::f2::agg::consts::SIFT_PDIM_DATE_YEAR;
pub use crate::f2::agg::consts::SIFT_PDIM_MONTH;
pub use crate::f2::agg::consts::SIFT_PDIM_TS_MONTH;

// SiftColStore / SiftColType / SiftColOp

// SiftZone flags

// SiftStarCls
use crate::f2::agg::consts::SSC_F64;
use crate::f2::agg::consts::SSC_STR;

// SiftPreaggPredClass
use crate::f2::agg::consts::SIFT_PPRED_UNRESOLVED;

/// C-ABI mirror of `SiftPreaggCubeDesc` (`src/col/f2/preagg/v2.h`, 152 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggCubeDesc {
    pub ndims: u8,
    pub nmeasures: u8,
    pub ndistinct: u8,
    pub flags: u8,
    pub gran_dir_off: u32,
    pub cells_off: u64,
    pub dim_leaf: [u16; SIFT_PREAGG_MAX_DIMS],
    pub dim_kind: [u8; SIFT_PREAGG_MAX_DIMS],
    pub meas_kind: [u8; SIFT_PREAGG_MAX_MEAS],
    pub meas_leaf: [u16; SIFT_PREAGG_MAX_MEAS],
    pub dist_leaf: [u16; SIFT_PREAGG_MAX_DIST],
    pub max_groups_per_gran: u32,
    pub bin_meas: u8,
    pub nsketches: u8,
    pub enum_leaf: u16,
    pub bin_cut: [f64; 2],
}

/// The head of `SiftPartDesc` that the aggregate reads.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartDescHead {
    pub part_gen: u64,
    pub level: u8,
    pub ext_flags: u8,
    pub _pad: [u8; 46],
    pub nrows: u64,
}

/// C-ABI mirror of `SiftF2GranOffer` (`src/col/f2/sink/sink.h`, 168 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2GranOffer {
    pub rel: *mut c_void,
    pub part: *const c_void,
    pub desc: *const CSiftPartDescHead,
    pub schema: *const SiftColSchema,
    pub g: u32,
    pub gd: *const CGranuleDesc,
    pub dead: *const c_void,
    pub snap: *mut c_void,
    pub preds: *const SiftColPred,
    pub psets: *mut c_void,
    pub npreds: c_int,
    pub decided: *const bool,
    pub zones: *const *const SiftZone,
    pub exceptions: *const bool,
    pub pend_hit: bool,
    pub patch: *const c_void,
    pub patch_attno: *const i16,
    pub px: *const c_void,
    pub vis: u32,
    pub phys: *const i16,
    pub rows_pass: bool,
}

impl CSiftF2GranOffer {
    /// The rows the offer covers: those of its granule, or of the whole part.
    ///
    /// # Safety
    /// `self.desc` must be valid, and `self.gd` null or valid.
    #[inline]
    pub unsafe fn nrows(&self) -> u64 {
        // SAFETY: caller contract.
        unsafe {
            self.gd
                .as_ref()
                .map_or_else(|| (*self.desc).nrows, |gd| u64::from(gd.nrows))
        }
    }

    /// Maps logical leaf id to physical leaf id in the offered part.
    ///
    /// # Safety
    /// When `self.phys` is non-null, `leaf` must be a valid non-negative index into `self.phys`.
    #[inline]
    pub unsafe fn offer_leaf(&self, leaf: i32) -> i32 {
        if self.phys.is_null() {
            leaf
        } else {
            // SAFETY: caller guarantees `leaf` is a valid index into `self.phys`.
            i32::from(unsafe { *self.phys.add(leaf as usize) })
        }
    }
}

/// C-ABI mirror of `SiftPreaggDateSpan` (`src/col/f2/agg/preagg_elem.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggDateSpan {
    pub lo: i32,
    pub hi: i32,
}

/// C-ABI mirror of `SiftPreaggMonthDaySplit` (`src/col/f2/agg/preagg_elem.h`).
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

/// C-ABI mirror of `SiftPreaggMonthPlan` (`src/col/f2/agg/preagg_elem.h`).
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

use crate::f2e_f2agg_ffi::preagg_core_ffi::pred::sift_agg_preagg_vqual_month;

unsafe extern "C" {

    // Thin non-throwing / PG_TRY-guarded C helpers in `f2e_pg_hooks.c`.

    static session_timezone: *const c_void;
}

#[inline(always)]
pub(crate) const fn pag_floor_div(a: i64, b: i64) -> i64 {
    if b > 0 {
        a.div_euclid(b)
    } else {
        let q = a / b;
        if (a % b != 0) && ((a < 0) != (b < 0)) {
            q - 1
        } else {
            q
        }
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
const fn calendar_date_timestamp(day: i64) -> Option<i64> {
    if day == (i32::MIN as i64) {
        Some(i64::MIN)
    } else if day == (i32::MAX as i64) {
        Some(i64::MAX)
    } else if day < SIFT_TS_MIN_VALID / SIFT_DATEBIN_DAY
        || day >= SIFT_TS_END_VALID / SIFT_DATEBIN_DAY
    {
        None
    } else {
        Some(day * SIFT_DATEBIN_DAY)
    }
}

#[inline]
const fn is_month_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_MONTH || kind == SIFT_PDIM_DATE_MONTH
}

#[inline]
const fn is_any_month_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_MONTH || kind == SIFT_PDIM_DATE_MONTH || kind == SIFT_PDIM_TS_MONTH
}

#[inline]
const fn is_date_day_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_INT64 || kind == SIFT_PDIM_DATE_DAY
}

#[inline]
const fn trunc_is_date(kind: u8) -> bool {
    kind >= SIFT_PDIM_DATE_DAY && kind <= SIFT_PDIM_DATE_YEAR
}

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

#[inline]
const fn zone_has_int_range(z: &SiftZone) -> bool {
    (z.flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) == 0
}

#[inline]
const fn pred_is_bound(op: u32) -> bool {
    matches!(
        op,
        SIFT_COLOP_LT | SIFT_COLOP_LE | SIFT_COLOP_GT | SIFT_COLOP_GE
    )
}

#[inline]
unsafe fn def_has_kinds(d: &SiftColDef) -> bool {
    if d.store == SIFT_COLS_VAR || d.lane != 0 || (d.flags & SIFT_COLD_DERIVED) != 0 {
        return false;
    }
    // SAFETY: `d.path` is a NUL-terminated C string.
    !d.path.is_null() && unsafe { *d.path } != 0
}

/// Splits inclusive `[lo, hi]` days into interior full calendar months + boundary edge days
/// (`sift_agg_preagg_split_month_day`).
///
/// # Safety
/// `out` must be a valid writable pointer.
pub(crate) unsafe fn sift_agg_preagg_split_month_day(
    lo: i32,
    hi: i32,
    out: *mut CSiftPreaggMonthDaySplit,
) -> bool {
    if out.is_null() {
        return false;
    }
    let mut res = CSiftPreaggMonthDaySplit::default();
    if lo > hi || i64::from(lo) < SIFT_PAG_MONTH_DAY_MIN || i64::from(hi) > SIFT_PAG_MONTH_DAY_MAX {
        // SAFETY: `out` is valid.
        unsafe { *out = res };
        return false;
    }
    let m_lo = pag_date_month(lo);
    let m_hi = pag_date_month(hi);
    let m_lo_start = pag_month_first_day(m_lo);
    let m_hi_end = pag_month_first_day(m_hi + 1) - 1;
    let first_full = if lo == m_lo_start { m_lo } else { m_lo + 1 };
    let last_full = if hi == m_hi_end { m_hi } else { m_hi - 1 };
    if first_full <= last_full {
        res.has_interior = true;
        res.first_month = first_full;
        res.last_month = last_full;
        res.interior_lo = pag_month_first_day(first_full);
        res.interior_hi = pag_month_first_day(last_full + 1) - 1;
        if lo < res.interior_lo {
            let idx = res.nboundary as usize;
            res.boundary[idx] = CSiftPreaggDateSpan {
                lo,
                hi: res.interior_lo - 1,
            };
            res.nboundary += 1;
        }
        if hi > res.interior_hi {
            let idx = res.nboundary as usize;
            res.boundary[idx] = CSiftPreaggDateSpan {
                lo: res.interior_hi + 1,
                hi,
            };
            res.nboundary += 1;
        }
    } else {
        res.boundary[0] = CSiftPreaggDateSpan { lo, hi };
        res.nboundary = 1;
    }
    // SAFETY: `out` is valid.
    unsafe { *out = res };
    true
}

/// Finds a single-date-leaf `[lo, hi]` span with both interior full months and boundary days
/// (`sift_agg_preagg_find_date_span`).
///
/// # Safety
/// All output pointers and `preds`/`schema` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_find_date_span(
    preds: *const SiftColPred,
    npred: c_int,
    schema: *const SiftColSchema,
    lo_idx_out: *mut c_int,
    hi_idx_out: *mut c_int,
    date_leaf_out: *mut c_int,
    split_out: *mut CSiftPreaggMonthDaySplit,
) -> bool {
    if preds.is_null() || npred < 2 || schema.is_null() {
        return false;
    }
    // SAFETY: `preds` holds `npred` entries.
    let ps = unsafe { slice::from_raw_parts(preds, npred as usize) };
    // SAFETY: `schema` is valid.
    let cols = unsafe { (*schema).cols }.cast::<SiftColDef>();
    let mut lo_idx = -1i32;
    let mut hi_idx = -1i32;
    let mut date_leaf = -1i32;
    let mut lo_day = 0i32;
    let mut hi_day = 0i32;

    for (i, p) in ps.iter().enumerate() {
        if p.col < 0 || p.nvals != 1 || p.vals.is_null() || !pred_is_bound(p.op) {
            continue;
        }
        // SAFETY: `p.col` indexes `cols`.
        if unsafe { (*cols.add(p.col as usize)).col_type } != SIFT_COLT_DATE {
            continue;
        }
        if date_leaf >= 0 && p.col != date_leaf {
            return false;
        }
        date_leaf = p.col;
        // SAFETY: `p.vals[0]` holds integer date value.
        let v = unsafe { (*p.vals).v.i } as i32;
        if p.op == SIFT_COLOP_GE || p.op == SIFT_COLOP_GT {
            if lo_idx >= 0 {
                return false;
            }
            lo_idx = i as i32;
            lo_day = v + i32::from(p.op == SIFT_COLOP_GT);
        } else {
            if hi_idx >= 0 {
                return false;
            }
            hi_idx = i as i32;
            hi_day = v - i32::from(p.op == SIFT_COLOP_LT);
        }
    }
    if lo_idx < 0 || hi_idx < 0 {
        return false;
    }
    // SAFETY: `split_out` is valid.
    if !unsafe { sift_agg_preagg_split_month_day(lo_day, hi_day, split_out) } {
        return false;
    }
    // SAFETY: `split_out` was just written.
    let sp = unsafe { &*split_out };
    if !sp.has_interior || sp.nboundary <= 0 {
        return false;
    }
    // SAFETY: output pointers are valid.
    unsafe {
        *lo_idx_out = lo_idx;
        *hi_idx_out = hi_idx;
        *date_leaf_out = date_leaf;
    }
    true
}

/// Returns whether cube `cd` stores `date_leaf` at month grain without day grain
/// (`sift_agg_preagg_cube_is_month_for_leaf`).
///
/// # Safety
/// `cd` may be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_cube_is_month_for_leaf(
    cd: *const CSiftPreaggCubeDesc,
    date_leaf: c_int,
) -> bool {
    if cd.is_null() {
        return false;
    }
    // SAFETY: `cd` is non-null.
    let cdr = unsafe { &*cd };
    let mut has_month = false;
    let mut has_day = false;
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

/// Returns whether cube `cd` stores `date_leaf` at day grain (`sift_agg_preagg_cube_is_day_for_leaf`).
///
/// # Safety
/// `cd` may be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_cube_is_day_for_leaf(
    cd: *const CSiftPreaggCubeDesc,
    date_leaf: c_int,
) -> bool {
    if cd.is_null() {
        return false;
    }
    // SAFETY: `cd` is non-null.
    let cdr = unsafe { &*cd };
    for d in 0..usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS) {
        if c_int::from(cdr.dim_leaf[d]) == date_leaf && is_date_day_dim(cdr.dim_kind[d]) {
            return true;
        }
    }
    false
}

/// Counts days in `[lo, hi]` belonging to whole calendar months (`sift_agg_preagg_full_month_days`).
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
    if last < first {
        0
    } else {
        i64::from(pag_month_first_day(last + 1)) - i64::from(pag_month_first_day(first))
    }
}

/// Returns whether cube `cd` has any month-grain dimension (`sift_agg_preagg_cube_has_month_dim`).
///
/// # Safety
/// `cd` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_cube_has_month_dim(
    cd: *const CSiftPreaggCubeDesc,
) -> bool {
    if cd.is_null() {
        return false;
    }
    // SAFETY: `cd` is non-null.
    let cdr = unsafe { &*cd };
    for d in 0..usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS) {
        if is_any_month_dim(cdr.dim_kind[d]) {
            return true;
        }
    }
    false
}

/// Decides whether date bounds allow a month-grain cube (`sift_agg_preagg_date_bounds_month_viable`).
///
/// # Safety
/// `decided` must be valid; `rdim` and `preds` may be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_date_bounds_month_viable(
    rdim: *const c_void,
    range_leaf: c_int,
    preds: *const SiftColPred,
    npred: c_int,
    date_leaf: c_int,
    allow_partial: bool,
    decided: *mut bool,
) -> bool {
    // SAFETY: `decided` is valid.
    unsafe { *decided = false };
    if !rdim.is_null() && range_leaf == date_leaf {
        // SAFETY: `decided` is valid.
        unsafe { *decided = true };
        // SAFETY: `rdim` is non-null.
        if unsafe { sift_agg_preagg_range_month_aligned(rdim) } {
            return true;
        }
        if !allow_partial {
            return false;
        }
        // SAFETY: non-throwing C accessor.
        let nrng = unsafe { crate::f2e_f2agg_ffi::rdim_nrng(rdim) };
        for r in 0..nrng {
            let mut lo = 0i64;
            let mut hi = 0i64;
            // SAFETY: `r < nrng` within `rdim`.
            if unsafe { sift_star_dim_range(rdim.cast(), r, &mut lo, &mut hi) }
                && sift_agg_preagg_full_month_days(lo, hi) > 0
            {
                return true;
            }
        }
        return false;
    }
    if npred > 0 && !preds.is_null() {
        // SAFETY: `preds` holds `npred` entries.
        let ps = unsafe { slice::from_raw_parts(preds, npred as usize) };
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
            // SAFETY: `pr.vals[0]` is valid.
            let v0 = unsafe { &*pr.vals };
            if v0.isnull || v0.overflow {
                continue;
            }
            // SAFETY: integer date value uses union field `i`.
            let vi = unsafe { v0.v.i };
            if pr.op == SIFT_COLOP_GE || pr.op == SIFT_COLOP_GT {
                let d = vi + i64::from(pr.op == SIFT_COLOP_GT);
                if !has_lo || d > lo {
                    lo = d;
                    has_lo = true;
                    lo_aligned = day_is_month_start(d);
                }
            } else if pr.op == SIFT_COLOP_LE || pr.op == SIFT_COLOP_LT {
                let d = vi - i64::from(pr.op == SIFT_COLOP_LT);
                if !has_hi || d < hi {
                    hi = d;
                    has_hi = true;
                    hi_aligned = day_is_month_end(d);
                }
            }
        }
        if has_lo && has_hi {
            // SAFETY: `decided` is valid.
            unsafe { *decided = true };
            if lo_aligned && hi_aligned {
                return true;
            }
            return sift_agg_preagg_full_month_days(lo, hi) > 0;
        }
    }
    true
}
