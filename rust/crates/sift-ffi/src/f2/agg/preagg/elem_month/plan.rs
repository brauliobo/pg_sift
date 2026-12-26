use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg_exec_f2_ffi::{CSiftStrView, CSiftVec, SVEC_F64, SVEC_I64, SVEC_STRVIEW};
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred, SiftZone, ZoneVerdict};
use crate::f2e_f2agg_ffi::host_alloc_in;

use super::*;
use sift_abi::SiftErrBuf;

unsafe fn match_range_span_month(
    rdim: *const c_void,
    rdim_nrng: u32,
    m_lo: i64,
    m_hi: i64,
    mrows: *mut u32,
    nm: &mut u32,
) -> bool {
    let mut straddle = false;
    for r in 0..rdim_nrng {
        let (mut lo, mut hi) = (0i64, 0i64);
        // SAFETY: `r < rdim_nrng`.
        if !unsafe { sift_star_dim_range(rdim.cast(), r, &mut lo, &mut hi) }
            || m_hi < lo
            || m_lo > hi
        {
            continue;
        }
        if lo <= m_lo && m_hi <= hi {
            // SAFETY: `*nm < rdim_nrng`.
            unsafe { *mrows.add(*nm as usize) = crate::f2e_f2agg_ffi::rdim_ord(rdim, r) };
            *nm += 1;
        } else {
            straddle = true;
        }
    }
    straddle
}

/// Maps a date span `[dlo, dhi]` to the dimension key domain of `kind`
/// (`sift_agg_preagg_date_span_to_dim`).
///
/// # Safety
/// `lo_out` and `hi_out` must be valid writable pointers.
pub unsafe fn sift_agg_preagg_date_span_to_dim(
    kind: u32,
    dlo: i64,
    dhi: i64,
    lo_out: *mut i64,
    hi_out: *mut i64,
) -> bool {
    let kind = kind as u8;
    if lo_out.is_null() || hi_out.is_null() {
        return false;
    }
    if kind == SIFT_PDIM_INT64 {
        // SAFETY: output pointers are valid.
        unsafe {
            *lo_out = dlo;
            *hi_out = dhi;
        }
        return true;
    }
    if trunc_is_date(kind) {
        if kind == SIFT_PDIM_DATE_DAY {
            let (Some(tlo), Some(thi)) =
                (calendar_date_timestamp(dlo), calendar_date_timestamp(dhi))
            else {
                return false;
            };
            // SAFETY: output pointers are valid.
            unsafe {
                *lo_out = tlo;
                *hi_out = thi;
            }
            return true;
        }
        if kind == SIFT_PDIM_DATE_MONTH
            && dlo >= SIFT_PAG_MONTH_DAY_MIN
            && dhi <= SIFT_PAG_MONTH_DAY_MAX
        {
            let mut ok1 = false;
            let mut ok2 = false;
            // SAFETY: calls `sift_agg_preagg_month_start_date`.
            let mlo =
                unsafe { sift_agg_preagg_month_start_date(pag_date_month(dlo as i32), &mut ok1) };
            // SAFETY: calls `sift_agg_preagg_month_start_date`.
            let mhi =
                unsafe { sift_agg_preagg_month_start_date(pag_date_month(dhi as i32), &mut ok2) };
            if !ok1 || !ok2 {
                return false;
            }
            let (Some(tlo), Some(thi)) = (
                calendar_date_timestamp(i64::from(mlo)),
                calendar_date_timestamp(i64::from(mhi)),
            ) else {
                return false;
            };
            // SAFETY: output pointers are valid.
            unsafe {
                *lo_out = tlo;
                *hi_out = thi;
            }
            return true;
        }
        return false;
    }
    if kind == SIFT_PDIM_MONTH && dlo >= SIFT_PAG_MONTH_DAY_MIN && dhi <= SIFT_PAG_MONTH_DAY_MAX {
        // SAFETY: output pointers are valid.
        unsafe {
            *lo_out = i64::from(pag_date_month(dlo as i32));
            *hi_out = i64::from(pag_date_month(dhi as i32));
        }
        return true;
    }
    false
}

