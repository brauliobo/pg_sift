use super::*;
use crate::common::host_alloc_in;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_pg_agg_exec::{CSiftStrView, CSiftVec, SVEC_F64, SVEC_I64, SVEC_STRVIEW};
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone, ZoneVerdict};
use sift_vec::{VEC_LEN, VEC_WORDS};
unsafe fn match_range_span_month(
    rdim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    rdim_nrng: u32,
    m_lo: i64,
    m_hi: i64,
    mrows: *mut u32,
    nm: &mut u32,
) -> bool {
    unsafe {
        let mut straddle = false;
        for r in 0..rdim_nrng {
            let (mut lo, mut hi) = (0i64, 0i64);
            if !(sift_star_dim_range(rdim, r, &mut lo, &mut hi)) || m_hi < lo || m_lo > hi {
                continue;
            }
            if lo <= m_lo && m_hi <= hi {
                *mrows.add(*nm as usize) = crate::abi_readers::rdim_ord(rdim, r);
                *nm += 1;
            } else {
                straddle = true;
            }
        }
        straddle
    }
}
pub unsafe fn sift_agg_preagg_date_span_to_dim(
    kind: u32,
    dlo: i64,
    dhi: i64,
    lo_out: &mut i64,
    hi_out: &mut i64,
) -> bool {
    unsafe {
        let kind = kind as u8;
        if kind == SIFT_PDIM_INT64 {
            *lo_out = dlo;
            *hi_out = dhi;
            return true;
        }
        if trunc_is_date(kind) {
            if kind == SIFT_PDIM_DATE_DAY {
                let (Some(tlo), Some(thi)) =
                    (calendar_date_timestamp(dlo), calendar_date_timestamp(dhi))
                else {
                    return false;
                };
                *lo_out = tlo;
                *hi_out = thi;
                return true;
            }
            if kind == SIFT_PDIM_DATE_MONTH
                && dlo >= SIFT_PAG_MONTH_DAY_MIN
                && dhi <= SIFT_PAG_MONTH_DAY_MAX
            {
                let (mut ok1, mut ok2) = (false, false);
                let mlo = sift_agg_preagg_month_start_date(pag_date_month(dlo as i32), &mut ok1);
                let mhi = sift_agg_preagg_month_start_date(pag_date_month(dhi as i32), &mut ok2);
                if !ok1 || !ok2 {
                    return false;
                }
                let (Some(tlo), Some(thi)) = (
                    calendar_date_timestamp(i64::from(mlo)),
                    calendar_date_timestamp(i64::from(mhi)),
                ) else {
                    return false;
                };
                *lo_out = tlo;
                *hi_out = thi;
                return true;
            }
            return false;
        }
        if kind == SIFT_PDIM_MONTH && dlo >= SIFT_PAG_MONTH_DAY_MIN && dhi <= SIFT_PAG_MONTH_DAY_MAX
        {
            *lo_out = i64::from(pag_date_month(dlo as i32));
            *hi_out = i64::from(pag_date_month(dhi as i32));
            return true;
        }
        false
    }
}
pub unsafe fn sift_agg_preagg_partial_months(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    cd: *const CSiftPreaggCubeDesc,
    preds: *const SiftColPred,
    npred: c_int,
    pred_dim: *const c_int,
    rdim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    range_leaf: c_int,
    distinct_pay: bool,
    rpay: *const c_int,
    nkeys: c_int,
    pb: *mut c_void,
    eb: *const c_void,
    month_dim: c_int,
    date_leaf: c_int,
    match_rows: *mut *mut u32,
    match_cap: *mut u32,
    out: *mut CSiftPreaggMonthPlan,
) -> bool {
    unsafe {
        *out = CSiftPreaggMonthPlan {
            partial: false,
            any_boundary: false,
            month_dim: -1,
            date_leaf: -1,
            nmonths: 0,
            months: ptr::null_mut(),
        };
        let dleaf = if date_leaf >= 0 {
            date_leaf
        } else {
            range_leaf
        };
        if o.is_null() || cd.is_null() || dleaf < 0 || month_dim < 0 {
            return false;
        }
        let (or, cdr) = (&*o, &*cd);
        let phys = or.offer_leaf(dleaf);
        if phys < 0
            || !is_month_dim(cdr.dim_kind[month_dim as usize])
            || c_int::from(cdr.dim_leaf[month_dim as usize]) != phys
        {
            return false;
        }
        if !rdim.is_null() && range_leaf >= 0 && range_leaf != dleaf {
            return false;
        }
        let def = &*(*or.schema).cols.add(dleaf as usize);
        if def.lanes > 1
            || def.parent >= 0
            || def.lane != 0
            || def.store != SIFT_COLS_INT
            || def.col_type != SIFT_COLT_DATE
        {
            return false;
        }
        if def_has_kinds(def) {
            return false;
        }
        let mut part_z = SiftZone::default();
        let (mut z, mut empty) = (ptr::null(), false);
        if !sift_agg_preagg_load_range_zone(
            o,
            pcx,
            phys,
            pb.cast(),
            &mut part_z,
            &mut z,
            &mut empty,
        ) || empty
            || z.is_null()
        {
            return false;
        }
        let zr = &*z;
        if !zone_has_int_range(zr) {
            return false;
        }
        let (zmin, zmax) = (zr.min_bits as i64, zr.max_bits as i64);
        if zmin < SIFT_PAG_MONTH_DAY_MIN || zmax > SIFT_PAG_MONTH_DAY_MAX {
            return false;
        }
        let z_mlo = pag_date_month(zmin as i32);
        let z_mhi = pag_date_month(zmax as i32);
        if i64::from(z_mhi) - i64::from(z_mlo) > 4096 {
            return false;
        }
        let rdim_nrng = if rdim.is_null() {
            0
        } else {
            crate::abi_readers::rdim_nrng(rdim)
        };
        if !rdim.is_null()
            && !match_rows.is_null()
            && !match_cap.is_null()
            && !crate::common::ensure_u32_buf(pcx, match_rows, match_cap, rdim_nrng)
        {
            return false;
        }
        let pred_class = sift_f2e_pg_pbind_pred_class(pb);
        let active_vq = sift_f2e_pg_eb_vqual_active(eb);
        let mut months: *mut i32 = ptr::null_mut();
        let mut nmonths = 0i32;
        for m in z_mlo..=z_mhi {
            let m_lo = i64::from(pag_month_first_day(m));
            let m_hi = i64::from(pag_month_first_day(m + 1)) - 1;
            let (mut m_empty, mut boundary) = (false, false);
            for k in 0..npred.max(0) as usize {
                let cls = if pred_class.is_null() {
                    SIFT_PPRED_UNRESOLVED
                } else {
                    *pred_class.add(k)
                };
                let has_pdim = if pred_dim.is_null() {
                    false
                } else {
                    *pred_dim.add(k) >= 0
                };
                if cls != SIFT_PPRED_UNRESOLVED || has_pdim {
                    continue;
                }
                let v = sift_agg_preagg_month_pred_verdict(preds.add(k), m);
                if v == ZoneVerdict::ZNone {
                    m_empty = true;
                    break;
                }
                if v != ZoneVerdict::ZAll {
                    boundary = true;
                }
            }
            if m_empty {
                continue;
            }
            if !rdim.is_null() {
                let (mut nm, mrows) = (0u32, *match_rows);
                let straddle = match_range_span_month(rdim, rdim_nrng, m_lo, m_hi, mrows, &mut nm);
                if straddle {
                    boundary = true;
                } else if nm == 0 {
                    continue;
                } else if nm > 1 && distinct_pay {
                    if !sift_agg_preagg_range_rows_distinct_ok(rdim, rpay, nkeys, mrows, nm) {
                        boundary = true;
                    }
                }
            }
            if !boundary && !active_vq.is_null() {
                let vv = sift_agg_preagg_vqual_month(active_vq.cast(), m);
                if vv == ZoneVerdict::ZNone {
                    continue;
                }
                if vv != ZoneVerdict::ZAll {
                    boundary = true;
                }
            }
            if boundary {
                (*out).any_boundary = true;
                continue;
            }
            if months.is_null() {
                let cap = ((z_mhi - z_mlo + 1) as usize) * size_of::<i32>();
                months = host_alloc_in(pcx, cap, 4, false).cast::<i32>();
                if months.is_null() {
                    return false;
                }
            }
            *months.add(nmonths as usize) = m;
            nmonths += 1;
        }
        if nmonths == 0 {
            return false;
        }
        (*out).partial = true;
        (*out).month_dim = month_dim;
        (*out).date_leaf = dleaf;
        (*out).nmonths = nmonths;
        (*out).months = months;
        true
    }
}
const TZ_TRUNC_CACHE_LEN: usize = 64;
#[derive(Copy, Clone)]
struct TzTruncCacheEntry {
    tz: usize,
    d0: i32,
    stride: i64,
    ok: bool,
}
impl TzTruncCacheEntry {
    const fn empty() -> Self {
        Self {
            tz: 0,
            d0: 0,
            stride: 0,
            ok: false,
        }
    }
}
sift_pg_base::pg_backend_local! {
    static TZ_TRUNC_CACHE: RefCell<[TzTruncCacheEntry; TZ_TRUNC_CACHE_LEN]> =
        const { RefCell::new([TzTruncCacheEntry::empty(); TZ_TRUNC_CACHE_LEN]) };
}
#[inline(never)]
fn cal_start_date_slow(tz: usize, slot: usize, d0: i32, stride: i64) -> bool {
    let d1 = if stride == SIFT_DATEBIN_WEEK {
        d0 + 6
    } else if stride == SIFT_DATEBIN_MONTH {
        pag_month_first_day(pag_date_month(d0) + 1) - 1
    } else if stride == SIFT_DATEBIN_QUARTER {
        pag_month_first_day(pag_date_month(d0) + 3) - 1
    } else if stride == SIFT_DATEBIN_YEAR {
        pag_month_first_day(pag_date_month(d0) + 12) - 1
    } else {
        d0
    };
    let ok = i64::from(d0) >= SIFT_PAG_MONTH_DAY_MIN
        && i64::from(d1) <= SIFT_PAG_MONTH_DAY_MAX
        && unsafe {
            sift_f2e_pg_tz_date_trunc_eq(d0, d1, stride, SiftErrBuf::uninit_header().as_mut_ptr())
        };
    if tz != 0 {
        TZ_TRUNC_CACHE.with(|c| {
            c.borrow_mut()[slot] = TzTruncCacheEntry { tz, d0, stride, ok };
        });
    }
    ok
}
#[inline(always)]
pub(crate) fn cal_start_date_inner(d0: i32, stride: i64) -> Option<i32> {
    let tz = unsafe { ptr::read_volatile(&raw const session_timezone) } as usize;
    let slot = (((d0 as u32).wrapping_mul(0x9E37_79B1)) ^ (stride as u32)) as usize
        & (TZ_TRUNC_CACHE_LEN - 1);
    if tz != 0 {
        let hit = TZ_TRUNC_CACHE.with(|c| {
            let e = c.borrow()[slot];
            (e.tz == tz && e.d0 == d0 && e.stride == stride).then_some(e.ok)
        });
        if let Some(ok) = hit {
            return ok.then_some(d0);
        }
    }
    cal_start_date_slow(tz, slot, d0, stride).then_some(d0)
}
pub fn sift_agg_preagg_cal_start_date(d0: i32, stride: i64, ok: &mut bool) -> i32 {
    match cal_start_date_inner(d0, stride) {
        Some(v) => {
            *ok = true;
            v
        }
        None => {
            *ok = false;
            0
        }
    }
}
pub unsafe fn sift_agg_preagg_month_start_date(month_id: i32, ok: *mut bool) -> i32 {
    unsafe {
        let d0 = pag_month_first_day(month_id);
        match cal_start_date_inner(d0, SIFT_DATEBIN_MONTH) {
            Some(v) => {
                *ok = true;
                v
            }
            None => {
                *ok = false;
                0
            }
        }
    }
}
pub unsafe fn sift_agg_preagg_star_vec_type(
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    pay: c_int,
) -> u32 {
    match unsafe { crate::abi_readers::rdim_pcls(&*dim, pay) } {
        SSC_STR => SVEC_STRVIEW,
        SSC_F64 => SVEC_F64,
        _ => SVEC_I64,
    }
}
#[inline]
pub(crate) unsafe fn star_gather_str_one(
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    pay: c_int,
    row1: u32,
) -> Option<CSiftStrView> {
    if row1 == 0 || dim.is_null() {
        return None;
    }
    unsafe {
        let d = &*dim;
        let p = pay as usize;
        let idx = row1 - 1;
        if crate::two::core::abi::star_pay_null(d, p, idx) {
            return None;
        }
        let off = crate::two::core::abi::star_pay_bits(d, p, idx) as usize;
        let len = crate::two::core::abi::star_pay_len(d, p, idx);
        Some(crate::map::abi::make_str_view(d.arena.add(off).cast(), len))
    }
}
#[inline]
pub(crate) unsafe fn star_gather_bits_one(
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    pay: c_int,
    row1: u32,
) -> Option<u64> {
    if row1 == 0 || dim.is_null() {
        return None;
    }
    unsafe {
        let d = &*dim;
        let p = pay as usize;
        let idx = row1 - 1;
        if crate::two::core::abi::star_pay_null(d, p, idx) {
            return None;
        }
        Some(crate::two::core::abi::star_pay_bits(d, p, idx))
    }
}
#[inline]
unsafe fn range_gather(
    dim: *const c_void,
    pay: c_int,
    dr: u32,
    v: &mut CSiftVec,
    pos: usize,
) -> bool {
    unsafe {
        if v.r#type == SVEC_STRVIEW {
            if let Some(sv) = star_gather_str_one(dim.cast(), pay, dr) {
                *v.data.cast::<CSiftStrView>().add(pos) = sv;
                true
            } else {
                *v.data.cast::<CSiftStrView>().add(pos) = CSiftStrView::empty();
                false
            }
        } else if let Some(val) = star_gather_bits_one(dim.cast(), pay, dr) {
            core::ptr::write_unaligned(v.data.cast::<u64>().add(pos), val);
            true
        } else {
            core::ptr::write_unaligned(v.data.cast::<u64>().add(pos), 0);
            false
        }
    }
}
pub(crate) unsafe fn sift_agg_preagg_range_set_period(
    dim: *const c_void,
    row: u32,
    rpay: *const c_int,
    nkeys: c_int,
    rvec: *mut CSiftVec,
    rvalid: *mut *mut u64,
) {
    unsafe {
        for (i, &pay) in opt_slice(rpay, nkeys.max(0) as usize).iter().enumerate() {
            if pay < 0 {
                continue;
            }
            let v = &mut *rvec.add(i);
            let valid = range_gather(dim, pay, row + 1, v, 0);
            if v.r#type == SVEC_STRVIEW {
                let dst = {
                    let ptr: *mut CSiftStrView = v.data.cast();
                    sift_pg_base::guard::opt_slice_mut(ptr, VEC_LEN)
                };
                let v0 = dst[0];
                dst[1..].fill(v0);
            } else {
                let dst = {
                    let ptr: *mut u64 = v.data.cast();
                    sift_pg_base::guard::opt_slice_mut(ptr, VEC_LEN)
                };
                let v0 = dst[0];
                dst[1..].fill(v0);
            }
            v.all_valid = valid;
            let rv = *rvalid.add(i);
            sift_pg_base::guard::opt_slice_mut(rv, VEC_WORDS).fill(if valid {
                u64::MAX
            } else {
                0
            });
        }
    }
}
pub unsafe fn sift_agg_preagg_range_set_period_row(
    dim: *const c_void,
    row: u32,
    rpay: *const c_int,
    nkeys: c_int,
    rvec: *mut CSiftVec,
    rvalid: *mut *mut u64,
    pos: u32,
) {
    unsafe {
        let p = pos as usize;
        for (i, &pay) in opt_slice(rpay, nkeys.max(0) as usize).iter().enumerate() {
            if pay < 0 {
                continue;
            }
            let v = &mut *rvec.add(i);
            if range_gather(dim, pay, row + 1, v, p) {
                *(*rvalid.add(i)).add(p >> 6) |= 1u64 << (p & 63);
            }
        }
    }
}
