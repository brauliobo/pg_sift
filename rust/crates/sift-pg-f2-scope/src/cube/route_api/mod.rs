use sift_pg_base::pg::frame::global as pg_global;
pub mod object;
use super::abi::sift_f2a_phase_visit_pairmap;
use super::abi::{
    SiftScopeEditC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthBucketC, SiftScopeNewestC,
    SiftScopePairMapC,
};
use super::overlay::{SiftRsF2aScopeOverlayClassifyArgs, sift_rs_f2a_scope_overlay_classify};
use super::route::{sift_rs_f2a_scope_member_keys_exact, sift_rs_f2a_scope_member_pairmap};
use super::topk::{
    SiftRsF2aScopeLatestArgs, SiftRsF2aScopeLatestRingArgs, sift_rs_f2a_scope_latest,
    sift_rs_f2a_scope_latest_ring, sift_rs_f2a_scope_monthmap_bucket_granules,
    sift_rs_f2a_scope_monthmap_buckets, sift_rs_f2a_scope_monthmap_ngranules,
    sift_rs_f2a_scope_monthmap_nmonths, sift_rs_f2a_scope_topk_get_ring,
};
use core::ptr;
use sift_abi::{HostScopeEntity, SiftErrBuf, SiftStatus};
#[inline]
pub(super) unsafe fn rs_void(f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) {
    unsafe { pg_global::call(f) };
}
#[inline]
pub(super) unsafe fn rs_out<T: Copy>(
    init: T,
    f: impl FnOnce(*mut T, &mut SiftErrBuf) -> SiftStatus,
) -> T {
    let mut out = init;
    unsafe { pg_global::call(|eb| f(&mut out, eb)) };
    out
}
pub(crate) unsafe fn sift_scope_member_keys_exact(m: *const SiftScopeMetaC) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            sift_rs_f2a_scope_member_keys_exact(m.cast(), o, eb)
        })
    }
}
pub(crate) unsafe fn sift_scope_member_pairmap(m: *const SiftScopeMetaC) -> *mut SiftScopePairMapC {
    unsafe {
        sift_f2a_phase_visit_pairmap();
        rs_out(ptr::null_mut(), |o, eb| {
            sift_rs_f2a_scope_member_pairmap(m.cast(), o, eb)
        })
    }
}
pub(crate) struct SiftScopeOverlayClassifyArgs<'a0> {
    pub(crate) m: *const SiftScopeMetaC,
    pub(crate) r: *const SiftScopeL2RootC,
    pub(crate) key: i64,
    pub(crate) e: *const HostScopeEntity,
    pub(crate) changed: *const i64,
    pub(crate) kept: *const bool,
    pub(crate) n: u32,
    pub(crate) out: &'a0 mut SiftScopeEditC,
}
pub(crate) unsafe fn sift_scope_overlay_classify(
    SiftScopeOverlayClassifyArgs {
        m,
        r,
        key,
        e,
        changed,
        kept,
        n,
        out,
    }: SiftScopeOverlayClassifyArgs<'_>,
) {
    unsafe {
        rs_void(|eb| {
            sift_rs_f2a_scope_overlay_classify(SiftRsF2aScopeOverlayClassifyArgs {
                m,
                r,
                key,
                e,
                changed,
                kept,
                n,
                out,
                err: eb,
            })
        });
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_topk_get_ring(
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    ring: u32,
    out: *mut SiftScopeNewestC,
) -> u32 {
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_topk_get_ring(m, r, ring, out, o, eb)
        })
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_topk_get(
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    out: *mut SiftScopeNewestC,
) -> u32 {
    unsafe { sift_scope_topk_get_ring(m, r, 0, out) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_monthmap_nmonths(
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
) -> u32 {
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_monthmap_nmonths(m, r, o, eb)
        })
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_monthmap_ngranules(
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
) -> u32 {
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_monthmap_ngranules(m, r, o, eb)
        })
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_monthmap_buckets(
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    out: *mut SiftScopeMonthBucketC,
    max: u32,
) -> u32 {
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_monthmap_buckets(m, r, out, max, o, eb)
        })
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_monthmap_bucket_granules(
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    b: &SiftScopeMonthBucketC,
    out: *mut u32,
    max: u32,
) -> u32 {
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_monthmap_bucket_granules(m, r, b, out, max, o, eb)
        })
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_latest(
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    n: u32,
    filtered: bool,
    e: *const HostScopeEntity,
    out: *mut SiftScopeNewestC,
    from_ring: &mut u32,
) -> u32 {
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_latest(SiftRsF2aScopeLatestArgs {
                m,
                r,
                n,
                filtered,
                e,
                out,
                from_ring,
                got_out: o,
                err: eb,
            })
        })
    }
}
pub(crate) struct SiftScopeLatestRingArgs<'a0, 'a1> {
    pub(crate) m: *const SiftScopeMetaC,
    pub(crate) r: &'a0 SiftScopeL2RootC,
    pub(crate) ring: u32,
    pub(crate) n: u32,
    pub(crate) filtered: bool,
    pub(crate) e: *const HostScopeEntity,
    pub(crate) out: *mut SiftScopeNewestC,
    pub(crate) from_ring: &'a1 mut u32,
    pub(crate) tie_at_cut: *mut bool,
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_latest_ring(
    SiftScopeLatestRingArgs {
        m,
        r,
        ring,
        n,
        filtered,
        e,
        out,
        from_ring,
        tie_at_cut,
    }: SiftScopeLatestRingArgs<'_, '_>,
) -> u32 {
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_latest_ring(SiftRsF2aScopeLatestRingArgs {
                m,
                r,
                ring,
                n,
                filtered,
                e,
                out,
                from_ring,
                tie_at_cut,
                got_out: o,
                err: eb,
            })
        })
    }
}
