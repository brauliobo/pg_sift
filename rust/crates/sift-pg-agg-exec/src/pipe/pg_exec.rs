use crate::abi::pg_leaves::c_try;
use crate::common::{CSiftOwnedHandle, alloc_owned_wrapper, du_stats_ptr, free_owned_handle, host_limit, pg_run_void};
use crate::host::{
    sift_rs_acc_wide_overflow_err, sift_rs_du64_add, sift_rs_du64_bytes, sift_rs_du64_bytes_after, sift_rs_du64_count,
    sift_rs_du64_create, sift_rs_du64_drop, sift_rs_du64_iter_next, sift_rs_du64g_add_batch, sift_rs_du64g_bytes,
    sift_rs_du64g_create, sift_rs_du64g_drop, sift_rs_du64g_groups_next, sift_rs_du64g_groups_prepare,
    sift_rs_du64g_pairs_next, sift_rs_du64g_pairs_prepare, sift_rs_du64g_set_budget, sift_rs_tiered_add_slow,
    sift_rs_tiered_bytes, sift_rs_tiered_create, sift_rs_tiered_drain_collect, sift_rs_tiered_drop,
    sift_rs_vcal_date_to_ts, sift_rs_vcal_date_trunc, sift_rs_vcal_extract, zone_cover, zone_local_offset,
    zone_offset_at,
};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::plan::dist_tiered::SiftRsTieredSet;
use crate::shared::plan::group_distinct_u64::SiftRsDistinctU64;
use crate::shared::plan::group_du64_grouped::SiftRsDu64G;
use crate::shared::sys::root_zoneoff::ZoneOff;
use core::ffi::c_int;
use core::ptr;
use sift_agg_vexpr::cal::USECS_PER_DAY;
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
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
fn cal_bit(chk: &[u64], i: usize) -> bool {
    ((chk[i >> 6] >> (i & 63)) & 1) != 0
}
#[inline]
const fn cal_is_special_ts(v: i64) -> bool {
    v == i64::MIN || v == i64::MAX
}
#[inline]
const fn is_valid_timestamp(v: i64) -> bool {
    v >= CAL_MIN_TS_US && v < CAL_MAX_TS_US
}
fn cal_cover_ts(zone: Option<&mut ZoneOff>, vals: &[i64], chk: &[u64], pad_back: i64, pad_fwd: i64) -> bool {
    let Some(zone) = zone else {
        return false;
    };
    let (mut lo, mut hi) = (i64::MAX, i64::MIN);
    for (i, &v) in vals.iter().enumerate() {
        if cal_bit(chk, i) && !cal_is_special_ts(v) {
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    if lo > hi {
        return false;
    }
    let qlo = if lo > i64::MIN + pad_back { lo - pad_back } else { i64::MIN + 1 };
    let qhi = if hi < i64::MAX - pad_fwd { hi + pad_fwd } else { i64::MAX - 1 };
    unsafe {
        zone_cover(zone, qlo, qhi);
        hi >= zone.reach - 2 * USECS_PER_DAY
    }
}
fn cal_cover_dates(zone: Option<&mut ZoneOff>, vals: &[i32], chk: &[u64]) -> bool {
    let Some(zone) = zone else {
        return false;
    };
    let (mut lo, mut hi) = (i64::MAX, i64::MIN);
    for (i, &v) in vals.iter().enumerate() {
        if cal_bit(chk, i) && v != i32::MIN && v != i32::MAX && (CAL_DATE_TS_FIRST..CAL_DATE_TS_END).contains(&v) {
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
        hi >= zone.reach - 2 * USECS_PER_DAY
    }
}
#[inline]
fn zone_pieces(zone: Option<&ZoneOff>) -> (*const i64, *const i64, c_int) {
    zone.map_or((ptr::null(), ptr::null(), 0), |z| (z.from.cast_const(), z.off.cast_const(), z.n))
}
pub(crate) enum CalExtractSrc<'a> {
    Date(&'a [i32]),
    Ts(&'a [i64]),
}
pub(crate) fn vcal_date_to_ts_impl(
    dst: &mut [i64],
    vals: &[i32],
    mut zone: Option<&mut ZoneOff>,
    chk: &[u64],
) -> c_int {
    let count = vals.len().min(dst.len());
    let n = count as u16;
    unsafe {
        if !cal_cover_dates(zone.as_deref_mut(), &vals[..count], chk) {
            let (zf, zo, zn) = zone_pieces(zone.as_deref());
            return sift_rs_vcal_date_to_ts(dst.as_mut_ptr(), vals.as_ptr(), n, zf, zo, zn, chk.as_ptr());
        }
        let mut first =
            sift_rs_vcal_date_to_ts(dst.as_mut_ptr(), vals.as_ptr(), n, ptr::null(), ptr::null(), 0, chk.as_ptr());
        if let Some(z) = zone.as_deref_mut() {
            for (i, (slot, &av)) in dst[..count].iter_mut().zip(&vals[..count]).enumerate() {
                if !cal_bit(chk, i) || cal_is_special_ts(*slot) || !(CAL_DATE_TS_FIRST..CAL_DATE_TS_END).contains(&av) {
                    continue;
                }
                let cur = *slot - zone_local_offset(z, *slot);
                *slot = cur;
                if !cal_is_special_ts(cur) && !is_valid_timestamp(cur) && (first < 0 || (i as i32) < first) {
                    first = i as i32;
                }
            }
        }
        first
    }
}
pub(crate) fn vcal_date_trunc_impl(
    dst: &mut [i64],
    vals: &[i64],
    unit: c_int,
    mut zone: Option<&mut ZoneOff>,
    chk: &[u64],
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
    let count = vals.len().min(dst.len()).min(VEC_LEN);
    let n = count as u16;
    unsafe {
        if !cal_cover_ts(zone.as_deref_mut(), &vals[..count], chk, pad_back, 2 * USECS_PER_DAY) {
            let (zf, zo, zn) = zone_pieces(zone.as_deref());
            return sift_rs_vcal_date_trunc(dst.as_mut_ptr(), vals.as_ptr(), n, unit, zf, zo, zn, chk.as_ptr());
        }
        let mut offs = [0i64; VEC_LEN];
        let mut local_in = [0i64; VEC_LEN];
        if let Some(z) = zone.as_deref_mut() {
            for (i, &av) in vals[..count].iter().enumerate() {
                if cal_bit(chk, i) && !cal_is_special_ts(av) {
                    offs[i] = zone_offset_at(z, av);
                    local_in[i] = av + offs[i];
                } else {
                    local_in[i] = av;
                }
            }
            let _ = sift_rs_vcal_date_trunc(
                dst.as_mut_ptr(),
                local_in.as_ptr(),
                n,
                unit,
                ptr::null(),
                ptr::null(),
                0,
                chk.as_ptr(),
            );
            let mut first = -1;
            for (i, (slot, &off_i)) in dst[..count].iter_mut().zip(&offs[..count]).enumerate() {
                let dv = *slot;
                if cal_is_special_ts(dv) || !cal_bit(chk, i) {
                    continue;
                }
                let back = if unit >= SVU_DAY { zone_local_offset(z, dv) } else { off_i };
                let res = dv - back;
                *slot = res;
                if res < CAL_MIN_TS_US && first < 0 {
                    first = i as i32;
                }
            }
            return first;
        }
        -1
    }
}
pub(crate) fn vcal_extract_impl(
    out: &mut CSiftVec,
    src: CalExtractSrc<'_>,
    field: c_int,
    mut zone: Option<&mut ZoneOff>,
    chk: &[u64],
    special: &mut [u64],
) {
    unsafe {
        match src {
            CalExtractSrc::Ts(ts_s) => {
                let count = ts_s.len().min(VEC_LEN);
                let n = count as u16;
                if cal_cover_ts(zone.as_deref_mut(), &ts_s[..count], chk, 0, 0) && field != SVF_EPOCH {
                    if let Some(z) = zone.as_deref_mut() {
                        let mut local_in = [0i64; VEC_LEN];
                        for (i, (slot, &v)) in local_in.iter_mut().zip(&ts_s[..count]).enumerate() {
                            *slot = if cal_bit(chk, i) && !cal_is_special_ts(v) { v + zone_offset_at(z, v) } else { v };
                        }
                        sift_rs_vcal_extract(
                            out.data_mut_ptr().cast(),
                            local_in.as_ptr().cast(),
                            false,
                            n,
                            field,
                            ptr::null(),
                            ptr::null(),
                            0,
                            chk.as_ptr(),
                            special.as_mut_ptr(),
                        );
                        return;
                    }
                }
                let (zf, zo, zn) = zone_pieces(zone.as_deref());
                sift_rs_vcal_extract(
                    out.data_mut_ptr().cast(),
                    ts_s.as_ptr().cast(),
                    false,
                    n,
                    field,
                    zf,
                    zo,
                    zn,
                    chk.as_ptr(),
                    special.as_mut_ptr(),
                );
            }
            CalExtractSrc::Date(ds) => {
                let n = ds.len().min(VEC_LEN) as u16;
                sift_rs_vcal_extract(
                    out.data_mut_ptr().cast(),
                    ds.as_ptr().cast(),
                    true,
                    n,
                    field,
                    ptr::null(),
                    ptr::null(),
                    0,
                    chk.as_ptr(),
                    special.as_mut_ptr(),
                );
            }
        }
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
pub fn sift_du64_create(cx: McxtRef<'_>, budget_bytes: u64) -> *mut CSiftDistinctU64 {
    let mut out = ptr::null_mut();
    pg_run_void(|| {
        out = unsafe {
            alloc_owned_wrapper::<CSiftDistinctU64, SiftRsDistinctU64>(
                cx.as_ptr().cast(),
                sift_rs_du64_create(budget_bytes),
                sift_rs_du64_drop,
            )
        }?;
        Ok(())
    });
    out
}
pub unsafe fn sift_du64_add(d: &mut CSiftDistinctU64, vals: &[u64]) -> u32 {
    unsafe { sift_rs_du64_add(d.rs, vals.as_ptr(), vals.len() as u32) }
}
pub unsafe fn sift_du64_count(d: &CSiftDistinctU64) -> u64 {
    unsafe { sift_rs_du64_count(d.rs) }
}
pub unsafe fn sift_du64_bytes(d: &CSiftDistinctU64) -> u64 {
    unsafe { sift_rs_du64_bytes(d.rs) }
}
pub unsafe fn sift_du64_bytes_after(d: &CSiftDistinctU64, more: u32) -> u64 {
    unsafe { sift_rs_du64_bytes_after(d.rs, more) }
}
pub unsafe fn sift_du64_each(d: &CSiftDistinctU64, mut emit: impl FnMut(u64)) {
    pg_run_void(|| unsafe {
        let mut cursor = 0u64;
        let mut val = 0u64;
        while sift_rs_du64_iter_next(d.rs, &mut cursor, &mut val) {
            c_try(|| emit(val))?;
        }
        Ok(())
    });
}
fn du64g_create_inner(cx: McxtRef<'_>, budget_bytes: u64, radix_cap: u64) -> Result<*mut CSiftDu64G, SiftError> {
    let rs = sift_rs_du64g_create(budget_bytes, radix_cap);
    unsafe { alloc_owned_wrapper::<CSiftDu64G, SiftRsDu64G>(cx.as_ptr().cast(), rs, sift_rs_du64g_drop) }
}
pub fn sift_du64g_create_ex(cx: McxtRef<'_>, budget_bytes: u64, radix_cap: u64) -> *mut CSiftDu64G {
    let mut out = ptr::null_mut();
    pg_run_void(|| {
        out = du64g_create_inner(cx, budget_bytes, radix_cap)?;
        Ok(())
    });
    out
}
pub fn sift_du64g_create(cx: McxtRef<'_>, budget_bytes: u64) -> *mut CSiftDu64G {
    let cap = dist_pair_radix();
    sift_du64g_create_ex(cx, budget_bytes, cap)
}
pub unsafe fn sift_du64g_set_budget(d: &mut CSiftDu64G, budget_bytes: u64) {
    unsafe { sift_rs_du64g_set_budget(d.rs, budget_bytes) };
}
pub unsafe fn sift_du64g_bytes(d: &CSiftDu64G) -> u64 {
    unsafe { sift_rs_du64g_bytes(d.rs) }
}
pub unsafe fn sift_du64g_add_batch(d: &mut CSiftDu64G, gids: &[u32], vals: &[u64]) -> u32 {
    assert_eq!(gids.len(), vals.len());
    let mut done = 0u32;
    let stats = du_stats_ptr();
    unsafe {
        pg_global::result(|| {
            sift_rs_du64g_add_batch(d.rs, gids.as_ptr(), vals.as_ptr(), vals.len() as u32, stats.cast(), &mut done)
        });
    }
    done
}
unsafe fn du64g_emit_u32_u64(d: &mut CSiftDu64G, mut emit: impl FnMut(u32, u64), pairs: bool) {
    let lim = host_limit(c"dist_final_scratch", i64::from(u32::MAX)) as u64;
    let stats = du_stats_ptr();
    pg_run_void(|| unsafe {
        crate::guard::call_host(|err| {
            if pairs {
                sift_rs_du64g_pairs_prepare(d.rs, lim, stats.cast(), err)
            } else {
                sift_rs_du64g_groups_prepare(d.rs, lim, stats.cast(), err)
            }
        })?;
        let mut cursor = 0u64;
        let mut gid = 0u32;
        let mut val = 0u64;
        while if pairs {
            sift_rs_du64g_pairs_next(d.rs, &mut cursor, &mut gid, &mut val)
        } else {
            sift_rs_du64g_groups_next(d.rs, &mut cursor, &mut gid, &mut val)
        } {
            c_try(|| emit(gid, val))?;
        }
        Ok(())
    });
}
pub unsafe fn sift_du64g_groups(d: &mut CSiftDu64G, emit: impl FnMut(u32, u64)) {
    unsafe { du64g_emit_u32_u64(d, emit, false) };
}
pub unsafe fn sift_du64g_pairs(d: &mut CSiftDu64G, emit: impl FnMut(u32, u64)) {
    unsafe { du64g_emit_u32_u64(d, emit, true) };
}
pub unsafe fn sift_tiered_bytes(ts: Option<&CSiftTieredSet>) -> u64 {
    ts.map_or(0, |ts| unsafe { sift_rs_tiered_bytes(ts.rs) })
}
pub unsafe fn sift_tiered_free(ts: *mut CSiftTieredSet) {
    unsafe { free_owned_handle(ts) };
}
pub unsafe fn sift_tiered_add_slow(
    cx: McxtRef<'_>,
    budget: u64,
    ts_ptr: *mut *mut CSiftTieredSet,
    gflat_ptr: *mut *mut CSiftDu64G,
    acc: *mut sift_abi::acc::Acc,
    gid: u32,
    val: u64,
) -> bool {
    let mut result = false;
    pg_run_void(|| unsafe {
        let tag = ((*acc).n as u64 & SIFT_TIER_TAG_MASK) as u32;
        let stats = du_stats_ptr();
        if tag != SIFT_TIER_SPILLABLE && (*ts_ptr).is_null() {
            let gflat_b = if (*gflat_ptr).is_null() { 0 } else { sift_du64g_bytes(&**gflat_ptr) };
            let ts_b = budget.saturating_sub(gflat_b);
            let rs = sift_rs_tiered_create(ts_b);
            *ts_ptr =
                alloc_owned_wrapper::<CSiftTieredSet, SiftRsTieredSet>(cx.as_ptr().cast(), rs, sift_rs_tiered_drop)?;
        }
        let ts_rs = if (*ts_ptr).is_null() { ptr::null_mut() } else { (**ts_ptr).rs };
        let gf_rs = if (*gflat_ptr).is_null() { ptr::null_mut() } else { (**gflat_ptr).rs };
        let mut rc = sift_rs_tiered_add_slow(ts_rs, gf_rs, budget, acc, gid, val, stats.cast());
        if rc == -1 {
            let ts_b = sift_tiered_bytes((*ts_ptr).as_ref());
            let gb = budget.saturating_sub(ts_b);
            if gb < 2048 {
                result = false;
                return Ok(());
            }
            let cap = dist_pair_radix();
            *gflat_ptr = du64g_create_inner(cx, gb, cap)?;
            rc = sift_rs_tiered_add_slow(ts_rs, (**gflat_ptr).rs, budget, acc, gid, val, stats.cast());
        }
        result = rc > 0;
        Ok(())
    });
    result
}
pub unsafe fn sift_tiered_drain_acc(
    ts: Option<&mut CSiftTieredSet>,
    acc: &mut sift_abi::acc::Acc,
    mut emit: impl FnMut(u64),
) {
    pg_run_void(|| unsafe {
        let mut buf = vec![0u64; SIFT_TIER2_MAX_BITS];
        let ts_rs = ts.map_or(ptr::null_mut(), |ts| ts.rs);
        let n = sift_rs_tiered_drain_collect(ts_rs, acc, buf.as_mut_ptr(), SIFT_TIER2_MAX_BITS as u32) as usize;
        for &v in buf.iter().take(n) {
            c_try(|| emit(v))?;
        }
        Ok(())
    });
}
