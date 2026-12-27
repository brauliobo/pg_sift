//! C-ABI FFI cutover for `src/col/f2/agg/map_preagg_month_day.c` (`col/f2/agg/ffi.h`):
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

use crate::common::host_alloc_in;
use crate::preagg::elem::range::sift_agg_preagg_range_month_aligned;
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggMonthDaySplit, SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN,
    sift_agg_preagg_split_month_day,
};
use sift_abi::col::{SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT};
use sift_pg_agg_plan::plan::star::push::sift_star_dim_range;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftColValue, SiftZone};

pub const MAP_RANGE_MD_PERIODS: usize = 16;
pub const MAP_RANGE_MD_BOUNDARY: usize = 32;

/// C-ABI mirror of `MapRangeSubSpan` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMapRangeSubSpan {
    pub lo: i32,
    pub hi: i32,
    pub row: u32,
}

/// C-ABI mirror of `MapRangeMonthDaySplit` (`src/col/f2/agg/ffi.h`).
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
        SIFT_COL_CMP_LT | SIFT_COL_CMP_LE | SIFT_COL_CMP_GT | SIFT_COL_CMP_GE
    )
}

/// Checks whether a month/day split has strictly more interior days than boundary days
/// (`sift_agg_map_month_day_split_ok`).
///
pub fn sift_agg_map_month_day_split_ok(sp: &CSiftPreaggMonthDaySplit) -> bool {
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
    rdim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    out: &mut CMapRangeMonthDaySplit,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut res = CMapRangeMonthDaySplit::default();
        if rdim.is_null() {
            *out = res;
            return false;
        }
        let nrng = crate::abi_readers::rdim_nrng(rdim);
        let disjoint = crate::abi_readers::rdim_disjoint(rdim);
        if nrng == 0 || (nrng as usize) > MAP_RANGE_MD_PERIODS || !disjoint {
            *out = res;
            return false;
        }
        if sift_agg_preagg_range_month_aligned(rdim) {
            *out = res;
            return false;
        }

        let mut interior_days = 0i64;
        let mut boundary_days = 0i64;
        for r in 0..nrng {
            let mut lo = 0i64;
            let mut hi = 0i64;
            if !sift_star_dim_range(rdim, r, &mut lo, &mut hi)
                || lo < SIFT_PAG_MONTH_DAY_MIN
                || hi > SIFT_PAG_MONTH_DAY_MAX
            {
                *out = res;
                return false;
            }
            let mut ps = CSiftPreaggMonthDaySplit::default();
            if !sift_agg_preagg_split_month_day(lo as i32, hi as i32, &mut ps) {
                *out = res;
                return false;
            }
            let ord = crate::abi_readers::rdim_ord(rdim, r);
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
                    *out = res;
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
        *out = res;
        res.ninterior > 0 && res.nboundary > 0 && interior_days > boundary_days
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nrng = nspans.max(0) as u32;
        let mut sz = 1u32;
        while sz < nrng {
            sz <<= 1;
        }
        let span_slice = if nrng == 0 || spans.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(spans, nrng as usize)
        };
        let mb = slice::from_raw_parts_mut(max_buf, (sz as usize) * 2);
        for i in 0..sz as usize {
            mb[(sz as usize) + i] = if i < span_slice.len() {
                i64::from(span_slice[i].hi)
            } else {
                i64::MIN
            };
        }
        let mut disjoint = true;
        for (i, sp) in span_slice.iter().enumerate() {
            *ord_buf.add(i) = sp.row;
            *lo_buf.add(i) = i64::from(sp.lo);
            *hi_buf.add(i) = i64::from(sp.hi);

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

        crate::abi_readers::rdim_init_sub(
            orig, sub_out, nrng, sz, ord_buf, lo_buf, hi_buf, max_buf, disjoint, hull_min, hull_max,
        );
    }
}

