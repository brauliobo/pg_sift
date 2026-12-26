//! C-ABI FFI cutover for `src/col/f2/agg/map_preagg_month_day.c` (`col/f2/agg/map_preagg_month_day.h`):
//! - `sift_agg_map_month_day_split_ok`
//! - `sift_agg_map_split_range_dim`
//! - `sift_agg_map_build_sub_rdim`
//! - `sift_agg_map_classify_range_zone`
//! - `sift_agg_map_narrow_range_preds`
//!
//! (`sift_agg_map_month_day_pair` is a thin PG catalog/planner function kept in `f2e_pg_hooks.c`.)

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};

use sift_abi::HostMemCtx;

use crate::agg_core::plan::star_push::sift_star_dim_range;
use crate::f2::agg::common::host_alloc_in;
use crate::f2::agg::preagg::elem::range::sift_agg_preagg_range_month_aligned;
use crate::f2::agg::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggMonthDaySplit, SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN,
    sift_agg_preagg_split_month_day,
};
use crate::f2::storage::l0::zone_verdict::{SiftColPred, SiftColValue, SiftZone};
use sift_abi::col::{SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_LE, SIFT_COLOP_LT};

pub const MAP_RANGE_MD_PERIODS: usize = 16;
pub const MAP_RANGE_MD_BOUNDARY: usize = 32;

/// C-ABI mirror of `MapRangeSubSpan` (`src/col/f2/agg/map_preagg_month_day.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMapRangeSubSpan {
    pub lo: i32,
    pub hi: i32,
    pub row: u32,
}

/// C-ABI mirror of `MapRangeMonthDaySplit` (`src/col/f2/agg/map_preagg_month_day.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapRangeMonthDaySplit {
    pub interior: [CMapRangeSubSpan; MAP_RANGE_MD_PERIODS],
    pub ninterior: c_int,
    pub boundary: [CMapRangeSubSpan; MAP_RANGE_MD_BOUNDARY],
    pub nboundary: c_int,
}

impl Default for CMapRangeMonthDaySplit {
    fn default() -> Self {
        Self {
            interior: [CMapRangeSubSpan::default(); MAP_RANGE_MD_PERIODS],
            ninterior: 0,
            boundary: [CMapRangeSubSpan::default(); MAP_RANGE_MD_BOUNDARY],
            nboundary: 0,
        }
    }
}

unsafe extern "C" {}

#[inline]
pub(crate) const fn pred_is_bound(op: u32) -> bool {
    matches!(
        op,
        SIFT_COLOP_LT | SIFT_COLOP_LE | SIFT_COLOP_GT | SIFT_COLOP_GE
    )
}

/// Checks whether a month/day split has strictly more interior days than boundary days
/// (`sift_agg_map_month_day_split_ok`).
///
/// # Safety
/// `split` may be null or a valid `CSiftPreaggMonthDaySplit` pointer.
pub unsafe fn sift_agg_map_month_day_split_ok(split: *const CSiftPreaggMonthDaySplit) -> bool {
    if split.is_null() {
        return false;
    }
    // SAFETY: `split` is non-null.
    let sp = unsafe { &*split };
    if sp.nboundary > 0 {
        let interior_days = i64::from(sp.interior_hi) - i64::from(sp.interior_lo) + 1;
        let mut boundary_days = 0i64;
        for i in 0..sp.nboundary.min(2) as usize {
            boundary_days += i64::from(sp.boundary[i].hi) - i64::from(sp.boundary[i].lo) + 1;
        }
        if interior_days <= boundary_days {
            return false;
        }
    }
    true
}

