use crate::abi::core_args::SiftCoreBArgs;
use crate::common::{
    CSiftOwnedHandle, alloc_owned_wrapper, du_stats_ptr, free_owned_handle, host_limit, pg_run_void,
};
use crate::guard::opt_slice;
use crate::host::{
    sift_rs_acc_wide_overflow_err, sift_rs_du64_add, sift_rs_du64_bytes, sift_rs_du64_bytes_after,
    sift_rs_du64_count, sift_rs_du64_create, sift_rs_du64_drop, sift_rs_du64_iter_next,
    sift_rs_du64g_add_batch, sift_rs_du64g_bytes, sift_rs_du64g_create, sift_rs_du64g_drop,
    sift_rs_du64g_groups_next, sift_rs_du64g_groups_prepare, sift_rs_du64g_pairs_next,
    sift_rs_du64g_pairs_prepare, sift_rs_du64g_set_budget, sift_rs_tiered_add_slow,
    sift_rs_tiered_bytes, sift_rs_tiered_create, sift_rs_tiered_drain_collect, sift_rs_tiered_drop,
    sift_rs_vcal_date_to_ts, sift_rs_vcal_date_trunc, sift_rs_vcal_extract, zone_cover,
    zone_local_offset, zone_offset_at,
};
use crate::shared::plan::dist_tiered::SiftRsTieredSet;
use crate::shared::plan::group_distinct_u64::SiftRsDistinctU64;
use crate::shared::plan::group_du64_grouped::SiftRsDu64G;
use crate::shared::sys::root_zoneoff::ZoneOff;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_agg_vexpr::cal::USECS_PER_DAY;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_vec::VEC_LEN;
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_wide_overflow() -> ! {
    let mut eb = sift_abi::SiftErrBuf::default();
    let st = unsafe { sift_rs_acc_wide_overflow_err(&mut eb) };
    unsafe { sift_pg_base::pg::externs::sift_pg_raise_status(ptr::null_mut(), st, &eb) }
}
const CAL_MIN_TS_US: i64 = -211_813_488_000_000_000;
const CAL_MAX_TS_US: i64 = 9_223_371_331_200_000_000;
const CAL_DATE_TS_FIRST: i32 = -2_451_545;
const CAL_DATE_TS_END: i32 = 106_751_983;
const SVU_DAY: c_int = 3;
const SVU_WEEK: c_int = 4;
const SVU_MONTH: c_int = 5;
const SVU_QUARTER: c_int = 6;
use crate::consts::{SVF_EPOCH, SVU_YEAR};
#[inline]
unsafe fn cal_bit(m: *const u64, i: usize) -> bool {
    unsafe { ((*m.add(i >> 6) >> (i & 63)) & 1) != 0 }
}
#[inline]
const fn cal_is_special_ts(v: i64) -> bool {
    v == i64::MIN || v == i64::MAX
}
#[inline]
const fn is_valid_timestamp(v: i64) -> bool {
    v >= CAL_MIN_TS_US && v < CAL_MAX_TS_US
}
unsafe fn cal_cover_ts(
    zone: *mut ZoneOff,
    a: *const i64,
    n: u16,
    chk: *const u64,
    pad_back: i64,
    pad_fwd: i64,
) -> bool {
    if zone.is_null() {
        return false;
    }
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    let count = usize::from(n);
    let vals = unsafe { opt_slice(a, count) };
    for (i, &v) in vals.iter().enumerate() {
        if unsafe { cal_bit(chk, i) } && !cal_is_special_ts(v) {
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    if lo > hi {
        return false;
    }
    let qlo = if lo > i64::MIN + pad_back {
        lo - pad_back
    } else {
        i64::MIN + 1
    };
    let qhi = if hi < i64::MAX - pad_fwd {
        hi + pad_fwd
    } else {
        i64::MAX - 1
    };
    unsafe {
        zone_cover(zone, qlo, qhi);
        hi >= (*zone).reach - 2 * USECS_PER_DAY
    }
}
unsafe fn cal_cover_dates(zone: *mut ZoneOff, a: *const i32, n: u16, chk: *const u64) -> bool {
    if zone.is_null() {
        return false;
    }
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    let count = usize::from(n);
    let vals = unsafe { opt_slice(a, count) };
    for (i, &v) in vals.iter().enumerate() {
        if unsafe { cal_bit(chk, i) }
            && v != i32::MIN
            && v != i32::MAX
            && (CAL_DATE_TS_FIRST..CAL_DATE_TS_END).contains(&v)
        {
            let local = i64::from(v) * USECS_PER_DAY;
            lo = lo.min(local);
            hi = hi.max(local);
        }
    }
    if lo > hi {
        return false;
    }
    unsafe {
        zone_cover(zone, lo, hi);
        hi >= (*zone).reach - 2 * USECS_PER_DAY
    }
}
#[inline]
unsafe fn zone_pieces(zone: *mut ZoneOff) -> (*const i64, *const i64, c_int) {
    if zone.is_null() {
        (ptr::null(), ptr::null(), 0)
    } else {
        unsafe {
            (
                (*zone).from.cast_const(),
                (*zone).off.cast_const(),
                (*zone).n,
            )
        }
    }
}
pub unsafe fn vcal_date_to_ts_impl(
    d: *mut i64,
    a: *const i32,
    n: u16,
    zone: *mut ZoneOff,
    chk: *const u64,
) -> c_int {
    unsafe {
        if !cal_cover_dates(zone, a, n, chk) {
            let (zf, zo, zn) = zone_pieces(zone);
            return sift_rs_vcal_date_to_ts(d, a, n, zf, zo, zn, chk);
        }
        let mut first = sift_rs_vcal_date_to_ts(d, a, n, ptr::null(), ptr::null(), 0, chk);
        for i in 0..usize::from(n) {
            if !cal_bit(chk, i) || cal_is_special_ts(*d.add(i)) {
                continue;
            }
            let av = *a.add(i);
            if !(CAL_DATE_TS_FIRST..CAL_DATE_TS_END).contains(&av) {
                continue;
            }
            let cur = *d.add(i) - zone_local_offset(zone, *d.add(i));
            *d.add(i) = cur;
            if !cal_is_special_ts(cur)
                && !is_valid_timestamp(cur)
                && (first < 0 || (i as i32) < first)
            {
                first = i as i32;
            }
        }
        first
    }
}
pub unsafe fn vcal_date_trunc_impl(
    d: *mut i64,
    a: *const i64,
    n: u16,
    unit: c_int,
    zone: *mut ZoneOff,
    chk: *const u64,
) -> c_int {
    let pad_back = if unit >= SVU_YEAR {
        367 * USECS_PER_DAY
    } else if unit >= SVU_QUARTER {
        95 * USECS_PER_DAY
    } else if unit >= SVU_MONTH {
        33 * USECS_PER_DAY
    } else if unit >= SVU_WEEK {
        9 * USECS_PER_DAY
    } else {
        2 * USECS_PER_DAY
    };
    unsafe {
        if !cal_cover_ts(zone, a, n, chk, pad_back, 2 * USECS_PER_DAY) {
            let (zf, zo, zn) = zone_pieces(zone);
            return sift_rs_vcal_date_trunc(d, a, n, unit, zf, zo, zn, chk);
        }
        let count = usize::from(n).min(VEC_LEN);
        let mut offs = [0i64; VEC_LEN];
        let mut local_in = [0i64; VEC_LEN];
        for (i, &av) in sift_pg_base::guard::opt_slice(a, count).iter().enumerate() {
            if cal_bit(chk, i) && !cal_is_special_ts(av) {
                offs[i] = zone_offset_at(zone, av);
                local_in[i] = av + offs[i];
            } else {
                local_in[i] = av;
            }
        }
        let _ = sift_rs_vcal_date_trunc(
            d,
            local_in.as_ptr(),
            n,
            unit,
            ptr::null(),
            ptr::null(),
            0,
            chk,
        );
        let mut first = -1;
        for (i, &off_i) in offs.iter().enumerate().take(count) {
            let dv = *d.add(i);
            if cal_is_special_ts(dv) {
                continue;
            }
            if cal_bit(chk, i) {
                let back = if unit >= SVU_DAY {
                    zone_local_offset(zone, dv)
                } else {
                    off_i
                };
                let res = dv - back;
                *d.add(i) = res;
                if res < CAL_MIN_TS_US && first < 0 {
                    first = i as i32;
                }
            }
        }
        first
    }
}
#[derive(Debug)]
pub struct VcalExtractImplArgs {
    pub out: *mut c_void,
    pub a: *const c_void,
    pub is_date: bool,
    pub n: u16,
    pub field: c_int,
    pub zone: *mut ZoneOff,
    pub chk: *const u64,
    pub special: *mut u64,
}
pub unsafe fn vcal_extract_impl(
    VcalExtractImplArgs {
        out,
        a,
        is_date,
        n,
        field,
        zone,
        chk,
        special,
    }: VcalExtractImplArgs,
) {
    unsafe {
        if !is_date && !zone.is_null() {
            let ts = a.cast::<i64>();
            let past_reach = cal_cover_ts(zone, ts, n, chk, 0, 0);
            if past_reach && field != SVF_EPOCH {
                let count = usize::from(n).min(VEC_LEN);
                let mut local_in = [0i64; VEC_LEN];
                for (i, slot) in local_in.iter_mut().enumerate().take(count) {
                    let v = *ts.add(i);
                    *slot = if cal_bit(chk, i) && !cal_is_special_ts(v) {
                        v + zone_offset_at(zone, v)
                    } else {
                        v
                    };
                }
                sift_rs_vcal_extract(
                    out,
                    local_in.as_ptr().cast(),
                    false,
                    n,
                    field,
                    ptr::null(),
                    ptr::null(),
                    0,
                    chk,
                    special,
                );
                return;
            }
        }
        let (zf, zo, zn) = if !is_date && !zone.is_null() {
            (
                (*zone).from.cast_const(),
                (*zone).off.cast_const(),
                (*zone).n,
            )
        } else {
            (ptr::null(), ptr::null(), 0)
        };
        sift_rs_vcal_extract(out, a, is_date, n, field, zf, zo, zn, chk, special);
    }
}
const DU64G_RADIX_CAP: i64 = 1 << 17;
pub(crate) fn dist_pair_radix() -> u64 {
    host_limit(c"dist_pair_radix", DU64G_RADIX_CAP).max(0) as u64
}
const SIFT_TIER_SPILLABLE: u32 = 4;
use crate::consts::SIFT_TIER_TAG_MASK;
const SIFT_TIER2_MAX_BITS: usize = 8192;
pub type CSiftDistinctU64 = CSiftOwnedHandle<SiftRsDistinctU64>;
pub type CSiftDu64G = CSiftOwnedHandle<SiftRsDu64G>;
pub type CSiftTieredSet = CSiftOwnedHandle<SiftRsTieredSet>;
pub unsafe fn sift_du64_create(
    cx: *mut sift_abi::HostMemCtx,
    budget_bytes: u64,
) -> *mut CSiftDistinctU64 {
    let mut out = ptr::null_mut();
    pg_run_void(|| {
        out = unsafe {
            alloc_owned_wrapper::<CSiftDistinctU64, SiftRsDistinctU64>(
                cx.cast(),
                sift_rs_du64_create(budget_bytes),
                sift_rs_du64_drop,
            )
        }?;
        Ok(())
    });
    out
}
pub unsafe fn sift_du64_add(d: *mut CSiftDistinctU64, vals: *const u64, n: u32) -> u32 {
    unsafe { sift_rs_du64_add((*d).rs, vals, n) }
}
pub unsafe fn sift_du64_count(d: *const CSiftDistinctU64) -> u64 {
    unsafe { sift_rs_du64_count((*d).rs) }
}
pub unsafe fn sift_du64_bytes(d: *const CSiftDistinctU64) -> u64 {
    unsafe { sift_rs_du64_bytes((*d).rs) }
}
pub unsafe fn sift_du64_bytes_after(d: *const CSiftDistinctU64, more: u32) -> u64 {
    unsafe { sift_rs_du64_bytes_after((*d).rs, more) }
}
pub unsafe fn sift_du64_each(d: *const CSiftDistinctU64, func: *const c_void, arg: *mut c_void) {
    pg_run_void(|| unsafe {
        let mut cursor = 0u64;
        let mut val = 0u64;
        while sift_rs_du64_iter_next((*d).rs, &mut cursor, &mut val) {
            let mut a = SiftCoreBArgs {
                p0: func.cast_mut(),
                p1: arg,
                u0: val,
                ..SiftCoreBArgs::default()
            };
            crate::pipe::callbacks::invoke_u64(&mut a)?;
        }
        Ok(())
    });
}
pub unsafe fn sift_du64_free(d: *mut CSiftDistinctU64) {
    unsafe { free_owned_handle(d) };
}
unsafe fn du64g_create_inner(
    cx: *mut sift_abi::HostMemCtx,
    budget_bytes: u64,
    radix_cap: u64,
) -> Result<*mut CSiftDu64G, SiftError> {
    let rs = sift_rs_du64g_create(budget_bytes, radix_cap);
    unsafe { alloc_owned_wrapper::<CSiftDu64G, SiftRsDu64G>(cx.cast(), rs, sift_rs_du64g_drop) }
}
pub unsafe fn sift_du64g_create_ex(
    cx: *mut sift_abi::HostMemCtx,
    budget_bytes: u64,
    radix_cap: u64,
) -> *mut CSiftDu64G {
    let mut out = ptr::null_mut();
    pg_run_void(|| unsafe {
        out = du64g_create_inner(cx, budget_bytes, radix_cap)?;
        Ok(())
    });
    out
}
pub unsafe fn sift_du64g_create(
    cx: *mut sift_abi::HostMemCtx,
    budget_bytes: u64,
) -> *mut CSiftDu64G {
    let cap = dist_pair_radix();
    unsafe { sift_du64g_create_ex(cx, budget_bytes, cap) }
}
pub unsafe fn sift_du64g_set_budget(d: *mut CSiftDu64G, budget_bytes: u64) {
    unsafe { sift_rs_du64g_set_budget((*d).rs, budget_bytes) };
}
pub unsafe fn sift_du64g_bytes(d: *const CSiftDu64G) -> u64 {
    unsafe { sift_rs_du64g_bytes((*d).rs) }
}
pub unsafe fn sift_du64g_add_batch(
    d: *mut CSiftDu64G,
    gids: *const u32,
    vals: *const u64,
    n: u32,
) -> u32 {
    let mut done = 0u32;
    let stats = du_stats_ptr();
    unsafe {
        pg_global::result(|| {
            sift_rs_du64g_add_batch((*d).rs, gids, vals, n, stats.cast(), &mut done)
        });
    }
    done
}
unsafe fn du64g_emit_u32_u64(
    d: &mut CSiftDu64G,
    func: *const c_void,
    arg: *mut c_void,
    pairs: bool,
) {
    let lim = host_limit(c"dist_final_scratch", i64::from(u32::MAX)) as u64;
    let stats = du_stats_ptr();
    pg_run_void(|| unsafe {
        let mut inner_eb = sift_abi::SiftErrBuf::default();
        let st = if pairs {
            sift_rs_du64g_pairs_prepare(d.rs, lim, stats.cast(), &mut inner_eb)
        } else {
            sift_rs_du64g_groups_prepare(d.rs, lim, stats.cast(), &mut inner_eb)
        };
        if !st.is_ok() {
            return Err(SiftError::from_err_buf(st, &inner_eb));
        }
        let mut cursor = 0u64;
        let mut gid = 0u32;
        let mut val = 0u64;
        while if pairs {
            sift_rs_du64g_pairs_next(d.rs, &mut cursor, &mut gid, &mut val)
        } else {
            sift_rs_du64g_groups_next(d.rs, &mut cursor, &mut gid, &mut val)
        } {
            let mut a = SiftCoreBArgs {
                p0: func.cast_mut(),
                p1: arg,
                u0: u64::from(gid),
                u1: val,
                ..SiftCoreBArgs::default()
            };
            crate::pipe::callbacks::invoke_u32_u64(&mut a)?;
        }
        Ok(())
    });
}
pub unsafe fn sift_du64g_groups(d: *mut CSiftDu64G, func: *const c_void, arg: *mut c_void) {
    unsafe { du64g_emit_u32_u64(&mut *(d), func, arg, false) };
}
pub unsafe fn sift_du64g_pairs(d: &mut CSiftDu64G, func: *const c_void, arg: *mut c_void) {
    unsafe { du64g_emit_u32_u64(&mut *(d), func, arg, true) };
}
pub unsafe fn sift_du64g_free(d: *mut CSiftDu64G) {
    unsafe { free_owned_handle(d) };
}
pub unsafe fn sift_tiered_bytes(ts: *const CSiftTieredSet) -> u64 {
    if ts.is_null() {
        0
    } else {
        unsafe { sift_rs_tiered_bytes((*ts).rs) }
    }
}
pub unsafe fn sift_tiered_free(ts: *mut CSiftTieredSet) {
    unsafe { free_owned_handle(ts) };
}
pub unsafe fn sift_tiered_add_slow(
    cx: *mut sift_abi::HostMemCtx,
    budget: u64,
    ts_ptr: *mut *mut CSiftTieredSet,
    gflat_ptr: *mut *mut CSiftDu64G,
    acc: *mut crate::shared::plan::expr_acc_wide::SiftAggAcc,
    gid: u32,
    val: u64,
) -> bool {
    let mut result = false;
    pg_run_void(|| unsafe {
        let tag = ((*acc).n as u64 & SIFT_TIER_TAG_MASK) as u32;
        let stats = du_stats_ptr();
        if tag != SIFT_TIER_SPILLABLE && (*ts_ptr).is_null() {
            let gflat_b = if (*gflat_ptr).is_null() {
                0
            } else {
                sift_du64g_bytes(*gflat_ptr)
            };
            let ts_b = budget.saturating_sub(gflat_b);
            let rs = sift_rs_tiered_create(ts_b);
            *ts_ptr = alloc_owned_wrapper::<CSiftTieredSet, SiftRsTieredSet>(
                cx.cast(),
                rs,
                sift_rs_tiered_drop,
            )?;
        }
        let ts_rs = if (*ts_ptr).is_null() {
            ptr::null_mut()
        } else {
            (**ts_ptr).rs
        };
        let gf_rs = if (*gflat_ptr).is_null() {
            ptr::null_mut()
        } else {
            (**gflat_ptr).rs
        };
        let mut rc = sift_rs_tiered_add_slow(ts_rs, gf_rs, budget, acc, gid, val, stats.cast());
        if rc == -1 {
            let ts_b = sift_tiered_bytes(*ts_ptr);
            let gb = budget.saturating_sub(ts_b);
            if gb < 2048 {
                result = false;
                return Ok(());
            }
            let cap = dist_pair_radix();
            *gflat_ptr = du64g_create_inner(cx, gb, cap)?;
            rc = sift_rs_tiered_add_slow(
                ts_rs,
                (**gflat_ptr).rs,
                budget,
                acc,
                gid,
                val,
                stats.cast(),
            );
        }
        result = rc > 0;
        Ok(())
    });
    result
}
pub unsafe fn sift_tiered_drain_acc(
    ts: *mut CSiftTieredSet,
    acc: *mut crate::shared::plan::expr_acc_wide::SiftAggAcc,
    func: *const c_void,
    arg: *mut c_void,
) {
    pg_run_void(|| unsafe {
        let mut buf = vec![0u64; SIFT_TIER2_MAX_BITS];
        let ts_rs = if ts.is_null() {
            ptr::null_mut()
        } else {
            (*ts).rs
        };
        let n =
            sift_rs_tiered_drain_collect(ts_rs, acc, buf.as_mut_ptr(), SIFT_TIER2_MAX_BITS as u32)
                as usize;
        for &v in buf.iter().take(n) {
            let mut a = SiftCoreBArgs {
                p0: func.cast_mut(),
                p1: arg,
                u0: v,
                ..SiftCoreBArgs::default()
            };
            crate::pipe::callbacks::invoke_u64(&mut a)?;
        }
        Ok(())
    });
}
