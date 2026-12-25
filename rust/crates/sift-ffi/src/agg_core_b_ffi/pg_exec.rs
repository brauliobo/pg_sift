//! Direct Rust implementations replacing `src/host_pg/agg_exec_pg.c` sections 1-5:
//! wide accumulator overflow, calendar kernels (`vcal_*`), raw byte-slice key
//! interner (`sift_rawkeys_*`), exact/grouped/tiered distinct (`sift_du64_*`,
//! `sift_du64g_*`, `sift_tiered_*`), and Top-N tournament (`sift_tourn_*`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_agg_vexpr::cal::USECS_PER_DAY;
use sift_host::SiftError;
use sift_vec::VEC_LEN;

use crate::agg_plan_ffi::acc_wide::sift_rs_acc_wide_overflow_err;
use crate::agg_plan_ffi::cal::{
    sift_rs_vcal_date_to_ts, sift_rs_vcal_date_trunc, sift_rs_vcal_extract,
};
use crate::agg_plan_ffi::distinct_du64g::{
    SiftRsDu64G, sift_rs_du64g_add, sift_rs_du64g_add_batch, sift_rs_du64g_bytes,
    sift_rs_du64g_create, sift_rs_du64g_drop, sift_rs_du64g_groups_next,
    sift_rs_du64g_groups_prepare, sift_rs_du64g_pairs_next, sift_rs_du64g_pairs_prepare,
    sift_rs_du64g_set_budget,
};
use crate::agg_plan_ffi::distinct_tiered::{
    SiftRsTieredSet, sift_rs_tiered_add_slow, sift_rs_tiered_bytes, sift_rs_tiered_create,
    sift_rs_tiered_drain_collect, sift_rs_tiered_drop,
};
use crate::agg_plan_ffi::distinct_u64::{
    SiftRsDistinctU64, sift_rs_du64_add, sift_rs_du64_bytes, sift_rs_du64_bytes_after,
    sift_rs_du64_count, sift_rs_du64_create, sift_rs_du64_drop, sift_rs_du64_iter_next,
};
use crate::agg_plan_ffi::rawkey::{
    SiftRsRawKeys, sift_rs_rawkeys_bytes, sift_rs_rawkeys_code, sift_rs_rawkeys_drop,
    sift_rs_rawkeys_new, sift_rs_rawkeys_presize, sift_rs_rawkeys_reset,
};
use crate::flip7_core_root::zoneoff::{ZoneOff, zone_cover, zone_local_offset, zone_offset_at};
use crate::guard::opt_slice;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::{
    CB_INVOKE_U32_U64, CB_INVOKE_U64, CSiftOwnedHandle, SiftCoreBArgs, alloc_owned_wrapper,
    cb_core, du_stats_ptr, free_owned_handle, host_limit, pg_run_void,
};

// ============================================================================
// 1. Wide accumulator overflow (`agg/acc_wide.h`)
// ============================================================================

/// Raises PG numeric range overflow error for wide accumulators (`sift_agg_wide_overflow`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_wide_overflow() -> ! {
    // SAFETY: `sift_rs_acc_wide_overflow_err` always returns `ErrRange`; `pg_rs_call` diverges.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_acc_wide_overflow_err(eb)) };
    unreachable!("sift_agg_wide_overflow must diverge via sift_pg_raise_status")
}

// ============================================================================
// 2. Calendar kernels (`agg/vexpr/cal.h`)
// ============================================================================

const CAL_MIN_TS_US: i64 = -211_813_488_000_000_000;
const CAL_MAX_TS_US: i64 = 9_223_371_331_200_000_000;
const CAL_DATE_TS_FIRST: i32 = -2_451_545;
const CAL_DATE_TS_END: i32 = 106_751_983;

const SVU_DAY: c_int = 3;
const SVU_WEEK: c_int = 4;
const SVU_MONTH: c_int = 5;
const SVU_QUARTER: c_int = 6;
const SVU_YEAR: c_int = 7;
const SVF_EPOCH: c_int = 9;