/// Splits a disjoint non-month-aligned `rdim` into interior month spans + boundary day spans
/// (`sift_agg_map_split_range_dim`).
///
/// # Safety
/// `out` must be valid; `rdim` may be null or a valid `SiftStarDim`.
pub(crate) unsafe fn sift_agg_map_split_range_dim(
    rdim: *const c_void,
    out: *mut CMapRangeMonthDaySplit,
) -> bool {
    if out.is_null() {
        return false;
    }
    let mut res = CMapRangeMonthDaySplit::default();
    if rdim.is_null() {
        // SAFETY: `out` is valid.
        unsafe { *out = res };
        return false;
    }
    // SAFETY: non-throwing C accessors.
    let nrng = unsafe { crate::f2::agg::abi_readers::rdim_nrng(rdim) };
    // SAFETY: non-throwing C accessor.
    let disjoint = unsafe { crate::f2::agg::abi_readers::rdim_disjoint(rdim) };
    if nrng == 0 || (nrng as usize) > MAP_RANGE_MD_PERIODS || !disjoint {
        // SAFETY: `out` is valid.
        unsafe { *out = res };
        return false;
    }
    // SAFETY: `rdim` is non-null.
    if unsafe { sift_agg_preagg_range_month_aligned(rdim) } {
        // SAFETY: `out` is valid.
        unsafe { *out = res };
        return false;
    }

    let mut interior_days = 0i64;
    let mut boundary_days = 0i64;
    for r in 0..nrng {
        let mut lo = 0i64;
        let mut hi = 0i64;
        // SAFETY: `r < nrng`.
        if !unsafe { sift_star_dim_range(rdim.cast(), r, &mut lo, &mut hi) }
            || lo < SIFT_PAG_MONTH_DAY_MIN
            || hi > SIFT_PAG_MONTH_DAY_MAX
        {
            // SAFETY: `out` is valid.
            unsafe { *out = res };
            return false;
        }
        let mut ps = CSiftPreaggMonthDaySplit::default();
        // SAFETY: `ps` is valid.
        if !unsafe { sift_agg_preagg_split_month_day(lo as i32, hi as i32, &mut ps) } {
            // SAFETY: `out` is valid.
            unsafe { *out = res };
            return false;
        }
        // SAFETY: `r < nrng`.
        let ord = unsafe { crate::f2::agg::abi_readers::rdim_ord(rdim, r) };
        if ps.has_interior {
            let idx = res.ninterior as usize;
            res.interior[idx] = CMapRangeSubSpan {
                lo: ps.interior_lo,
                hi: ps.interior_hi,
                row: ord,
            };
            res.ninterior += 1;
            interior_days += i64::from(ps.interior_hi) - i64::from(ps.interior_lo) + 1;
        }
        for b in 0..ps.nboundary.min(2) as usize {
            if (res.nboundary as usize) >= MAP_RANGE_MD_BOUNDARY {
                // SAFETY: `out` is valid.
                unsafe { *out = res };
                return false;
            }
            let idx = res.nboundary as usize;
            res.boundary[idx] = CMapRangeSubSpan {
                lo: ps.boundary[b].lo,
                hi: ps.boundary[b].hi,
                row: ord,
            };
            res.nboundary += 1;
            boundary_days += i64::from(ps.boundary[b].hi) - i64::from(ps.boundary[b].lo) + 1;
        }
    }
    // SAFETY: `out` is valid.
    unsafe { *out = res };
    res.ninterior > 0 && res.nboundary > 0 && interior_days > boundary_days
}

