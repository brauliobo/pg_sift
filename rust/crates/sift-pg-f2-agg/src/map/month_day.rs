use crate::preagg::elem::range::whole_months;
use crate::preagg::elem_month::{
    CSiftPreaggMonthDaySplit, SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN, split_month_day,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::col::{SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT};
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::pg::mem::palloc_aligned_in_checked;
use sift_pg_f2_storage::host::GranuleOffer;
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
#[inline]
pub(crate) const fn pred_is_bound(op: u32) -> bool {
    matches!(op, SIFT_COL_CMP_LT | SIFT_COL_CMP_LE | SIFT_COL_CMP_GT | SIFT_COL_CMP_GE)
}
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
/// Splits disjoint periods into whole months and the days around them; false when that does not pay.
pub(crate) fn sift_agg_map_split_range_dim(rdim: StarDimView<'_>) -> Option<CMapRangeMonthDaySplit> {
    let mut out = CMapRangeMonthDaySplit::default();
    let n = rdim.nperiods();
    if n == 0 || n > MAP_RANGE_MD_PERIODS || !rdim.as_raw().rng_disjoint || whole_months(rdim) {
        return None;
    }
    let (mut interior_days, mut boundary_days) = (0i64, 0i64);
    for r in 0..n {
        let p = rdim.period(r).filter(|p| p.lo >= SIFT_PAG_MONTH_DAY_MIN && p.hi <= SIFT_PAG_MONTH_DAY_MAX)?;
        let ps = split_month_day(p.lo as i32, p.hi as i32)?;
        if ps.has_interior {
            out.interior[out.ninterior as usize] =
                CMapRangeSubSpan { lo: ps.interior_lo, hi: ps.interior_hi, row: p.row };
            out.ninterior += 1;
            interior_days += i64::from(ps.interior_hi) - i64::from(ps.interior_lo) + 1;
        }
        for b in &ps.boundary[..ps.nboundary.clamp(0, 2) as usize] {
            out.boundary[out.nboundary as usize] = CMapRangeSubSpan { lo: b.lo, hi: b.hi, row: p.row };
            out.nboundary += 1;
            boundary_days += i64::from(b.hi) - i64::from(b.lo) + 1;
        }
    }
    (out.ninterior > 0 && out.nboundary > 0 && interior_days > boundary_days).then_some(out)
}
const _: () = assert!(MAP_RANGE_MD_BOUNDARY >= 2 * MAP_RANGE_MD_PERIODS);
pub(crate) unsafe fn sift_agg_map_build_sub_rdim(
    orig: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    spans: *const CMapRangeSubSpan,
    nspans: c_int,
    sub_out: *mut c_void,
    ord_buf: &mut [u32],
    lo_buf: &mut [i64],
    hi_buf: &mut [i64],
    max_buf: &mut [i64],
) {
    unsafe {
        let nrng = nspans.max(0) as u32;
        let sz = nrng.max(1).next_power_of_two();
        let span_slice =
            if nrng == 0 || spans.is_null() { &[][..] } else { sift_pg_base::guard::opt_slice(spans, nrng as usize) };
        let mb = &mut max_buf[..(sz as usize) * 2];
        for i in 0..sz as usize {
            mb[(sz as usize) + i] = if i < span_slice.len() { i64::from(span_slice[i].hi) } else { i64::MIN };
        }
        let mut disjoint = true;
        for (i, sp) in span_slice.iter().enumerate() {
            ord_buf[i] = sp.row;
            lo_buf[i] = i64::from(sp.lo);
            hi_buf[i] = i64::from(sp.hi);
            if i > 0 && i64::from(sp.lo) <= i64::from(span_slice[i - 1].hi) {
                disjoint = false;
            }
        }
        for i in (1..sz as usize).rev() {
            mb[i] = mb[2 * i].max(mb[2 * i + 1]);
        }
        let hull_min = if span_slice.is_empty() { 0 } else { i64::from(span_slice[0].lo) };
        let hull_max = if span_slice.is_empty() { -1 } else { mb[1] };
        use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
        let dst = &mut *sub_out.cast::<CSiftStarDim>();
        *dst = *orig.cast::<CSiftStarDim>();
        dst.shape.lo_inc = true;
        dst.shape.hi_inc = true;
        dst.nrng = nrng;
        dst.rng_size = sz;
        dst.rng_ord = ord_buf.as_mut_ptr();
        dst.rng_lo = lo_buf.as_mut_ptr();
        dst.rng_hi = hi_buf.as_mut_ptr();
        dst.rng_max = max_buf.as_mut_ptr();
        dst.rng_disjoint = disjoint;
        dst.hull_min = hull_min;
        dst.hull_max = hull_max;
    }
}
pub(crate) fn sift_agg_map_classify_range_zone(
    rdim: StarDimView<'_>,
    sp: &CMapRangeMonthDaySplit,
    rz: Option<&SiftZone>,
    skip_month: &mut bool,
    prefer_month: &mut bool,
    try_combine: &mut bool,
) {
    let Some(zr) = rz else {
        *skip_month = true;
        *prefer_month = false;
        *try_combine = true;
        return;
    };

    let (zmin, zmax) = (zr.min_bits as i64, zr.max_bits as i64);
    if zr.nnull == 0 {
        let mut touching = rdim.periods().filter(|p| p.overlaps(zmin, zmax)).peekable();
        if touching.peek().is_some() && touching.all(|p| p.covers(zmin, zmax)) {
            *skip_month = false;
            *prefer_month = true;
            *try_combine = false;
            return;
        }
    }
    let (mut ov_interior, mut ov_boundary) = (false, false);
    for item in &sp.interior[..sp.ninterior.clamp(0, MAP_RANGE_MD_PERIODS as i32) as usize] {
        if zmax >= i64::from(item.lo) && zmin <= i64::from(item.hi) {
            ov_interior = true;
            break;
        }
    }
    for item in &sp.boundary[..sp.nboundary.clamp(0, MAP_RANGE_MD_BOUNDARY as i32) as usize] {
        if zmax >= i64::from(item.lo) && zmin <= i64::from(item.hi) {
            ov_boundary = true;
            break;
        }
    }
    *skip_month = ov_boundary;
    *prefer_month = ov_interior && !ov_boundary;
    *try_combine = ov_interior && ov_boundary;
}
pub(crate) unsafe fn sift_agg_map_narrow_range_preds(
    cx: Option<&HostMemCtx>,
    or: &GranuleOffer<'_>,
    preds: *mut SiftColPred,
    npred: c_int,
    range_leaf: c_int,
    hull_lo: i64,
    hull_hi: i64,
    tmp_lo: &mut SiftColValue,
    tmp_hi: &mut SiftColValue,
    decided: &mut Vec<bool>,
    orig_preds_out: &mut *mut SiftColPred,
) -> Result<bool, sift_host::SiftError> {
    Ok(unsafe {
        *orig_preds_out = ptr::null_mut();
        if preds.is_null() || npred <= 0 {
            return Ok(false);
        }
        (*tmp_lo).v.i = hull_lo;
        (*tmp_hi).v.i = hull_hi;
        let mut orig_preds: *mut SiftColPred = ptr::null_mut();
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
                orig_preds = palloc_aligned_in_checked(sift_pg_base::pg::mem::context_ptr(cx), pbytes, 8, false)?
                    .cast::<SiftColPred>();

                sift_pg_base::guard::copy_opt(preds, orig_preds, npred as usize);
                if or.preds().len() == npred as usize {
                    decided.extend_from_slice(or.decided());
                }
                rewrote = true;
            }
            p.op = if is_lo { SIFT_COL_CMP_GE } else { SIFT_COL_CMP_LE };
            p.vals = if is_lo { tmp_lo } else { tmp_hi };
            if let Some(d) = decided.get_mut(k) {
                *d = false;
            }
        }
        *orig_preds_out = orig_preds;
        rewrote
    })
}