#[inline]
unsafe fn cal_bit(m: *const u64, i: usize) -> bool {
    // SAFETY: `m` covers `ceil(n / 64)` words.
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
    // SAFETY: `a` holds `count` elements and `chk` covers `count` bits.
    let vals = unsafe { opt_slice(a, count) };
    for (i, &v) in vals.iter().enumerate() {
        // SAFETY: `i < count`.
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
    // SAFETY: `zone` is non-null and valid.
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
    // SAFETY: `a` holds `count` elements and `chk` covers `count` bits.
    let vals = unsafe { opt_slice(a, count) };
    for (i, &v) in vals.iter().enumerate() {
        // SAFETY: `i < count`.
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
    // SAFETY: `zone` is non-null and valid.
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
        // SAFETY: `zone` is non-null and valid.
        unsafe {
            (
                (*zone).from.cast_const(),
                (*zone).off.cast_const(),
                (*zone).n,
            )
        }
    }
}

/// Converts PG dates (`i32`) to timestamps (`i64`), supporting post-2038 POSIX TZ rules.
///
/// # Safety
/// `d`, `a`, `chk`, and optional `zone` must satisfy `agg/vexpr/cal.h`.
pub(crate) unsafe fn vcal_date_to_ts_impl(
    d: *mut i64,
    a: *const i32,
    n: u16,
    zone: *mut ZoneOff,
    chk: *const u64,
) -> c_int {
    // SAFETY: pointers follow `cal.h` contracts.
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
                && (first < 0 || (i as c_int) < first)
            {
                first = i as c_int;
            }
        }
        first
    }
}

/// Truncates PG timestamps (`i64`) to `unit` in optional `zone`.
///
/// # Safety
/// `d`, `a`, `chk`, and optional `zone` must satisfy `agg/vexpr/cal.h`.
pub(crate) unsafe fn vcal_date_trunc_impl(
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
    // SAFETY: pointers follow `cal.h` contracts.
    unsafe {
        if !cal_cover_ts(zone, a, n, chk, pad_back, 2 * USECS_PER_DAY) {
            let (zf, zo, zn) = zone_pieces(zone);
            return sift_rs_vcal_date_trunc(d, a, n, unit, zf, zo, zn, chk);
        }
        let count = usize::from(n).min(VEC_LEN);
        let mut offs = [0i64; VEC_LEN];
        let mut local_in = [0i64; VEC_LEN];
        for i in 0..count {
            let av = *a.add(i);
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
                    first = i as c_int;
                }
            }
        }
        first
    }
}

/// Extracts `field` from dates or timestamps in optional `zone`.
///
/// # Safety
/// All pointers must satisfy `agg/vexpr/cal.h`.
pub(crate) unsafe fn vcal_extract_impl(
    out: *mut c_void,
    a: *const c_void,
    is_date: bool,
    n: u16,
    field: c_int,
    zone: *mut ZoneOff,
    chk: *const u64,
    special: *mut u64,
) {
    // SAFETY: pointers follow `cal.h` contracts.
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
                    local_in.as_ptr().cast::<c_void>(),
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

// ============================================================================
// 3. Raw byte-slice key interner (`agg/ht/rawkey.h`)
// ============================================================================

pub type CSiftRawKeys = CSiftOwnedHandle<SiftRsRawKeys>;

/// Creates a `SiftRawKeys` owned by `cx` (`sift_rawkeys_new`).
///
/// # Safety
/// `cx` must be a valid PG `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rawkeys_new(cx: *mut c_void) -> *mut CSiftRawKeys {
    let mut out = ptr::null_mut();
    // SAFETY: allocates wrapper under `pg_rs_call` with zero live `Drop` locals.
    pg_run_void(|| unsafe {
        let rs = sift_rs_rawkeys_new();
        out = alloc_owned_wrapper::<CSiftRawKeys, SiftRsRawKeys>(cx, rs, sift_rs_rawkeys_drop)?;
        Ok(())
    });
    out
}

/// Presizes a `SiftRawKeys` (`sift_rawkeys_presize`).
///
/// # Safety
/// `m` must be a valid `SiftRawKeys`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rawkeys_presize(m: *mut CSiftRawKeys, n: u32) {
    // SAFETY: `m` is valid.
    unsafe { sift_rs_rawkeys_presize((*m).rs, n) };
}

