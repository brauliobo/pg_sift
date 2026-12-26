//! Direct C-ABI entrypoints for F2 scope cube routing, overlay, top-k, kept, and object reads
//! (replaces `src/col/f2/cube/f2a_cube_route_pg_ext.c`).

pub(crate) mod object;

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::storage::common::pg_rs_call;

use super::abi::{
    SiftScopeEditC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthBucketC, SiftScopeNewestC,
    SiftScopePairMapC,
};
use super::overlay::sift_rs_f2a_scope_overlay_classify;
use super::route::{sift_rs_f2a_scope_member_keys_exact, sift_rs_f2a_scope_member_pairmap};
use super::topk::{
    sift_rs_f2a_scope_latest, sift_rs_f2a_scope_latest_ring,
    sift_rs_f2a_scope_monthmap_bucket_granules, sift_rs_f2a_scope_monthmap_buckets,
    sift_rs_f2a_scope_monthmap_ngranules, sift_rs_f2a_scope_monthmap_nmonths,
    sift_rs_f2a_scope_topk_get_ring,
};

use super::abi::sift_f2a_phase_visit_pairmap;

#[inline]
pub(super) unsafe fn rs_void(f: impl FnOnce(*mut SiftErrBuf) -> SiftStatus) {
    // SAFETY: invokes Rust FFI via `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), f) };
}

#[inline]
pub(super) unsafe fn rs_out<T: Copy>(
    init: T,
    f: impl FnOnce(*mut T, *mut SiftErrBuf) -> SiftStatus,
) -> T {
    let mut out = init;
    // SAFETY: invokes Rust FFI via `pg_rs_call` writing into stack `out`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| f(&mut out, eb)) };
    out
}

/// Returns whether member-keys routing is exact (`sift_scope_member_keys_exact`).
///
/// # Safety
/// `m` must be valid.
pub(crate) unsafe extern "C" fn sift_scope_member_keys_exact(m: *const SiftScopeMetaC) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(false, |o, eb| {
            sift_rs_f2a_scope_member_keys_exact(m.cast(), o, eb)
        })
    }
}

/// Builds a member pairmap from scope metadata (`sift_scope_member_pairmap`).
///
/// # Safety
/// `m` must be valid.
pub(crate) unsafe fn sift_scope_member_pairmap(m: *const SiftScopeMetaC) -> *mut SiftScopePairMapC {
    // SAFETY: telemetry visit counter + delegates via `rs_out`.
    unsafe {
        sift_f2a_phase_visit_pairmap();
        rs_out(ptr::null_mut(), |o, eb| {
            sift_rs_f2a_scope_member_pairmap(m.cast(), o, eb)
        })
    }
}

/// Classifies overlay edits for a scope key (`sift_scope_overlay_classify`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_scope_overlay_classify(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    key: i64,
    e: *const c_void,
    changed: *const i64,
    kept: *const bool,
    n: u32,
    out: *mut SiftScopeEditC,
) {
    // SAFETY: delegates via `rs_void`.
    unsafe {
        rs_void(|eb| {
            sift_rs_f2a_scope_overlay_classify(m.cast(), r, key, e, changed, kept, n, out, eb)
        });
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Reads top-k entries for `ring` (`sift_scope_topk_get_ring`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_topk_get_ring(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    ring: u32,
    out: *mut SiftScopeNewestC,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_topk_get_ring(m.cast(), r, ring, out, o, eb)
        })
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Reads top-k entries for ring 0 (`sift_scope_topk_get`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_topk_get(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    out: *mut SiftScopeNewestC,
) -> u32 {
    // SAFETY: delegates to `sift_scope_topk_get_ring`.
    unsafe { sift_scope_topk_get_ring(m, r, 0, out) }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Returns number of months in monthmap (`sift_scope_monthmap_nmonths`).
///
/// # Safety
/// `m` and `r` must be valid.
pub(crate) unsafe extern "C" fn sift_scope_monthmap_nmonths(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_monthmap_nmonths(m.cast(), r, o, eb)
        })
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Returns number of granules in monthmap (`sift_scope_monthmap_ngranules`).
///
/// # Safety
/// `m` and `r` must be valid.
pub(crate) unsafe extern "C" fn sift_scope_monthmap_ngranules(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_monthmap_ngranules(m.cast(), r, o, eb)
        })
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Reads monthmap buckets (`sift_scope_monthmap_buckets`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_monthmap_buckets(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    out: *mut SiftScopeMonthBucketC,
    max: u32,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_monthmap_buckets(m.cast(), r, out, max, o, eb)
        })
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Reads granules for one monthmap bucket (`sift_scope_monthmap_bucket_granules`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe extern "C" fn sift_scope_monthmap_bucket_granules(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    b: *const SiftScopeMonthBucketC,
    out: *mut u32,
    max: u32,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_monthmap_bucket_granules(m.cast(), r, b, out, max, o, eb)
        })
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Reads latest top-k rows (`sift_scope_latest`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_scope_latest(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    n: u32,
    filtered: bool,
    e: *const c_void,
    out: *mut SiftScopeNewestC,
    from_ring: *mut u32,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_latest(m.cast(), r, n, filtered, e, out, from_ring, o, eb)
        })
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Reads latest top-k rows from a specific ring (`sift_scope_latest_ring`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_scope_latest_ring(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    ring: u32,
    n: u32,
    filtered: bool,
    e: *const c_void,
    out: *mut SiftScopeNewestC,
    from_ring: *mut u32,
    tie_at_cut: *mut bool,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_latest_ring(
                m.cast(),
                r,
                ring,
                n,
                filtered,
                e,
                out,
                from_ring,
                tie_at_cut,
                o,
                eb,
            )
        })
    }
}