/// Plans interior full months of a granule that can be answered directly from a month-grain cube
/// (`sift_agg_preagg_partial_months`).
///
/// # Safety
/// All pointers must match the C signature of `sift_agg_preagg_partial_months`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_partial_months(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    cd: *const CSiftPreaggCubeDesc,
    preds: *const SiftColPred,
    npred: c_int,
    pred_dim: *const c_int,
    rdim: *const c_void,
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
    // SAFETY: `out` is valid.
    unsafe {
        *out = CSiftPreaggMonthPlan {
            partial: false,
            any_boundary: false,
            month_dim: -1,
            date_leaf: -1,
            nmonths: 0,
            months: ptr::null_mut(),
        };
    }
    let dleaf = if date_leaf >= 0 {
        date_leaf
    } else {
        range_leaf
    };
    if o.is_null() || cd.is_null() || dleaf < 0 || month_dim < 0 {
        return false;
    }
    // SAFETY: `o` and `cd` are non-null.
    let or = unsafe { &*o };
    // SAFETY: `cd` is non-null.
    let cdr = unsafe { &*cd };
    // SAFETY: `dleaf >= 0` within `or.phys`.
    let phys = unsafe { or.offer_leaf(dleaf) };
    if phys < 0
        || !is_month_dim(cdr.dim_kind[month_dim as usize])
        || c_int::from(cdr.dim_leaf[month_dim as usize]) != phys
    {
        return false;
    }
    if !rdim.is_null() && range_leaf >= 0 && range_leaf != dleaf {
        return false;
    }
    // SAFETY: `or.schema` is valid and `dleaf` is in bounds.
    let def = unsafe { &*(*or.schema).cols.cast::<SiftColDef>().add(dleaf as usize) };
    if def.lanes > 1
        || def.parent >= 0
        || def.lane != 0
        || def.store != SIFT_COLS_INT
        || def.col_type != SIFT_COLT_DATE
    {
        return false;
    }
    // SAFETY: `def` is valid.
    if unsafe { def_has_kinds(def) } {
        return false;
    }
    let mut part_z = SiftZone::default();
    let mut z: *const SiftZone = ptr::null();
    let mut empty = false;
    // SAFETY: calls `sift_agg_preagg_load_range_zone`.
    if !unsafe {
        sift_agg_preagg_load_range_zone(o, pcx, phys, pb.cast(), &mut part_z, &mut z, &mut empty)
    } || empty
        || z.is_null()
    {
        return false;
    }
    // SAFETY: `z` is non-null.
    let zr = unsafe { &*z };
    if !zone_has_int_range(zr) {
        return false;
    }
    let zmin = zr.min_bits as i64;
    let zmax = zr.max_bits as i64;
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
        // SAFETY: non-throwing C accessor.
        unsafe { crate::f2e_f2agg_ffi::rdim_nrng(rdim) }
    };
    if !rdim.is_null()
        && !match_rows.is_null()
        && !match_cap.is_null()
        // SAFETY: ensures `match_rows` holds at least `rdim_nrng` entries in `pcx`.
        && !unsafe { crate::f2e_f2agg_ffi::ensure_u32_buf(pcx, match_rows, match_cap, rdim_nrng) }
    {
        return false;
    }

    // SAFETY: non-throwing C accessors.
    let pred_class = unsafe { sift_f2e_pg_pbind_pred_class(pb) };
    // SAFETY: non-throwing C accessor.
    let active_vq = unsafe { sift_f2e_pg_eb_vqual_active(eb) };

    let mut months: *mut i32 = ptr::null_mut();
    let mut nmonths = 0i32;

    for m in z_mlo..=z_mhi {
        let m_lo = i64::from(pag_month_first_day(m));
        let m_hi = i64::from(pag_month_first_day(m + 1)) - 1;
        let mut m_empty = false;
        let mut boundary = false;

        for k in 0..npred.max(0) as usize {
            let cls = if pred_class.is_null() {
                SIFT_PPRED_UNRESOLVED
            } else {
                // SAFETY: `k < npred`.
                unsafe { *pred_class.add(k) }
            };
            let has_pdim = if pred_dim.is_null() {
                false
            } else {
                // SAFETY: `k < npred` within `pred_dim`.
                unsafe { *pred_dim.add(k) >= 0 }
            };
            if cls != SIFT_PPRED_UNRESOLVED || has_pdim {
                continue;
            }
            // SAFETY: `k < npred` within `preds`.
            let v = unsafe { sift_agg_preagg_month_pred_verdict(preds.add(k), m) };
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
            let mut nm = 0u32;
            // SAFETY: `match_rows` was grown to hold at least `rdim_nrng` entries.
            let mrows = unsafe { *match_rows };
            // SAFETY: matches month `[m_lo, m_hi]` against `rdim`.
            let straddle =
                unsafe { match_range_span_month(rdim, rdim_nrng, m_lo, m_hi, mrows, &mut nm) };
            if straddle {
                boundary = true;
            } else if nm == 0 {
                continue;
            } else if nm > 1 && distinct_pay {
                // SAFETY: `mrows` holds `nm` entries.
                if !unsafe { sift_agg_preagg_range_rows_distinct_ok(rdim, rpay, nkeys, mrows, nm) }
                {
                    boundary = true;
                }
            }
        }
        if !boundary && !active_vq.is_null() {
            // SAFETY: `active_vq` is a non-null `SiftPreaggVqual`.
            let vv = unsafe { sift_agg_preagg_vqual_month(active_vq, m) };
            if vv == ZoneVerdict::ZNone {
                continue;
            }
            if vv != ZoneVerdict::ZAll {
                boundary = true;
            }
        }
        if boundary {
            // SAFETY: `out` is valid.
            unsafe { (*out).any_boundary = true };
            continue;
        }
        if months.is_null() {
            let cap = ((z_mhi - z_mlo + 1) as usize) * size_of::<i32>();
            // SAFETY: allocates month array in `pcx`.
            months = unsafe { host_alloc_in(pcx, cap, 4, false) }.cast::<i32>();
            if months.is_null() {
                return false;
            }
        }
        // SAFETY: `nmonths <= z_mhi - z_mlo`.
        unsafe { *months.add(nmonths as usize) = m };
        nmonths += 1;
    }

    if nmonths == 0 {
        return false;
    }
    // SAFETY: `out` is valid.
    unsafe {
        (*out).partial = true;
        (*out).month_dim = month_dim;
        (*out).date_leaf = dleaf;
        (*out).nmonths = nmonths;
        (*out).months = months;
    }
    true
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
    const EMPTY: Self = Self {
        tz: 0,
        d0: 0,
        stride: 0,
        ok: false,
    };
}