/// Interns `(p, len)` into `m` (`sift_rawkeys_code`).
///
/// # Safety
/// `m` and `(p, len)` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rawkeys_code(
    m: *mut CSiftRawKeys,
    p: *const c_void,
    len: u32,
) -> *mut u32 {
    let mut out = ptr::null_mut();
    // SAFETY: invokes `sift_rs_rawkeys_code` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_rawkeys_code((*m).rs, p, len, &mut out, eb)
        });
    }
    out
}

/// Returns resident bytes of `m` (`sift_rawkeys_bytes`).
///
/// # Safety
/// `m` must be a valid `SiftRawKeys`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rawkeys_bytes(m: *const CSiftRawKeys) -> u64 {
    // SAFETY: `m` is valid.
    unsafe { sift_rs_rawkeys_bytes((*m).rs) }
}

/// Resets `m` (`sift_rawkeys_reset`).
///
/// # Safety
/// `m` must be a valid `SiftRawKeys`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rawkeys_reset(m: *mut CSiftRawKeys) {
    // SAFETY: `m` is valid.
    unsafe { sift_rs_rawkeys_reset((*m).rs) };
}

/// Drops and frees `m` (`sift_rawkeys_free`).
///
/// # Safety
/// `m` must be null or a valid `SiftRawKeys`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rawkeys_free(m: *mut CSiftRawKeys) {
    // SAFETY: delegates to shared owned-handle teardown.
    unsafe { free_owned_handle(m) };
}

// ============================================================================
// 4. Exact distinct u64, grouped du64g, and 3-tier distinct (`agg/distinct/`)
// ============================================================================

const DU64G_RADIX_CAP: i64 = 1 << 17;
const SIFT_TIER_SPILLABLE: u32 = 4;
const SIFT_TIER_TAG_MASK: u64 = 0x7;
const SIFT_TIER2_MAX_BITS: usize = 8192;

pub type CSiftDistinctU64 = CSiftOwnedHandle<SiftRsDistinctU64>;
pub type CSiftDu64G = CSiftOwnedHandle<SiftRsDu64G>;
pub type CSiftTieredSet = CSiftOwnedHandle<SiftRsTieredSet>;

/// Creates a `SiftDistinctU64` owned by `cx` (`sift_du64_create`).
///
/// # Safety
/// `cx` must be a valid PG `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64_create(
    cx: *mut c_void,
    budget_bytes: u64,
) -> *mut CSiftDistinctU64 {
    let mut out = ptr::null_mut();
    // SAFETY: allocates wrapper under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let rs = sift_rs_du64_create(budget_bytes);
        out =
            alloc_owned_wrapper::<CSiftDistinctU64, SiftRsDistinctU64>(cx, rs, sift_rs_du64_drop)?;
        Ok(())
    });
    out
}

/// Adds `n` values from `vals` (`sift_du64_add`).
///
/// # Safety
/// `d` and `vals[0..n]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64_add(d: *mut CSiftDistinctU64, vals: *const u64, n: u32) -> u32 {
    // SAFETY: `d` and `vals` are valid.
    unsafe { sift_rs_du64_add((*d).rs, vals, n) }
}

/// Returns distinct count (`sift_du64_count`).
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64_count(d: *const CSiftDistinctU64) -> u64 {
    // SAFETY: `d` is valid.
    unsafe { sift_rs_du64_count((*d).rs) }
}

/// Returns resident bytes (`sift_du64_bytes`).
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64_bytes(d: *const CSiftDistinctU64) -> u64 {
    // SAFETY: `d` is valid.
    unsafe { sift_rs_du64_bytes((*d).rs) }
}

/// Returns projected bytes after `more` insertions (`sift_du64_bytes_after`).
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64_bytes_after(d: *const CSiftDistinctU64, more: u32) -> u64 {
    // SAFETY: `d` is valid.
    unsafe { sift_rs_du64_bytes_after((*d).rs, more) }
}

