use crate::abi::pg_leaves::c_try;
use crate::common::{CSiftOwnedHandle, alloc_owned_wrapper, du_stats_ptr, host_limit, pg_run_void};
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
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtRef, borrow::PgRef};
use sift_vec::VEC_LEN;
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_wide_overflow() -> ! {
    let mut eb = sift_abi::SiftErrBuf::default();
    let st = sift_rs_acc_wide_overflow_err(&mut eb);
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
fn cal_cover_range(
    zone: Option<&mut ZoneOff>,
    chk: &[u64],
    len: usize,
    mut to_us: impl FnMut(usize) -> Option<i64>,
    pad_back: i64,
    pad_fwd: i64,
) -> bool {
    let Some(zone) = zone else {
        return false;
    };
    let (mut lo, mut hi) = (i64::MAX, i64::MIN);
    for i in 0..len {
        if cal_bit(chk, i)
            && let Some(v) = to_us(i)
        {
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    if lo > hi {
        return false;
    }
    let qlo = if pad_back == 0 {
        lo
    } else if lo > i64::MIN + pad_back {
        lo - pad_back
    } else {
        i64::MIN + 1
    };
    let qhi = if pad_fwd == 0 {
        hi
    } else if hi < i64::MAX - pad_fwd {
        hi + pad_fwd
    } else {
        i64::MAX - 1
    };
    zone_cover(Some(zone), qlo, qhi);
    hi >= zone.reach - 2 * USECS_PER_DAY
}
fn cal_cover_ts(zone: Option<&mut ZoneOff>, vals: &[i64], chk: &[u64], pad_back: i64, pad_fwd: i64) -> bool {
    cal_cover_range(zone, chk, vals.len(), |i| (!cal_is_special_ts(vals[i])).then_some(vals[i]), pad_back, pad_fwd)
}
fn cal_cover_dates(zone: Option<&mut ZoneOff>, vals: &[i32], chk: &[u64]) -> bool {
    cal_cover_range(
        zone,
        chk,
        vals.len(),
        |i| {
            let v = vals[i];
            (v != i32::MIN && v != i32::MAX && (CAL_DATE_TS_FIRST..CAL_DATE_TS_END).contains(&v))
                .then(|| i64::from(v) * USECS_PER_DAY)
        },
        0,
        0,
    )
}
#[inline]
fn zone_pieces(zone: Option<&ZoneOff>) -> (&[i64], &[i64]) {
    let Some(z) = zone else { return (&[], &[]) };
    let n = z.n.max(0) as usize;
    unsafe { (crate::guard::opt_slice(z.from, n), crate::guard::opt_slice(z.off, n)) }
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
    {
        if !cal_cover_dates(zone.as_deref_mut(), &vals[..count], chk) {
            let (zf, zo) = zone_pieces(zone.as_deref());
            return sift_rs_vcal_date_to_ts(dst, vals, zf, zo, chk);
        }
        let mut first = sift_rs_vcal_date_to_ts(dst, vals, &[], &[], chk);
        if let Some(z) = zone.as_deref_mut() {
            for (i, (slot, &av)) in dst[..count].iter_mut().zip(&vals[..count]).enumerate() {
                if !cal_bit(chk, i) || cal_is_special_ts(*slot) || !(CAL_DATE_TS_FIRST..CAL_DATE_TS_END).contains(&av) {
                    continue;
                }
                let cur = *slot - zone_local_offset(Some(z), *slot);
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
            let (zf, zo) = zone_pieces(zone.as_deref());
            return sift_rs_vcal_date_trunc(
                dst.as_mut_ptr(),
                vals.as_ptr(),
                n,
                unit,
                zf.as_ptr(),
                zo.as_ptr(),
                zf.len().min(zo.len()) as i32,
                chk.as_ptr(),
            );
        }
        let mut offs = [0i64; VEC_LEN];
        let mut local_in = [0i64; VEC_LEN];
        if let Some(z) = zone.as_deref_mut() {
            for (i, &av) in vals[..count].iter().enumerate() {
                if cal_bit(chk, i) && !cal_is_special_ts(av) {
                    offs[i] = zone_offset_at(Some(z), av);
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
                let back = if unit >= SVU_DAY { zone_local_offset(Some(z), dv) } else { off_i };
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
                            *slot = if cal_bit(chk, i) && !cal_is_special_ts(v) {
                                v + zone_offset_at(Some(z), v)
                            } else {
                                v
                            };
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
                let (zf, zo) = zone_pieces(zone.as_deref());
                sift_rs_vcal_extract(
                    out.data_mut_ptr().cast(),
                    ts_s.as_ptr().cast(),
                    false,
                    n,
                    field,
                    zf.as_ptr(),
                    zo.as_ptr(),
                    zf.len().min(zo.len()) as i32,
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
pub fn sift_du64_create(cx: McxtRef<'_>, budget_bytes: u64) -> Result<PgRef<'_, CSiftDistinctU64>, SiftError> {
    let rs = sift_rs_du64_create(budget_bytes);
    unsafe {
        sift_pg_base::pg::planner::live(alloc_owned_wrapper::<CSiftDistinctU64, _>(cx.as_ptr(), rs, sift_rs_du64_drop)?)
    }
}
#[inline]
fn handle_ref<T>(h: &CSiftOwnedHandle<T>) -> Option<&T> {
    unsafe { h.rs.as_ref() }
}
#[inline]
fn handle_mut<T>(h: &mut CSiftOwnedHandle<T>) -> Option<&mut T> {
    unsafe { h.rs.as_mut() }
}
pub fn sift_du64_add(d: &mut CSiftDistinctU64, vals: &[u64]) -> u32 {
    sift_rs_du64_add(handle_mut(d), vals)
}
pub fn sift_du64_count(d: &CSiftDistinctU64) -> u64 {
    sift_rs_du64_count(handle_ref(d))
}
pub fn sift_du64_bytes(d: &CSiftDistinctU64) -> u64 {
    sift_rs_du64_bytes(handle_ref(d))
}
pub fn sift_du64_bytes_after(d: &CSiftDistinctU64, more: u32) -> u64 {
    sift_rs_du64_bytes_after(handle_ref(d), more)
}
pub fn sift_du64_each(d: &CSiftDistinctU64, mut emit: impl FnMut(u64)) {
    pg_run_void(|| unsafe {
        let mut cursor = 0u64;
        while let Some(val) = sift_rs_du64_iter_next(d.rs.as_ref(), &mut cursor) {
            c_try(|| emit(val))?;
        }
        Ok(())
    });
}
pub fn sift_du64g_create(cx: McxtRef<'_>, budget_bytes: u64) -> Result<PgRef<'_, CSiftDu64G>, SiftError> {
    let rs = sift_rs_du64g_create(budget_bytes, dist_pair_radix());
    unsafe {
        sift_pg_base::pg::planner::live(alloc_owned_wrapper::<CSiftDu64G, _>(cx.as_ptr(), rs, sift_rs_du64g_drop)?)
    }
}
pub fn sift_du64g_set_budget(d: &mut CSiftDu64G, budget_bytes: u64) {
    sift_rs_du64g_set_budget(handle_mut(d), budget_bytes);
}
pub fn sift_du64g_bytes(d: &CSiftDu64G) -> u64 {
    sift_rs_du64g_bytes(handle_ref(d))
}
pub fn sift_du64g_add_batch(d: &mut CSiftDu64G, gids: &[u32], vals: &[u64]) -> u32 {
    assert_eq!(gids.len(), vals.len());
    let stats = du_stats_ptr().cast::<sift_planner::distinct_u64::SiftDuStats>();
    unsafe {
        let Some(rs) = d.rs.as_mut() else { return 0 };
        pg_global::result_out(0, |done| {
            *done = sift_rs_du64g_add_batch(rs, gids, vals, stats.as_mut())?;
            Ok(())
        })
    }
}
fn du64g_emit_u32_u64(d: &mut CSiftDu64G, mut emit: impl FnMut(u32, u64), pairs: bool) {
    let lim = host_limit(c"dist_final_scratch", i64::from(u32::MAX)) as u64;
    let stats = du_stats_ptr().cast::<sift_planner::distinct_u64::SiftDuStats>();
    pg_run_void(|| unsafe {
        let Some(rs) = d.rs.as_mut() else { return Ok(()) };
        if pairs {
            sift_rs_du64g_pairs_prepare(rs, lim, stats.as_mut())?;
        } else {
            sift_rs_du64g_groups_prepare(rs, lim, stats.as_mut())?;
        }
        let mut cursor = 0u64;
        while let Some((gid, val)) = if pairs {
            sift_rs_du64g_pairs_next(Some(rs), &mut cursor)
        } else {
            sift_rs_du64g_groups_next(Some(rs), &mut cursor)
        } {
            c_try(|| emit(gid, val))?;
        }
        Ok(())
    });
}
pub fn sift_du64g_groups(d: &mut CSiftDu64G, emit: impl FnMut(u32, u64)) {
    du64g_emit_u32_u64(d, emit, false);
}
pub fn sift_du64g_pairs(d: &mut CSiftDu64G, emit: impl FnMut(u32, u64)) {
    du64g_emit_u32_u64(d, emit, true);
}
pub fn sift_tiered_bytes(ts: Option<&CSiftTieredSet>) -> u64 {
    ts.map_or(0, |ts| sift_rs_tiered_bytes(handle_ref(ts)))
}
pub fn sift_tiered_add_slow<'a>(
    cx: McxtRef<'a>,
    budget: u64,
    tiered: &mut Option<PgRef<'a, CSiftTieredSet>>,
    grouped: &mut Option<PgRef<'a, CSiftDu64G>>,
    acc: &mut sift_abi::acc::Acc,
    gid: u32,
    val: u64,
) -> Result<bool, SiftError> {
    unsafe {
        let tag = (acc.n as u64 & SIFT_TIER_TAG_MASK) as u32;
        let stats = du_stats_ptr().cast::<sift_planner::distinct_u64::SiftDuStats>();
        if tag != SIFT_TIER_SPILLABLE && tiered.is_none() {
            let gflat_b = grouped.map_or(0, |g| sift_du64g_bytes(&*g.as_ptr()));
            let rs = sift_rs_tiered_create(budget.saturating_sub(gflat_b));
            *tiered = PgRef::from_raw(alloc_owned_wrapper(cx.as_ptr(), rs, sift_rs_tiered_drop)?);
        }
        let ts_rs = tiered.map_or(ptr::null_mut(), |ts| (*ts.as_ptr()).rs);
        let gf_rs = grouped.map_or(ptr::null_mut(), |g| (*g.as_ptr()).rs);
        let mut rc = sift_rs_tiered_add_slow(ts_rs.as_mut(), gf_rs.as_mut(), budget, acc, gid, val, stats.as_mut());
        if rc == -1 {
            let ts_b = sift_tiered_bytes(tiered.map(|ts| &*ts.as_ptr()));
            let gb = budget.saturating_sub(ts_b);
            if gb < 2048 {
                return Ok(false);
            }
            let g = sift_du64g_create(cx, gb)?;
            *grouped = Some(g);
            rc = sift_rs_tiered_add_slow(
                ts_rs.as_mut(),
                (*g.as_ptr()).rs.as_mut(),
                budget,
                acc,
                gid,
                val,
                stats.as_mut(),
            );
        }
        Ok(rc > 0)
    }
}
pub fn sift_tiered_drain_acc(ts: Option<&mut CSiftTieredSet>, acc: &mut sift_abi::acc::Acc, mut emit: impl FnMut(u64)) {
    pg_run_void(|| unsafe {
        let mut buf = vec![0u64; SIFT_TIER2_MAX_BITS];
        let ts_rs = ts.and_then(|ts| ts.rs.as_mut());
        let n = sift_rs_tiered_drain_collect(ts_rs, acc, &mut buf) as usize;
        for &v in buf.iter().take(n) {
            c_try(|| emit(v))?;
        }
        Ok(())
    });
}
