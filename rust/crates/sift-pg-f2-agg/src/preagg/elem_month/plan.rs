use super::*;
use crate::preagg::dist::CSiftPreaggElemBind;
use crate::preagg::elem::CSiftPreaggPredBind;
use crate::preagg::elem::range::{MatchRows, month_days, span_rows};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ops::Range;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_agg_abi::svec_typed::SvecMut;
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::mem::palloc_aligned_in_checked;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone, ZoneVerdict};
use sift_vec::VEC_LEN;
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
                let (Some(tlo), Some(thi)) = (calendar_date_timestamp(dlo), calendar_date_timestamp(dhi)) else {
                    return false;
                };
                *lo_out = tlo;
                *hi_out = thi;
                return true;
            }
            if kind == SIFT_PDIM_DATE_MONTH && dlo >= SIFT_PAG_MONTH_DAY_MIN && dhi <= SIFT_PAG_MONTH_DAY_MAX {
                let (mut ok1, mut ok2) = (false, false);
                let mlo = sift_agg_preagg_month_start_date(pag_date_month(dlo as i32), &mut ok1);
                let mhi = sift_agg_preagg_month_start_date(pag_date_month(dhi as i32), &mut ok2);
                if !ok1 || !ok2 {
                    return false;
                }
                let (Some(tlo), Some(thi)) =
                    (calendar_date_timestamp(i64::from(mlo)), calendar_date_timestamp(i64::from(mhi)))
                else {
                    return false;
                };
                *lo_out = tlo;
                *hi_out = thi;
                return true;
            }
            return false;
        }
        if kind == SIFT_PDIM_MONTH && dlo >= SIFT_PAG_MONTH_DAY_MIN && dhi <= SIFT_PAG_MONTH_DAY_MAX {
            *lo_out = i64::from(pag_date_month(dlo as i32));
            *hi_out = i64::from(pag_date_month(dhi as i32));
            return true;
        }
        false
    }
}
pub unsafe fn sift_agg_preagg_partial_months(
    o: &GranuleOffer<'_>,
    pcx: *mut HostMemCtx,
    cd: *const CSiftPreaggCubeDesc,
    preds: *const SiftColPred,
    npred: c_int,
    pred_dim: *const c_int,
    rdim: Option<StarDimView<'_>>,
    range_leaf: c_int,
    pays: &[c_int],
    pb: *mut c_void,
    eb: *const c_void,
    month_dim: c_int,
    date_leaf: c_int,
    rows: &mut MatchRows,
    out: *mut CSiftPreaggMonthPlan,
) -> Result<bool, SiftError> {
    unsafe {
        *out = CSiftPreaggMonthPlan {
            partial: false,
            any_boundary: false,
            month_dim: -1,
            date_leaf: -1,
            nmonths: 0,
            months: ptr::null_mut(),
        };
        let dleaf = if date_leaf >= 0 { date_leaf } else { range_leaf };
        if cd.is_null() || dleaf < 0 || month_dim < 0 {
            return Ok(false);
        }
        let (or, cdr) = (o, &*cd);
        let phys = or.leaf(dleaf);
        if phys < 0
            || !is_month_dim(cdr.dim_kind[month_dim as usize])
            || c_int::from(cdr.dim_leaf[month_dim as usize]) != phys
        {
            return Ok(false);
        }
        if rdim.is_some() && range_leaf >= 0 && range_leaf != dleaf {
            return Ok(false);
        }
        let def = &or.columns()[dleaf as usize];
        if def.lanes > 1
            || def.parent >= 0
            || def.lane != 0
            || def.store != SIFT_COLS_INT
            || def.col_type != SIFT_COLT_DATE
        {
            return Ok(false);
        }
        if def_has_kinds(def) {
            return Ok(false);
        }
        let mut part_z = SiftZone::default();
        let (mut z, mut empty) = (ptr::null(), false);
        if !sift_agg_preagg_load_range_zone(o, pcx, phys, pb.cast(), &mut part_z, &mut z, &mut empty)
            || empty
            || z.is_null()
        {
            return Ok(false);
        }
        let zr = &*z;
        if !zone_has_int_range(zr) {
            return Ok(false);
        }
        let (zmin, zmax) = (zr.min_bits as i64, zr.max_bits as i64);
        if zmin < SIFT_PAG_MONTH_DAY_MIN || zmax > SIFT_PAG_MONTH_DAY_MAX {
            return Ok(false);
        }
        let z_mlo = pag_date_month(zmin as i32);
        let z_mhi = pag_date_month(zmax as i32);
        if i64::from(z_mhi) - i64::from(z_mlo) > 4096 {
            return Ok(false);
        }
        if let Some(rdim) = rdim {
            rows.reserve(pcx, rdim.nperiods())?;
        }
        let pred_class = pb.cast::<CSiftPreaggPredBind>().as_ref().map_or(ptr::null_mut(), |bind| bind.pred_class);
        let active_vq: *const c_void = eb
            .cast::<CSiftPreaggElemBind>()
            .as_ref()
            .filter(|bind| !bind.vq_implied && bind.vq.as_ref().is_some_and(|vq| !vq.always_true))
            .map_or(ptr::null(), |bind| bind.vq.cast_const().cast());
        let mut months: *mut i32 = ptr::null_mut();
        let mut nmonths = 0i32;
        for m in z_mlo..=z_mhi {
            let (mut m_empty, mut boundary) = (false, false);
            for k in 0..npred.max(0) as usize {
                let cls = if pred_class.is_null() { SIFT_PPRED_UNRESOLVED } else { *pred_class.add(k) };
                let has_pdim = if pred_dim.is_null() { false } else { *pred_dim.add(k) >= 0 };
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
            if let Some(rdim) = rdim {
                match span_rows(rdim, month_days(m), Some(pays), rows.slots()) {
                    Some(0) => continue,
                    Some(_) => {}
                    None => boundary = true,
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
                months = palloc_aligned_in_checked(pcx, cap, 4, false)?.cast::<i32>();
            }
            *months.add(nmonths as usize) = m;
            nmonths += 1;
        }
        if nmonths == 0 {
            return Ok(false);
        }
        (*out).partial = true;
        (*out).month_dim = month_dim;
        (*out).date_leaf = dleaf;
        (*out).nmonths = nmonths;
        (*out).months = months;
        Ok(true)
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
        Self { tz: 0, d0: 0, stride: 0, ok: false }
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
        && unsafe { sift_f2e_pg_tz_date_trunc_eq(d0, d1, stride) };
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
    let slot = (((d0 as u32).wrapping_mul(0x9E37_79B1)) ^ (stride as u32)) as usize & (TZ_TRUNC_CACHE_LEN - 1);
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
pub(crate) fn pay_str(dim: StarDimView<'_>, pay: usize, row: u32) -> Option<CSiftStrView> {
    dim.text(pay, row).map(|text| crate::map::abi::make_str_view(text.as_ptr(), text.len() as u32))
}
/// Puts the payloads of the period `row` into `lanes` of the vectors of the keys that read them.
///
/// # Safety
/// A vector whose key reads a payload has room for `lanes`, and so has its validity in `valid`.
pub(crate) unsafe fn set_period(
    dim: StarDimView<'_>,
    row: u32,
    pays: &[c_int],
    vecs: &mut [CSiftVec],
    valid: &[*mut u64],
    lanes: Range<usize>,
) -> Result<(), SiftError> {
    for (i, &pay) in pays.iter().enumerate() {
        let Ok(pay) = usize::try_from(pay) else {
            continue;
        };
        let v = &mut vecs[i];
        // SAFETY: the caller promises the room.
        let set = match unsafe { SvecMut::from_raw(v.ty(), v.data_mut_ptr(), lanes.end)? } {
            SvecMut::StrView(xs) => {
                let value = pay_str(dim, pay, row);
                xs[lanes.clone()].fill(MaybeUninit::new(value.unwrap_or_else(CSiftStrView::empty)));
                value.is_some()
            }
            SvecMut::I64(xs) => {
                let value = dim.value(pay, row);
                xs[lanes.clone()].fill(MaybeUninit::new(value.unwrap_or_default() as i64));
                value.is_some()
            }
            SvecMut::F64(xs) => {
                let value = dim.value(pay, row);
                xs[lanes.clone()].fill(MaybeUninit::new(value.unwrap_or_default()));
                value.is_some()
            }
            _ => return Err(SiftError::invariant("invalid period vector")),
        };
        // SAFETY: as above.
        let words = unsafe { opt_slice_mut(valid[i], lanes.end.div_ceil(64)) };
        if lanes.len() == VEC_LEN {
            v.all_valid = set;
            words.fill(if set { u64::MAX } else { 0 });
        } else if set {
            lanes.clone().for_each(|lane| words[lane >> 6] |= 1u64 << (lane & 63));
        }
    }
    Ok(())
}