/// Emits every distinct value in `d` to `func(arg, v)` (`sift_du64_each`).
///
/// # Safety
/// `d` and `func` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64_each(
    d: *const CSiftDistinctU64,
    func: *const c_void,
    arg: *mut c_void,
) {
    // SAFETY: invokes C callback via `SIFT_HOST_TRY` under `pg_rs_call`.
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
            cb_core(CB_INVOKE_U64, &mut a)?;
        }
        Ok(())
    });
}

/// Drops and frees `d` (`sift_du64_free`).
///
/// # Safety
/// `d` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64_free(d: *mut CSiftDistinctU64) {
    // SAFETY: shared teardown.
    unsafe { free_owned_handle(d) };
}

unsafe fn du64g_create_inner(
    cx: *mut c_void,
    budget_bytes: u64,
    radix_cap: u64,
) -> Result<*mut CSiftDu64G, SiftError> {
    let rs = sift_rs_du64g_create(budget_bytes, radix_cap);
    // SAFETY: `cx` is a valid PG MemoryContext.
    unsafe { alloc_owned_wrapper::<CSiftDu64G, SiftRsDu64G>(cx, rs, sift_rs_du64g_drop) }
}

/// Creates a `SiftDu64G` with explicit radix cap (`sift_du64g_create_ex`).
///
/// # Safety
/// `cx` must be a valid PG `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64g_create_ex(
    cx: *mut c_void,
    budget_bytes: u64,
    radix_cap: u64,
) -> *mut CSiftDu64G {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        out = du64g_create_inner(cx, budget_bytes, radix_cap)?;
        Ok(())
    });
    out
}

/// Creates a `SiftDu64G` using `dist_pair_radix` limit (`sift_du64g_create`).
///
/// # Safety
/// `cx` must be a valid PG `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64g_create(cx: *mut c_void, budget_bytes: u64) -> *mut CSiftDu64G {
    let cap = host_limit(c"dist_pair_radix", DU64G_RADIX_CAP).max(0) as u64;
    // SAFETY: delegates to `sift_du64g_create_ex`.
    unsafe { sift_du64g_create_ex(cx, budget_bytes, cap) }
}

/// Updates budget of `d` (`sift_du64g_set_budget`).
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64g_set_budget(d: *mut CSiftDu64G, budget_bytes: u64) {
    // SAFETY: `d` is valid.
    unsafe { sift_rs_du64g_set_budget((*d).rs, budget_bytes) };
}

/// Returns resident bytes of `d` (`sift_du64g_bytes`).
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64g_bytes(d: *const CSiftDu64G) -> u64 {
    // SAFETY: `d` is valid.
    unsafe { sift_rs_du64g_bytes((*d).rs) }
}

/// Inserts one `(gid, value)` pair (`sift_du64g_add`).
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64g_add(d: *mut CSiftDu64G, gid: u32, value: u64) -> bool {
    // SAFETY: `d` is valid.
    unsafe { sift_rs_du64g_add((*d).rs, gid, value, du_stats_ptr().cast()) }
}

/// Inserts a batch of `(gids, vals)` (`sift_du64g_add_batch`).
///
/// # Safety
/// `d`, `gids[0..n]`, and `vals[0..n]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64g_add_batch(
    d: *mut CSiftDu64G,
    gids: *const u32,
    vals: *const u64,
    n: u32,
) -> u32 {
    let mut done = 0u32;
    let stats = du_stats_ptr();
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_du64g_add_batch((*d).rs, gids, vals, n, stats.cast(), &mut done, eb)
        });
    }
    done
}

