use crate::plan::common::c_slice_mut;
use crate::plan::expr::acc_wide::SiftAggAcc;
use crate::plan::group::du64_grouped::SiftRsDu64G;
use core::ffi::c_void;
pub use sift_pg_agg_exec::shared::plan::dist_tiered::SiftRsTieredSet;
use sift_planner::distinct_tiered::{TieredAcc, TieredSetCore, tiered_finalize};
use sift_planner::distinct_u64::SiftDuStats;
#[inline]
const fn to_tiered(a: SiftAggAcc) -> TieredAcc {
    TieredAcc {
        n: a.n,
        v0: a.v0,
        v1: a.v1,
        aux: a.aux,
    }
}
#[inline]
const fn from_tiered(a: TieredAcc) -> SiftAggAcc {
    SiftAggAcc {
        n: a.n,
        v0: a.v0,
        v1: a.v1,
        aux: a.aux,
    }
}
pub extern "C" fn sift_rs_tiered_create(budget_bytes: u64) -> *mut SiftRsTieredSet {
    Box::into_raw(Box::new(SiftRsTieredSet(TieredSetCore::new(budget_bytes))))
}
pub unsafe extern "C" fn sift_rs_tiered_drop(ts: *mut c_void) {
    if !ts.is_null() {
        unsafe { drop(Box::from_raw(ts.cast::<SiftRsTieredSet>())) };
    }
}
pub unsafe extern "C" fn sift_rs_tiered_bytes(ts: *const SiftRsTieredSet) -> u64 {
    unsafe { ts.as_ref() }.map_or(0, |t| t.0.bytes())
}
pub unsafe extern "C" fn sift_rs_tiered_add_slow(
    ts: *mut SiftRsTieredSet,
    gflat: *mut SiftRsDu64G,
    budget: u64,
    acc: *mut SiftAggAcc,
    gid: u32,
    val: u64,
    stats: *mut SiftDuStats,
) -> i32 {
    let (Some(a), ts_opt, gflat_opt, stats_opt) =
        (unsafe { (acc.as_mut(), ts.as_mut(), gflat.as_mut(), stats.as_mut()) })
    else {
        return 0;
    };
    let mut ta = to_tiered(*a);
    let rc = TieredSetCore::add_slow_tier(
        ts_opt.map(|t| &mut t.0),
        gflat_opt.map(|d| &mut d.0),
        budget,
        &mut ta,
        gid,
        val,
        stats_opt,
    );
    *a = from_tiered(ta);
    rc
}
pub unsafe extern "C" fn sift_tiered_finalize(acc: *mut SiftAggAcc) {
    let Some(a) = (unsafe { acc.as_mut() }) else {
        return;
    };
    let mut ta = to_tiered(*a);
    tiered_finalize(&mut ta);
    *a = from_tiered(ta);
}
pub unsafe extern "C" fn sift_rs_tiered_drain_collect(
    ts: *mut SiftRsTieredSet,
    acc: *mut SiftAggAcc,
    out_buf: *mut u64,
    out_cap: u32,
) -> u32 {
    let (Some(a), ts_opt, out) = (unsafe {
        (
            acc.as_mut(),
            ts.as_mut(),
            c_slice_mut(out_buf, out_cap as usize),
        )
    }) else {
        return 0;
    };
    let mut ta = to_tiered(*a);
    let n = TieredSetCore::drain_collect(ts_opt.map(|t| &mut t.0), &mut ta, out);
    *a = from_tiered(ta);
    n
}
