//! Thin C-ABI FFI bridge for 3-tier adaptive per-group `COUNT(DISTINCT)`
//! (`src/agg/distinct/tiered.h`), backed by `#![forbid(unsafe_code)]`
//! `sift_planner::distinct_tiered`.

use core::ffi::c_void;

use sift_planner::distinct_tiered::{TieredAcc, TieredSetCore, tiered_finalize};
use sift_planner::distinct_u64::SiftDuStats;

use crate::agg::plan::common::c_slice_mut;
use crate::agg::plan::expr::acc_wide::SiftAggAcc;
use crate::agg::plan::group::du64_grouped::SiftRsDu64G;

/// Opaque FFI handle wrapping `TieredSetCore`.
#[derive(Debug)]
pub struct SiftRsTieredSet(TieredSetCore);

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

/// Creates a `SiftRsTieredSet`.
pub extern "C" fn sift_rs_tiered_create(budget_bytes: u64) -> *mut SiftRsTieredSet {
    Box::into_raw(Box::new(SiftRsTieredSet(TieredSetCore::new(budget_bytes))))
}

/// Drops a `SiftRsTieredSet`.
///
/// # Safety
/// `ts` must be null or returned by `sift_rs_tiered_create` and not yet dropped.
pub unsafe extern "C" fn sift_rs_tiered_drop(ts: *mut c_void) {
    if !ts.is_null() {
        // SAFETY: `ts` was allocated via `Box::into_raw`.
        unsafe { drop(Box::from_raw(ts.cast::<SiftRsTieredSet>())) };
    }
}

/// Returns resident bytes tracked by `ts` (`sift_tiered_bytes`).
///
/// # Safety
/// `ts` must be null or a valid readable `SiftRsTieredSet`.
pub unsafe extern "C" fn sift_rs_tiered_bytes(ts: *const SiftRsTieredSet) -> u64 {
    // SAFETY: caller passes valid pointer.
    unsafe { ts.as_ref() }.map_or(0, |t| t.0.bytes())
}

/// Slow-path Tier 1..3 insertion.
///
/// # Safety
/// `ts` and `acc` must be valid mutable pointers; `gflat` and `stats` may be null.
pub unsafe extern "C" fn sift_rs_tiered_add_slow(
    ts: *mut SiftRsTieredSet,
    gflat: *mut SiftRsDu64G,
    budget: u64,
    acc: *mut SiftAggAcc,
    gid: u32,
    val: u64,
    stats: *mut SiftDuStats,
) -> i32 {
    // SAFETY: caller passes valid `acc` and optional `ts`, `gflat`, `stats`.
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

/// Finalizes `acc` in place into `{n=0, v0=count, v1=0, aux=has_nan}` (`sift_tiered_finalize`).
///
/// # Safety
/// `acc` must point to a valid mutable `AggAcc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tiered_finalize(acc: *mut SiftAggAcc) {
    // SAFETY: caller passes valid mutable `AggAcc`.
    let Some(a) = (unsafe { acc.as_mut() }) else {
        return;
    };
    let mut ta = to_tiered(*a);
    tiered_finalize(&mut ta);
    *a = from_tiered(ta);
}

/// Drains Tier 0/1/2 values of `acc` into `out_buf[..out_cap]`.
///
/// # Safety
/// `acc` must be valid; `ts` must be valid when `acc` is Tier 1 or Tier 2;
/// `out_buf` must have `out_cap` writable `u64`s (at least `8192` for Tier 2).
pub unsafe extern "C" fn sift_rs_tiered_drain_collect(
    ts: *mut SiftRsTieredSet,
    acc: *mut SiftAggAcc,
    out_buf: *mut u64,
    out_cap: u32,
) -> u32 {
    // SAFETY: caller passes valid `acc`, optional `ts`, and `out_buf[..out_cap]`.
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