/// Builds a shallow `SiftStarDim` view over `spans[0..nspans]` using caller-owned buffers
/// (`sift_agg_map_build_sub_rdim`).
///
/// # Safety
/// All buffer pointers must have sufficient capacity for `nspans` and segment-tree size `2 * sz`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_agg_map_build_sub_rdim(
    orig: *const c_void,
    spans: *const CMapRangeSubSpan,
    nspans: c_int,
    sub_out: *mut c_void,
    ord_buf: *mut u32,
    lo_buf: *mut i64,
    hi_buf: *mut i64,
    max_buf: *mut i64,
) {
    let nrng = nspans.max(0) as u32;
    let mut sz = 1u32;
    while sz < nrng {
        sz <<= 1;
    }
    let span_slice = if nrng == 0 || spans.is_null() {
        &[][..]
    } else {
        // SAFETY: `spans` holds `nrng` entries.
        unsafe { slice::from_raw_parts(spans, nrng as usize) }
    };
    // SAFETY: `max_buf` holds `2 * sz` writable `i64`s.
    let mb = unsafe { slice::from_raw_parts_mut(max_buf, (sz as usize) * 2) };
    for i in 0..sz as usize {
        mb[(sz as usize) + i] = if i < span_slice.len() {
            i64::from(span_slice[i].hi)
        } else {
            i64::MIN
        };
    }
    let mut disjoint = true;
    for (i, sp) in span_slice.iter().enumerate() {
        // SAFETY: `i < nrng` within caller buffers.
        unsafe {
            *ord_buf.add(i) = sp.row;
            *lo_buf.add(i) = i64::from(sp.lo);
            *hi_buf.add(i) = i64::from(sp.hi);
        }
        if i > 0 && i64::from(sp.lo) <= i64::from(span_slice[i - 1].hi) {
            disjoint = false;
        }
    }
    for i in (1..sz as usize).rev() {
        mb[i] = mb[2 * i].max(mb[2 * i + 1]);
    }
    let hull_min = if span_slice.is_empty() {
        0
    } else {
        i64::from(span_slice[0].lo)
    };
    let hull_max = if span_slice.is_empty() { -1 } else { mb[1] };

    // SAFETY: non-throwing C struct copy & field setter for `SiftStarDim`.
    unsafe {
        crate::f2::agg::abi_readers::rdim_init_sub(
            orig, sub_out, nrng, sz, ord_buf, lo_buf, hi_buf, max_buf, disjoint, hull_min, hull_max,
        );
    }
}

/// Classifies a granule's date zone against `rdim` and `rsplit` (`sift_agg_map_classify_range_zone`).
///
/// # Safety
/// `rdim`, `rsplit`, and the 3 boolean output pointers must be valid; `rz` may be null.
pub(crate) unsafe fn sift_agg_map_classify_range_zone(
    rdim: *const c_void,
    rsplit: *const CMapRangeMonthDaySplit,
    rz: *const SiftZone,
    skip_month: *mut bool,
    prefer_month: *mut bool,
    try_combine: *mut bool,
) {
    if rz.is_null() {
        // SAFETY: output pointers are valid.
        unsafe {
            *skip_month = true;
            *prefer_month = false;
            *try_combine = true;
        }
        return;
    }
    // SAFETY: `rz` is non-null.
    let zr = unsafe { &*rz };
    let zmin = zr.min_bits as i64;
    let zmax = zr.max_bits as i64;

    if zr.nnull == 0 {
        let mut any_ov = false;
        let mut straddle = false;
        // SAFETY: non-throwing C accessor.
        let nrng = unsafe { crate::f2::agg::abi_readers::rdim_nrng(rdim) };
        for r in 0..nrng {
            let mut lo = 0i64;
            let mut hi = 0i64;
            // SAFETY: `r < nrng`.
            if !unsafe { sift_star_dim_range(rdim.cast(), r, &mut lo, &mut hi) }
                || zmax < lo
                || zmin > hi
            {
                continue;
            }
            any_ov = true;
            if zmin < lo || zmax > hi {
                straddle = true;
                break;
            }
        }
        if any_ov && !straddle {
            // SAFETY: output pointers are valid.
            unsafe {
                *skip_month = false;
                *prefer_month = true;
                *try_combine = false;
            }
            return;
        }
    }

    // SAFETY: `rsplit` is valid.
    let sp = unsafe { &*rsplit };
    let mut ov_interior = false;
    let mut ov_boundary = false;
    for item in &sp.interior[..sp.ninterior.clamp(0, MAP_RANGE_MD_PERIODS as c_int) as usize] {
        if zmax >= i64::from(item.lo) && zmin <= i64::from(item.hi) {
            ov_interior = true;
            break;
        }
    }
    for item in &sp.boundary[..sp.nboundary.clamp(0, MAP_RANGE_MD_BOUNDARY as c_int) as usize] {
        if zmax >= i64::from(item.lo) && zmin <= i64::from(item.hi) {
            ov_boundary = true;
            break;
        }
    }
    // SAFETY: output pointers are valid.
    unsafe {
        *skip_month = ov_boundary;
        *prefer_month = ov_interior && !ov_boundary;
        *try_combine = ov_interior && ov_boundary;
    }
}

