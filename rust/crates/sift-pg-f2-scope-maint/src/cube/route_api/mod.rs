use sift_pg_base::pg::frame::global as pg_global;
pub mod object;
use super::abi::sift_f2a_phase_visit_pairmap;
use super::abi::{
    SiftScopeEditC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthBucketC, SiftScopeNewestC, SiftScopePairMapC,
};
use super::overlay::sift_rs_f2a_scope_overlay_classify;
use super::route::{sift_rs_f2a_scope_member_keys_exact, sift_rs_f2a_scope_member_pairmap};
use super::topk::{
    sift_rs_f2a_scope_latest, sift_rs_f2a_scope_latest_ring, sift_rs_f2a_scope_monthmap_bucket_granules,
    sift_rs_f2a_scope_monthmap_buckets, sift_rs_f2a_scope_monthmap_ngranules, sift_rs_f2a_scope_monthmap_nmonths,
    sift_rs_f2a_scope_topk_get_ring,
};
use crate::scope::store::entity::ScopeEntity;
use core::ptr;
#[inline]
pub(crate) unsafe fn rs_void(f: impl FnOnce() -> Result<(), sift_host::SiftError>) {
    unsafe { pg_global::result(f) };
}
#[inline]
pub(crate) unsafe fn rs_ret<T>(f: impl FnOnce() -> Result<T, sift_host::SiftError>) -> T {
    let mut out = None;
    unsafe { rs_void(|| f().map(|v| out = Some(v))) };
    unsafe { out.unwrap_unchecked() }
}
#[inline]
pub(super) unsafe fn rs_out<T: Copy>(init: T, f: impl FnOnce(&mut T) -> Result<(), sift_host::SiftError>) -> T {
    let mut out = init;
    unsafe { rs_void(|| f(&mut out)) };
    out
}
pub(crate) unsafe fn sift_scope_member_keys_exact(m: &SiftScopeMetaC) -> bool {
    unsafe { rs_out(false, |o| sift_rs_f2a_scope_member_keys_exact(m, &mut *o)) }
}
pub(crate) unsafe fn sift_scope_member_pairmap(m: &SiftScopeMetaC) -> *mut SiftScopePairMapC {
    unsafe {
        sift_f2a_phase_visit_pairmap();
        rs_out(ptr::null_mut(), |o| sift_rs_f2a_scope_member_pairmap(m, &mut *o))
    }
}
pub(crate) unsafe fn sift_scope_overlay_classify(
    m: &SiftScopeMetaC,
    r: Option<&SiftScopeL2RootC>,
    key: i64,
    e: ScopeEntity<'_>,
    changed: *const i64,
    kept: *const bool,
    n: u32,
    out: &mut SiftScopeEditC,
) {
    unsafe {
        rs_void(|| sift_rs_f2a_scope_overlay_classify(m, r, key, e, changed, kept, n, out));
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_topk_get_ring(
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    ring: u32,
    out: &mut [SiftScopeNewestC],
) -> u32 {
    unsafe { rs_out(0u32, |o| sift_rs_f2a_scope_topk_get_ring(m, r, ring, out.as_mut_ptr(), &mut *o)) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_topk_get(
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    out: &mut [SiftScopeNewestC],
) -> u32 {
    unsafe { sift_scope_topk_get_ring(m, r, 0, out) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_monthmap_nmonths(m: &SiftScopeMetaC, r: &SiftScopeL2RootC) -> u32 {
    unsafe { rs_out(0u32, |o| sift_rs_f2a_scope_monthmap_nmonths(m, r, &mut *o)) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_monthmap_ngranules(m: &SiftScopeMetaC, r: &SiftScopeL2RootC) -> u32 {
    unsafe { rs_out(0u32, |o| sift_rs_f2a_scope_monthmap_ngranules(m, r, &mut *o)) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_monthmap_buckets(
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    out: &mut [SiftScopeMonthBucketC],
    max: u32,
) -> u32 {
    unsafe { rs_out(0u32, |o| sift_rs_f2a_scope_monthmap_buckets(m, r, out, max, &mut *o)) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_monthmap_bucket_granules(
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    b: &SiftScopeMonthBucketC,
    out: &mut [u32],
    max: u32,
) -> u32 {
    unsafe { rs_out(0u32, |o| sift_rs_f2a_scope_monthmap_bucket_granules(m, r, b, &mut out[..max as usize], &mut *o)) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_latest(
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    n: u32,
    filtered: bool,
    e: ScopeEntity<'_>,
    out: *mut SiftScopeNewestC,
    from_ring: &mut u32,
) -> u32 {
    unsafe { rs_out(0u32, |o| sift_rs_f2a_scope_latest(m, r, n, filtered, e, out, from_ring, &mut *o)) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_latest_ring(
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    ring: u32,
    n: u32,
    filtered: bool,
    e: ScopeEntity<'_>,
    out: &mut [SiftScopeNewestC],
    from_ring: &mut u32,
    tie_at_cut: *mut bool,
) -> u32 {
    unsafe {
        rs_out(0u32, |o| sift_rs_f2a_scope_latest_ring(m, r, ring, n, filtered, e, out, from_ring, tie_at_cut, &mut *o))
    }
}