/// Classifies a granule's date zone against `rdim` and `rsplit` (`sift_agg_map_classify_range_zone`).
///
/// # Safety
/// `rdim`, `rsplit`, and the 3 boolean output pointers must be valid; `rz` may be null.
pub(crate) unsafe fn sift_agg_map_classify_range_zone(
    rdim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    sp: &CMapRangeMonthDaySplit,
    rz: *const SiftZone,
    skip_month: &mut bool,
    prefer_month: &mut bool,
    try_combine: &mut bool,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if rz.is_null() {
            *skip_month = true;
            *prefer_month = false;
            *try_combine = true;
            return;
        }
        let zr = &*rz;
        let zmin = zr.min_bits as i64;
        let zmax = zr.max_bits as i64;

        if zr.nnull == 0 {
            let mut any_ov = false;
            let mut straddle = false;
            let nrng = crate::abi_readers::rdim_nrng(rdim);
            for r in 0..nrng {
                let mut lo = 0i64;
                let mut hi = 0i64;
                if !sift_star_dim_range(rdim, r, &mut lo, &mut hi) || zmax < lo || zmin > hi {
                    continue;
                }
                any_ov = true;
                if zmin < lo || zmax > hi {
                    straddle = true;
                    break;
                }
            }
            if any_ov && !straddle {
                *skip_month = false;
                *prefer_month = true;
                *try_combine = false;
                return;
            }
        }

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
    tmp_lo: &mut SiftColValue,
    tmp_hi: &mut SiftColValue,
    sub_o: &mut CSiftF2GranOffer,
    orig_preds_out: &mut *mut SiftColPred,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *orig_preds_out = ptr::null_mut();
        if preds.is_null() || npred <= 0 || o.is_null() {
            return false;
        }
        (*tmp_lo).v.i = hull_lo;
        (*tmp_hi).v.i = hull_hi;
        let or = &*o;
        let mut orig_preds: *mut SiftColPred = ptr::null_mut();
        let mut sub_decided: *mut bool = ptr::null_mut();
        let mut rewrote = false;

        for k in 0..npred as usize {
            let p = &mut *preds.add(k);
            if p.col != range_leaf || p.nvals != 1 || p.vals.is_null() || !pred_is_bound(p.op) {
                continue;
            }
            let vi = (*p.vals).v.i;
            let is_lo = if p.op == SIFT_COL_CMP_GE || p.op == SIFT_COL_CMP_GT {
                if vi + i64::from(p.op == SIFT_COL_CMP_GT) > hull_lo {
                    continue;
                }
                true
            } else if p.op == SIFT_COL_CMP_LE || p.op == SIFT_COL_CMP_LT {
                if vi - i64::from(p.op == SIFT_COL_CMP_LT) < hull_hi {
                    continue;
                }
                false
            } else {
                continue;
            };

            if !rewrote {
                let pbytes = (npred as usize) * size_of::<SiftColPred>();
                orig_preds = host_alloc_in(cx, pbytes, 8, false).cast::<SiftColPred>();
                if orig_preds.is_null() {
                    return false;
                }
                ptr::copy_nonoverlapping(preds, orig_preds, npred as usize);
                if or.npreds == npred && !or.decided.is_null() {
                    sub_decided = host_alloc_in(cx, npred as usize, 1, false).cast::<bool>();
                    if !sub_decided.is_null() {
                        ptr::copy_nonoverlapping(or.decided, sub_decided, npred as usize);
                        sub_o.decided = sub_decided;
                    }
                }
                sub_o.rows_pass = false;
                rewrote = true;
            }
            p.op = if is_lo {
                SIFT_COL_CMP_GE
            } else {
                SIFT_COL_CMP_LE
            };
            p.vals = if is_lo { tmp_lo } else { tmp_hi };
            if !sub_decided.is_null() {
                *sub_decided.add(k) = false;
            }
        }
        *orig_preds_out = orig_preds;
        rewrote
    }
}