unsafe fn du64g_emit_u32_u64(
    d: *mut CSiftDu64G,
    func: *const c_void,
    arg: *mut c_void,
    pairs: bool,
) {
    let lim = host_limit(c"dist_final_scratch", i64::from(u32::MAX)) as u64;
    let stats = du_stats_ptr();
    // SAFETY: prepares & iterates under `pg_rs_call`; C callback runs in `SIFT_HOST_TRY`.
    pg_run_void(|| unsafe {
        let mut inner_eb = sift_abi::SiftErrBuf::zeroed();
        let st = if pairs {
            sift_rs_du64g_pairs_prepare((*d).rs, lim, stats.cast(), &mut inner_eb)
        } else {
            sift_rs_du64g_groups_prepare((*d).rs, lim, stats.cast(), &mut inner_eb)
        };
        if !st.is_ok() {
            return Err(SiftError::from_err_buf(st, &inner_eb));
        }
        let mut cursor = 0u64;
        let mut gid = 0u32;
        let mut val = 0u64;
        while if pairs {
            sift_rs_du64g_pairs_next((*d).rs, &mut cursor, &mut gid, &mut val)
        } else {
            sift_rs_du64g_groups_next((*d).rs, &mut cursor, &mut gid, &mut val)
        } {
            let mut a = SiftCoreBArgs {
                p0: func.cast_mut(),
                p1: arg,
                u0: u64::from(gid),
                u1: val,
                ..SiftCoreBArgs::default()
            };
            cb_core(CB_INVOKE_U32_U64, &mut a)?;
        }
        Ok(())
    });
}

/// Emits `(gid, count)` for every group (`sift_du64g_groups`).
///
/// # Safety
/// `d` and `func` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64g_groups(
    d: *mut CSiftDu64G,
    func: *const c_void,
    arg: *mut c_void,
) {
    // SAFETY: delegates to shared emitter.
    unsafe { du64g_emit_u32_u64(d, func, arg, false) };
}

/// Emits every distinct `(gid, value)` pair (`sift_du64g_pairs`).
///
/// # Safety
/// `d` and `func` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64g_pairs(
    d: *mut CSiftDu64G,
    func: *const c_void,
    arg: *mut c_void,
) {
    // SAFETY: delegates to shared emitter.
    unsafe { du64g_emit_u32_u64(d, func, arg, true) };
}

/// Drops and frees `d` (`sift_du64g_free`).
///
/// # Safety
/// `d` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_du64g_free(d: *mut CSiftDu64G) {
    // SAFETY: shared teardown.
    unsafe { free_owned_handle(d) };
}

/// Returns resident bytes of `ts` (`sift_tiered_bytes`).
///
/// # Safety
/// `ts` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tiered_bytes(ts: *const CSiftTieredSet) -> u64 {
    if ts.is_null() {
        0
    } else {
        // SAFETY: `ts` is non-null and valid.
        unsafe { sift_rs_tiered_bytes((*ts).rs) }
    }
}

/// Drops and frees `ts` (`sift_tiered_free`).
///
/// # Safety
/// `ts` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tiered_free(ts: *mut CSiftTieredSet) {
    // SAFETY: shared teardown.
    unsafe { free_owned_handle(ts) };
}

/// Slow-path Tier 1..3 insertion (`sift_tiered_add_slow`).
///
/// # Safety
/// `cx`, `ts_ptr`, `gflat_ptr`, and `acc` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tiered_add_slow(
    cx: *mut c_void,
    budget: u64,
    ts_ptr: *mut *mut CSiftTieredSet,
    gflat_ptr: *mut *mut CSiftDu64G,
    acc: *mut crate::agg_plan_ffi::acc_wide::SiftAggAcc,
    gid: u32,
    val: u64,
) -> bool {
    let mut result = false;
    // SAFETY: allocates lazy handles via `SIFT_HOST_TRY` under `pg_rs_call`.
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
                cx,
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
            let cap = host_limit(c"dist_pair_radix", DU64G_RADIX_CAP).max(0) as u64;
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

/// Drains Tier 0..2 distinct values of `acc` through `func(arg, val)` (`sift_tiered_drain_acc`).
///
/// # Safety
/// `ts` (nullable), `acc`, and `func` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tiered_drain_acc(
    ts: *mut CSiftTieredSet,
    acc: *mut crate::agg_plan_ffi::acc_wide::SiftAggAcc,
    func: *const c_void,
    arg: *mut c_void,
) {
    // SAFETY: drains into a Rust Vec dropped inside `ffi_guard!` before `pg_rs_call` can raise.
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
            cb_core(CB_INVOKE_U64, &mut a)?;
        }
        Ok(())
    });
}