/// Rewrites outer hull date bounds on `range_leaf` implied by `[hull_lo, hull_hi]`
/// (`sift_agg_map_narrow_range_preds`).
///
/// # Safety
/// All pointers must match `sift_agg_map_narrow_range_preds`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_agg_map_narrow_range_preds(
    cx: *mut HostMemCtx,
    o: *const CSiftF2GranOffer,
    preds: *mut SiftColPred,
    npred: c_int,
    range_leaf: c_int,
    hull_lo: i64,
    hull_hi: i64,
    tmp_lo: *mut SiftColValue,
    tmp_hi: *mut SiftColValue,
    sub_o: *mut CSiftF2GranOffer,
    orig_preds_out: *mut *mut SiftColPred,
) -> bool {
    // SAFETY: `orig_preds_out` is valid.
    unsafe { *orig_preds_out = ptr::null_mut() };
    if preds.is_null() || npred <= 0 || o.is_null() || sub_o.is_null() {
        return false;
    }
    // SAFETY: `tmp_lo` and `tmp_hi` are valid writable pointers.
    unsafe {
        (*tmp_lo).v.i = hull_lo;
        (*tmp_hi).v.i = hull_hi;
    }
    // SAFETY: `o` is valid.
    let or = unsafe { &*o };
    let mut orig_preds: *mut SiftColPred = ptr::null_mut();
    let mut sub_decided: *mut bool = ptr::null_mut();
    let mut rewrote = false;

    for k in 0..npred as usize {
        // SAFETY: `k < npred` within `preds`.
        let p = unsafe { &mut *preds.add(k) };
        if p.col != range_leaf || p.nvals != 1 || p.vals.is_null() || !pred_is_bound(p.op) {
            continue;
        }
        // SAFETY: `p.vals[0]` holds integer date value.
        let vi = unsafe { (*p.vals).v.i };
        let is_lo = if p.op == SIFT_COLOP_GE || p.op == SIFT_COLOP_GT {
            if vi + i64::from(p.op == SIFT_COLOP_GT) > hull_lo {
                continue;
            }
            true
        } else if p.op == SIFT_COLOP_LE || p.op == SIFT_COLOP_LT {
            if vi - i64::from(p.op == SIFT_COLOP_LT) < hull_hi {
                continue;
            }
            false
        } else {
            continue;
        };

        if !rewrote {
            let pbytes = (npred as usize) * size_of::<SiftColPred>();
            // SAFETY: allocates copy in `cx`.
            orig_preds = unsafe { host_alloc_in(cx, pbytes, 8, false) }.cast::<SiftColPred>();
            if orig_preds.is_null() {
                return false;
            }
            // SAFETY: copies `npred` predicates.
            unsafe { ptr::copy_nonoverlapping(preds, orig_preds, npred as usize) };
            if or.npreds == npred && !or.decided.is_null() {
                // SAFETY: allocates `npred` bools in `cx`.
                sub_decided = unsafe { host_alloc_in(cx, npred as usize, 1, false) }.cast::<bool>();
                if !sub_decided.is_null() {
                    // SAFETY: copies `npred` decided flags.
                    unsafe { ptr::copy_nonoverlapping(or.decided, sub_decided, npred as usize) };
                    // SAFETY: `sub_o` is valid.
                    unsafe { (*sub_o).decided = sub_decided };
                }
            }
            // SAFETY: `sub_o` is valid.
            unsafe { (*sub_o).rows_pass = false };
            rewrote = true;
        }
        p.op = if is_lo { SIFT_COLOP_GE } else { SIFT_COLOP_LE };
        p.vals = if is_lo { tmp_lo } else { tmp_hi };
        if !sub_decided.is_null() {
            // SAFETY: `k < npred` within `sub_decided`.
            unsafe { *sub_decided.add(k) = false };
        }
    }
    // SAFETY: `orig_preds_out` is valid.
    unsafe { *orig_preds_out = orig_preds };
    rewrote
}
