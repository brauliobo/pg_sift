//! Direct C-ABI entrypoints for F2 scope cube routing, overlay, top-k, kept, and object reads
//! (replaces `src/col/f2/cube/f2a_cube_route_pg_ext.c`).

pub(crate) mod object;

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::r3_f2_pc_ffi::pg_rs_call;

use super::abi::{
    SiftEntHomeC, SiftHomeSetC, SiftKeyPlanC, SiftMonthMapAccC, SiftScopeCubeAccC, SiftScopeEditC,
    SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthBucketC, SiftScopeNewestC, SiftScopePairMapC,
    SiftScopeQueryNeedsC, SiftScopeSectionC, SiftScopeShapeC, SiftScopeSpanC, SiftScopeWriteC,
    StringInfoDataC,
};
use super::kept::{
    sift_rs_f2a_refresh_free_plans, sift_rs_f2a_refresh_kept_init, sift_rs_f2a_refresh_kept_load,
    sift_rs_f2a_refresh_kept_spool,
};
use super::overlay::{
    sift_rs_f2a_scope_overlay_classify, sift_rs_f2a_scope_overlay_key_cube,
    sift_rs_f2a_scope_overlay_slice,
};
use super::route::{
    sift_rs_f2a_ent_route_check, sift_rs_f2a_ent_route_merge, sift_rs_f2a_ent_route_write_stream,
    sift_rs_f2a_homes_init, sift_rs_f2a_homes_keep_part, sift_rs_f2a_scope_ent_route,
    sift_rs_f2a_scope_ent_route_gen, sift_rs_f2a_scope_member_keys,
    sift_rs_f2a_scope_member_keys_exact, sift_rs_f2a_scope_member_pairmap,
};
use super::route_parts::{
    sift_rs_f2a_ent_route_delta_merge, sift_rs_f2a_ent_route_union,
    sift_rs_f2a_ent_route_write_parts,
};
use super::topk::{
    sift_rs_f2a_mmap_add, sift_rs_f2a_mmap_write, sift_rs_f2a_scope_latest,
    sift_rs_f2a_scope_latest_ring, sift_rs_f2a_scope_monthmap_bucket_granules,
    sift_rs_f2a_scope_monthmap_buckets, sift_rs_f2a_scope_monthmap_granules,
    sift_rs_f2a_scope_monthmap_ngranules, sift_rs_f2a_scope_monthmap_nmonths,
    sift_rs_f2a_scope_ring_ties, sift_rs_f2a_scope_topk_get_ring,
};

use super::abi::sift_f2a_phase_visit_pairmap;

#[inline]
unsafe fn sift_f2a_route_write_init_flat(w: *mut SiftScopeWriteC, out: *mut StringInfoDataC) {
    unsafe {
        *w = crate::f2a_cube_ffi::empty_write();
        (*w).append = crate::f2a_cube_ffi::abi::f2a_cb_ptr(0);
        (*w).arg = out.cast();
        (*w).len = (*out).len as u64;
    }
}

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

/// Initializes a home-set accumulator (`sift_homes_init`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub unsafe extern "C" fn sift_homes_init(
    s: *mut SiftHomeSetC,
    mcxt: *mut HostMemCtx,
    budget: *mut c_void,
) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(|eb| sift_rs_f2a_homes_init(s, mcxt, budget, eb)) };
}

/// Marks a part generation as kept in a home set (`sift_homes_keep_part`).
///
/// # Safety
/// `s` must be valid.
pub unsafe extern "C" fn sift_homes_keep_part(s: *mut SiftHomeSetC, part_gen: u64) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(|eb| sift_rs_f2a_homes_keep_part(s, part_gen, eb)) };
}

/// Streams an entity routing section to `out` (`sift_ent_route_write_stream`).
///
/// # Safety
/// `out` and `homes` must be valid.
pub unsafe extern "C" fn sift_ent_route_write_stream(
    out: *mut SiftScopeWriteC,
    homes: *mut SiftEntHomeC,
    n: u64,
    max_part_gen: u64,
) {
    // SAFETY: delegates via `rs_void`.
    unsafe {
        rs_void(|eb| {
            sift_rs_f2a_ent_route_write_stream(out.cast::<c_void>(), homes, n, max_part_gen, eb)
        });
    }
}

/// Writes an entity routing section into a flat `StringInfo` (`sift_ent_route_write`).
///
/// # Safety
/// `out` and `homes` must be valid.
pub unsafe extern "C" fn sift_ent_route_write(
    out: *mut StringInfoDataC,
    homes: *mut SiftEntHomeC,
    n: u64,
    max_part_gen: u64,
) {
    // SAFETY: zero-init `SiftScopeWriteC`, fill flat sink, then stream.
    unsafe {
        let mut local: SiftScopeWriteC = MaybeUninit::zeroed().assume_init();
        sift_f2a_route_write_init_flat(&mut local, out);
        sift_ent_route_write_stream(&mut local, homes, n, max_part_gen);
    }
}