thread_local! {
    /// Direct-mapped cache of `(session_timezone, d0, stride) -> ok` avoiding repeated
    /// `PG_TRY` + `date_timestamptz`/`timestamptz_trunc` round-trips across cells.
    /// Keying by `session_timezone` pointer invalidates automatically on `SET TIME ZONE`.
    static TZ_TRUNC_CACHE: RefCell<[TzTruncCacheEntry; TZ_TRUNC_CACHE_LEN]> =
        const { RefCell::new([TzTruncCacheEntry::EMPTY; TZ_TRUNC_CACHE_LEN]) };
}

#[inline(never)]
unsafe fn cal_start_date_slow(tz: usize, slot: usize, d0: i32, stride: i64) -> bool {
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
        // SAFETY: PG_TRY-guarded timezone check in C (returns `true` immediately when UTC).
        && unsafe { sift_f2e_pg_tz_date_trunc_eq(d0, d1, stride, SiftErrBuf::uninit_header().as_mut_ptr()) };
    if tz != 0 {
        TZ_TRUNC_CACHE.with(|c| {
            c.borrow_mut()[slot] = TzTruncCacheEntry { tz, d0, stride, ok };
        });
    }
    ok
}

/// Fast inline helper for `sift_agg_preagg_cal_start_date`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread where `session_timezone` is readable.
#[inline(always)]
pub(crate) unsafe fn cal_start_date_inner(d0: i32, stride: i64) -> Option<i32> {
    // SAFETY: `session_timezone` is a PostgreSQL global pointer readable on the backend thread.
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
    // SAFETY: caller upholds backend thread contract.
    unsafe { cal_start_date_slow(tz, slot, d0, stride) }.then_some(d0)
}

/// Validates calendar start date `d0` under `stride` and session timezone
/// (`sift_agg_preagg_cal_start_date`).
///
/// # Safety
/// `ok` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_cal_start_date(
    d0: i32,
    stride: i64,
    ok: *mut bool,
) -> i32 {
    // SAFETY: calls `cal_start_date_inner` and writes caller-owned `ok`.
    match unsafe { cal_start_date_inner(d0, stride) } {
        Some(v) => {
            // SAFETY: `ok` is valid.
            unsafe { *ok = true };
            v
        }
        None => {
            // SAFETY: `ok` is valid.
            unsafe { *ok = false };
            0
        }
    }
}

/// Converts `month_id` to its first day and verifies timezone alignment
/// (`sift_agg_preagg_month_start_date`).
///
/// # Safety
/// `ok` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_month_start_date(month_id: i32, ok: *mut bool) -> i32 {
    let d0 = pag_month_first_day(month_id);
    // SAFETY: forwards to `cal_start_date_inner` and writes caller-owned `ok`.
    match unsafe { cal_start_date_inner(d0, SIFT_DATEBIN_MONTH) } {
        Some(v) => {
            // SAFETY: `ok` is valid.
            unsafe { *ok = true };
            v
        }
        None => {
            // SAFETY: `ok` is valid.
            unsafe { *ok = false };
            0
        }
    }
}

/// Returns the `SiftVecType` corresponding to star dimension payload column `pay`
/// (`sift_agg_preagg_star_vec_type`).
///
/// # Safety
/// `dim` must be a valid `SiftStarDim` pointer and `pay` a valid payload index.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_star_vec_type(dim: *const c_void, pay: c_int) -> u32 {
    // SAFETY: non-throwing C accessor for `dim->shape.pcls[pay]`.
    match unsafe { crate::f2e_f2agg_ffi::rdim_pcls(dim, pay) } {
        SSC_STR => SVEC_STRVIEW,
        SSC_F64 => SVEC_F64,
        _ => SVEC_I64,
    }
}