/// Validates an entity routing section (`sift_ent_route_check`).
///
/// # Safety
/// `s` must be valid.
pub unsafe extern "C" fn sift_ent_route_check(s: *const SiftScopeSectionC) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe { rs_out(false, |o, eb| sift_rs_f2a_ent_route_check(s, o, eb)) }
}

/// Routes an entity via scope metadata (`sift_scope_ent_route`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_ent_route(
    m: *const SiftScopeMetaC,
    entity_id: i64,
    homes: *mut i64,
    max: u32,
    nhomes: *mut u32,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_ent_route(m.cast(), entity_id, homes, max, nhomes, o, eb)
        })
    }
}

/// Reads scope keys owning `member` (`sift_scope_member_keys`).
///
/// # Safety
/// `m` and `keys` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_member_keys(
    m: *const SiftScopeMetaC,
    member: i64,
    keys: *mut i64,
    max: u32,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_member_keys(m.cast(), member, keys, max, o, eb)
        })
    }
}

/// Returns whether member-keys routing is exact (`sift_scope_member_keys_exact`).
///
/// # Safety
/// `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_member_keys_exact(m: *const SiftScopeMetaC) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(false, |o, eb| {
            sift_rs_f2a_scope_member_keys_exact(m.cast(), o, eb)
        })
    }
}

/// Reads max part generation of entity route section (`sift_scope_ent_route_gen`).
///
/// # Safety
/// `m` and `max_part_gen` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_ent_route_gen(
    m: *const SiftScopeMetaC,
    max_part_gen: *mut u64,
) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(false, |o, eb| {
            sift_rs_f2a_scope_ent_route_gen(m.cast(), max_part_gen, o, eb)
        })
    }
}

/// Builds a member pairmap from scope metadata (`sift_scope_member_pairmap`).
///
/// # Safety
/// `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_member_pairmap(
    m: *const SiftScopeMetaC,
) -> *mut SiftScopePairMapC {
    // SAFETY: telemetry visit counter + delegates via `rs_out`.
    unsafe {
        sift_f2a_phase_visit_pairmap();
        rs_out(ptr::null_mut(), |o, eb| {
            sift_rs_f2a_scope_member_pairmap(m.cast(), o, eb)
        })
    }
}

/// Merges two entity route sections into `out` (`sift_ent_route_merge`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub unsafe extern "C" fn sift_ent_route_merge(
    a: *const SiftScopeSectionC,
    b: *const SiftScopeSectionC,
    max_part_gen: u64,
    out: *mut StringInfoDataC,
) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(|eb| sift_rs_f2a_ent_route_merge(a, b, max_part_gen, out.cast(), eb)) };
}

/// Delta-merges entity route sections (`sift_ent_route_delta_merge`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub unsafe extern "C" fn sift_ent_route_delta_merge(
    out: *mut SiftScopeWriteC,
    old_sec: *const SiftScopeSectionC,
    new_sec: *const SiftScopeSectionC,
    retired_gens: *const u64,
    nretired: u32,
    max_part_gen: u64,
) {
    // SAFETY: delegates via `rs_void`.
    unsafe {
        rs_void(|eb| {
            sift_rs_f2a_ent_route_delta_merge(
                out.cast(),
                old_sec,
                new_sec,
                retired_gens,
                nretired,
                max_part_gen,
                eb,
            )
        });
    }
}

/// Unions entity route sections (`sift_ent_route_union`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub unsafe extern "C" fn sift_ent_route_union(
    out: *mut SiftScopeWriteC,
    secs: *const SiftScopeSectionC,
    nsecs: u32,
    max_part_gen: u64,
) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(|eb| sift_rs_f2a_ent_route_union(out.cast(), secs, nsecs, max_part_gen, eb)) };
}

/// Writes entity route parts (`sift_ent_route_write_parts`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub unsafe extern "C" fn sift_ent_route_write_parts(
    out: *mut SiftScopeWriteC,
    parts: *const SiftScopeSectionC,
    max_part_gen: u64,
) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(|eb| sift_rs_f2a_ent_route_write_parts(out.cast(), parts, max_part_gen, eb)) };
}

/// Classifies overlay edits for a scope key (`sift_scope_overlay_classify`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_overlay_classify(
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

/// Applies overlay edits to a key cube (`sift_scope_overlay_key_cube`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_overlay_key_cube(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    shape: SiftScopeShapeC,
    q: *const SiftScopeQueryNeedsC,
    e: *const c_void,
    ed: *const SiftScopeEditC,
    out: *mut SiftScopeCubeAccC,
    exact: *mut bool,
) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(false, |o, eb| {
            sift_rs_f2a_scope_overlay_key_cube(m.cast(), r, shape, q, e, ed, out, exact, o, eb)
        })
    }
}

/// Computes an overlay slice cube (`sift_scope_overlay_slice`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_overlay_slice(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    key: i64,
    q: *const SiftScopeQueryNeedsC,
    e: *const c_void,
    changed: *const i64,
    nchanged: u32,
    span: SiftScopeSpanC,
    acc: *mut SiftScopeCubeAccC,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_overlay_slice(
                m.cast(),
                r,
                key,
                q,
                e,
                changed,
                nchanged,
                span,
                acc,
                o,
                eb,
            )
        })
    }
}

/// Reads top-k entries for `ring` (`sift_scope_topk_get_ring`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_topk_get_ring(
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

/// Reads top-k entries for ring 0 (`sift_scope_topk_get`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_topk_get(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    out: *mut SiftScopeNewestC,
) -> u32 {
    // SAFETY: delegates to `sift_scope_topk_get_ring`.
    unsafe { sift_scope_topk_get_ring(m, r, 0, out) }
}

/// Adds a month/ordinal pair to a monthmap accumulator (`sift_mmap_add`).
///
/// # Safety
/// `a` must be valid.
pub unsafe extern "C" fn sift_mmap_add(a: *mut SiftMonthMapAccC, month_id: i32, ordinal: u32) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(|eb| sift_rs_f2a_mmap_add(a, month_id, ordinal, eb)) };
}

/// Serializes a monthmap accumulator into `out` (`sift_mmap_write`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub unsafe extern "C" fn sift_mmap_write(
    a: *mut SiftMonthMapAccC,
    ngranules: u32,
    remap: *const SiftScopeSectionC,
    out: *mut StringInfoDataC,
) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(|eb| sift_rs_f2a_mmap_write(a, ngranules, remap, out.cast(), eb)) };
}

/// Returns number of months in monthmap (`sift_scope_monthmap_nmonths`).
///
/// # Safety
/// `m` and `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_monthmap_nmonths(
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

/// Returns number of granules in monthmap (`sift_scope_monthmap_ngranules`).
///
/// # Safety
/// `m` and `r` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_monthmap_ngranules(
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

/// Reads monthmap buckets (`sift_scope_monthmap_buckets`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_monthmap_buckets(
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

/// Reads granules for one monthmap bucket (`sift_scope_monthmap_bucket_granules`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_monthmap_bucket_granules(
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

/// Reads granules for a month (`sift_scope_monthmap_granules`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub unsafe extern "C" fn sift_scope_monthmap_granules(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    month: i32,
    out: *mut u32,
    max: u32,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_monthmap_granules(m.cast(), r, month, out, max, o, eb)
        })
    }
}

/// Reads latest top-k rows (`sift_scope_latest`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_latest(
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

/// Reads latest top-k rows from a specific ring (`sift_scope_latest_ring`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_latest_ring(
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

/// Collects ties at a ring cutoff value (`sift_scope_ring_ties`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_ring_ties(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    ring: u32,
    value: i64,
    e: *const c_void,
    out: *mut *mut SiftScopeNewestC,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(0u32, |o, eb| {
            sift_rs_f2a_scope_ring_ties(m.cast(), r, ring, value, e, out, o, eb)
        })
    }
}

/// Initializes refresh kept-plans state (`sift_refresh_kept_init`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub unsafe extern "C" fn sift_refresh_kept_init(job: *mut c_void, spec: *const c_void) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(|eb| sift_rs_f2a_refresh_kept_init(job, spec, eb)) };
}

/// Spools a kept key plan during refresh (`sift_refresh_kept_spool`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub unsafe extern "C" fn sift_refresh_kept_spool(job: *mut c_void, p: *mut SiftKeyPlanC) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(|eb| sift_rs_f2a_refresh_kept_spool(job, p, eb)) };
}

/// Loads a kept key plan during refresh (`sift_refresh_kept_load`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub unsafe extern "C" fn sift_refresh_kept_load(job: *const c_void, p: *mut SiftKeyPlanC) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(|eb| sift_rs_f2a_refresh_kept_load(job, p, eb)) };
}

/// Frees refresh key plans (`sift_refresh_free_plans`).
///
/// # Safety
/// `job` must be valid.
pub unsafe extern "C" fn sift_refresh_free_plans(job: *mut c_void) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(|eb| sift_rs_f2a_refresh_free_plans(job, eb)) };
}