unsafe fn range_gather(
    dim: *const c_void,
    pay: c_int,
    dr: u32,
    v: &mut CSiftVec,
    pos: usize,
) -> bool {
    let mut nn = [0u64; VEC_WORDS];
    if v.r#type == SVEC_STRVIEW {
        let mut sv = CSiftStrView::empty();
        // SAFETY: gathers 1 string payload value into `sv`.
        unsafe { sift_star_gather_str(dim.cast(), pay, &dr, 1, &mut sv, nn.as_mut_ptr()) };
        // SAFETY: `pos < VEC_LEN` within `v.data`.
        unsafe { *v.data.cast::<CSiftStrView>().add(pos) = sv };
    } else {
        let mut val = 0u64;
        // SAFETY: gathers 1 scalar payload value into `val`.
        unsafe { sift_star_gather_bits(dim.cast(), pay, &dr, 1, &mut val, nn.as_mut_ptr()) };
        // SAFETY: `pos < VEC_LEN` within `v.data`.
        unsafe { *v.data.cast::<u64>().add(pos) = val };
    }
    (nn[0] & 1) != 0
}

/// Broadcasts period `row`'s payload columns across all `VEC_LEN` lanes of `rvec`
/// (`sift_agg_preagg_range_set_period`).
///
/// # Safety
/// `dim`, `rpay`, `rvec`, and `rvalid` must be valid for `nkeys` entries.
pub(crate) unsafe fn sift_agg_preagg_range_set_period(
    dim: *const c_void,
    row: u32,
    rpay: *const c_int,
    nkeys: c_int,
    rvec: *mut CSiftVec,
    rvalid: *mut *mut u64,
) {
    for i in 0..nkeys.max(0) as usize {
        // SAFETY: `i < nkeys` within `rpay`.
        let pay = unsafe { *rpay.add(i) };
        if pay < 0 {
            continue;
        }
        // SAFETY: `i < nkeys` within `rvec`.
        let v = unsafe { &mut *rvec.add(i) };
        // SAFETY: gathers period `row + 1` into lane 0.
        let valid = unsafe { range_gather(dim, pay, row + 1, v, 0) };
        if v.r#type == SVEC_STRVIEW {
            // SAFETY: `v.data` holds `VEC_LEN` `CSiftStrView` lanes.
            let dst = unsafe { slice::from_raw_parts_mut(v.data.cast::<CSiftStrView>(), VEC_LEN) };
            let v0 = dst[0];
            dst[1..].fill(v0);
        } else {
            // SAFETY: `v.data` holds `VEC_LEN` `u64` lanes.
            let dst = unsafe { slice::from_raw_parts_mut(v.data.cast::<u64>(), VEC_LEN) };
            let v0 = dst[0];
            dst[1..].fill(v0);
        }
        v.all_valid = valid;
        // SAFETY: `rvalid[i]` holds `VEC_WORDS` writable `u64` words.
        let rv = unsafe { *rvalid.add(i) };
        // SAFETY: fills `VEC_WORDS` words with all-ones or all-zeros.
        unsafe {
            ptr::write_bytes(rv, if valid { 0xff } else { 0x00 }, VEC_WORDS);
        }
    }
}

/// Writes period `row`'s payload columns into lane `pos` of `rvec`
/// (`sift_agg_preagg_range_set_period_row`).
///
/// # Safety
/// `dim`, `rpay`, `rvec`, and `rvalid` must be valid for `nkeys` entries and lane `pos < VEC_LEN`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_range_set_period_row(
    dim: *const c_void,
    row: u32,
    rpay: *const c_int,
    nkeys: c_int,
    rvec: *mut CSiftVec,
    rvalid: *mut *mut u64,
    pos: u32,
) {
    let p = pos as usize;
    for i in 0..nkeys.max(0) as usize {
        // SAFETY: `i < nkeys` within `rpay`.
        let pay = unsafe { *rpay.add(i) };
        if pay < 0 {
            continue;
        }
        // SAFETY: `i < nkeys` within `rvec`.
        let v = unsafe { &mut *rvec.add(i) };
        // SAFETY: gathers period `row + 1` into lane `p`.
        if unsafe { range_gather(dim, pay, row + 1, v, p) } {
            // SAFETY: `rvalid[i]` covers bit `p`.
            unsafe {
                *(*rvalid.add(i)).add(p >> 6) |= 1u64 << (p & 63);
            }
        }
    }
}
