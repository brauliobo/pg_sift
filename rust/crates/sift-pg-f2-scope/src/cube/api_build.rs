//! Direct C-ABI entrypoints for external F2 scope/agg callers of `f2a_cube_ffi`.

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, HostScopeBuildStats};

use super::abi::*;
use super::route_api::{rs_out, rs_void};

unsafe extern "C" fn merge_keys_serial_tr(
    job: *const SiftScopeMergeJobC,
    sb: *const u32,
    wide: bool,
    st: *mut c_void,
    rcx: *mut HostMemCtx,
    _arg: *mut c_void,
) {
    // SAFETY: delegates via `rs_void` to `merge::sift_rs_f2a_merge_keys_serial`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::merge::sift_rs_f2a_merge_keys_serial(job, sb, wide, st.cast(), rcx, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_scope_merge`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_merge(job: *const SiftScopeMergeJobC, out: *mut StringInfoDataC) {
    // SAFETY: delegates via `rs_void` to `merge::sift_rs_f2a_scope_merge_with`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::merge::sift_rs_f2a_scope_merge_with(
                job,
                out,
                merge_keys_serial_tr as *const c_void,
                ptr::null(),
                ptr::null_mut(),
                eb,
            )
        });
    }
}

/// Direct C-ABI entrypoint `sift_scope_build_seed_strs`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_build_seed_strs(
    b: *mut crate::cube::abi::RustScopeBuild,
    strs: *const *const c_char,
    lens: *const u32,
    n: u32,
) {
    // SAFETY: delegates via `rs_void` to `build::sift_rs_f2a_scope_build_seed_strs`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::build::sift_rs_f2a_scope_build_seed_strs(b, strs, lens, n, eb)
        })
    };
}

pub(crate) use crate::f2::cube::build::sift_rs_f2a_scope_build_set_list_cube as sift_scope_build_set_list_cube;

/// Direct C-ABI entrypoint `sift_scope_build_try_preagg_part`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_build_try_preagg_part(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    base_gidx: u32,
    ngranules: u32,
) -> bool {
    // SAFETY: delegates via `rs_out` to `build_preagg::sift_rs_f2a_scope_build_try_preagg_part`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::build_preagg::sift_rs_f2a_scope_build_try_preagg_part(
                b, src, base_gidx, ngranules, o, eb,
            )
        })
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Direct C-ABI entrypoint `sift_scope_cube_live`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_cube_live(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    e: *const sift_abi::HostScopeEntity,
    out: *mut SiftScopeCubeAccC,
    st_in: *mut SiftScopeDeltaStatsC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `delta::patch::sift_rs_f2a_scope_cube_live`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::delta::patch::sift_rs_f2a_scope_cube_live(
                m, r, q, e, out, st_in, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_dirty_rows`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_dirty_rows(
    old: *const SiftScopeMetaC,
    pm: *mut SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    held: *const SiftScopeRowHitC,
    nh: u32,
    whole: bool,
    out: *mut *mut SiftScopeDirtyC,
) -> u32 {
    // SAFETY: delegates via `rs_out` to `dirty::sift_rs_f2a_scope_dirty_rows`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2::cube::dirty::sift_rs_f2a_scope_dirty_rows(
                old, pm, members, nm, held, nh, whole, out, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_entity_month_cube`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_entity_month_cube(
    m: *const SiftScopeMetaC,
    entity_id: i64,
    month_lo: i32,
    month_hi: i32,
    include_live: bool,
    include_excl: bool,
    _shape: SiftScopeShapeC,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `ent_month_read::cursor::sift_rs_f2a_scope_entity_month_cube`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::ent_month_read::cursor::sift_rs_f2a_scope_entity_month_cube(
                m,
                entity_id,
                month_lo,
                month_hi,
                include_live,
                include_excl,
                _shape,
                out,
                o,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_inline_pool_cap`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_inline_pool_cap(maint_eighth: u64) -> u64 {
    // SAFETY: delegates directly to `build_run::sift_rs_f2a_scope_inline_pool_cap`.
    crate::f2::cube::build_run::sift_rs_f2a_scope_inline_pool_cap(maint_eighth)
}

/// Direct C-ABI entrypoint `sift_scope_member_iter_open`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_member_iter_open(m: *const SiftScopeMetaC) -> *mut SiftPairIterC {
    // SAFETY: delegates via `rs_out` to `pair_ckpt::view::sift_rs_f2a_scope_member_iter_open`.
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::f2::cube::pair_ckpt::view::sift_rs_f2a_scope_member_iter_open(m, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_par_merge_finish`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_par_merge_finish(
    job: *const SiftScopeMergeJobC,
    plan: *mut SiftScopeParMergePlanC,
    fs: *mut c_void,
    prefix: *const c_char,
    shm: *mut c_char,
) {
    // SAFETY: delegates via `rs_void` to `merge_par::finish::sift_rs_f2a_scope_par_merge_finish`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::merge_par::finish::sift_rs_f2a_scope_par_merge_finish(
                job, plan, fs, prefix, shm, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_par_merge_plan`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_par_merge_plan(
    job: *const SiftScopeMergeJobC,
    np: i32,
    plan: *mut SiftScopeParMergePlanC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `merge_par::sift_rs_f2a_scope_par_merge_plan`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::merge_par::sift_rs_f2a_scope_par_merge_plan(job, np, plan, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_par_merge_worker`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_par_merge_worker(
    job: *const SiftScopeMergeJobC,
    plan: *mut SiftScopeParMergePlanC,
    fs: *mut sift_abi::PgSharedFileSet,
    prefix: *const c_char,
    shm: *mut c_char,
) {
    // SAFETY: delegates via `rs_void` to `merge_par::sift_rs_f2a_scope_par_merge_worker`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::merge_par::sift_rs_f2a_scope_par_merge_worker(
                job, plan, fs, prefix, shm, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_refresh_combined`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_refresh_combined(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    dirty: *const SiftScopeDirtyC,
    ndirty: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut StringInfoDataC,
    stats: *mut HostScopeBuildStats,
) {
    // SAFETY: delegates via `rs_void` to `refresh::combined::sift_rs_f2a_scope_refresh_combined`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::refresh::combined::sift_rs_f2a_scope_refresh_combined(
                old, spec, pm, swap, dirty, ndirty, src, out, stats, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_refresh_dirty`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_refresh_dirty(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    dirty: *const SiftScopeDirtyC,
    ndirty: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut StringInfoDataC,
    stats: *mut HostScopeBuildStats,
) {
    // SAFETY: delegates via `rs_void` to `refresh::dirty::sift_rs_f2a_scope_refresh_dirty`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::refresh::dirty::sift_rs_f2a_scope_refresh_dirty(
                old, spec, pm, dirty, ndirty, src, out, stats, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_refresh_parts`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_refresh_parts(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut StringInfoDataC,
    stats: *mut HostScopeBuildStats,
) {
    // SAFETY: delegates via `rs_void` to `refresh::combined::sift_rs_f2a_scope_refresh_parts`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::refresh::combined::sift_rs_f2a_scope_refresh_parts(
                old, spec, pm, swap, src, out, stats, eb,
            )
        })
    };
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Direct C-ABI entrypoint `sift_scope_ring_excl_mask`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_ring_excl_mask(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: *const c_void,
    ring: u32,
) -> u64 {
    // SAFETY: delegates via `rs_out` to `object_excl::sift_rs_f2a_scope_ring_excl_mask`.
    unsafe {
        rs_out(0u64, |o, eb| {
            crate::f2::cube::object_excl::sift_rs_f2a_scope_ring_excl_mask(m, r, ring, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_rmask_build`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_rmask_build(
    m: *const crate::cube::abi::SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    changed: *const i64,
    nchanged: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    span: *const SiftScopeSpanC,
    out: *mut SiftScopeReadMaskC,
) {
    // SAFETY: delegates via `rs_void` to `mask::sift_rs_f2a_scope_rmask_build`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::mask::sift_rs_f2a_scope_rmask_build(
                m, keys, nkeys, changed, nchanged, src, span, out, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_rmask_members`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub unsafe fn sift_scope_rmask_members(
    m: *const crate::cube::abi::SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    members: *const i64,
    nmembers: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut SiftScopeReadMaskC,
) {
    // SAFETY: delegates via `rs_void` to `mask::sift_rs_f2a_scope_rmask_members`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::mask::sift_rs_f2a_scope_rmask_members(
                m, keys, nkeys, members, nmembers, src, out, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_stream_range`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_stream_range(
    out: *mut SiftScopeWriteC,
    section: *const SiftScopeSectionC,
    off: u64,
    len: u64,
) {
    // SAFETY: delegates via `rs_void` to `emit::sections::sift_rs_f2a_scope_stream_range`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::emit::sections::sift_rs_f2a_scope_stream_range(
                out, section, off, len, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_write_flat`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_write_flat(arg: *mut c_void, bytes: *const c_void, n: u64) {
    // SAFETY: delegates via `rs_void` to `emit::sift_rs_f2a_scope_write_flat`.
    unsafe { rs_void(|eb| crate::f2::cube::emit::sift_rs_f2a_scope_write_flat(arg, bytes, n, eb)) };
}

/// Direct C-ABI entrypoint `sift_scpool_borrow`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe extern "C" fn sift_scpool_borrow(
    arg: *mut c_void,
    s: *const SiftScopeSectionC,
    off: u64,
    len: u64,
) -> bool {
    // SAFETY: delegates via `rs_out` to `pool::sift_rs_f2a_scpool_borrow`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::pool::sift_rs_f2a_scpool_borrow(arg, s, off, len, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scpool_copy_blocks`.
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scpool_copy_blocks(
    p: *mut SiftScopePoolC,
    src: *mut SiftScopeSpillC,
    off: u64,
    len: u64,
) -> bool {
    // SAFETY: delegates via `rs_out` to `pool::sift_rs_f2a_scpool_copy_blocks`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2::cube::pool::sift_rs_f2a_scpool_copy_blocks(p, src, off, len, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scpool_init`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scpool_init(
    p: *mut SiftScopePoolC,
    mcxt: *mut HostMemCtx,
    limit: u64,
) {
    // SAFETY: delegates via `rs_void` to `pool::sift_rs_f2a_scpool_init`.
    unsafe { rs_void(|eb| crate::f2::cube::pool::sift_rs_f2a_scpool_init(p, mcxt, limit, eb)) };
}

/// Direct C-ABI entrypoint `sift_scpool_read`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scpool_read(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void) {
    // SAFETY: delegates via `rs_void` to `pool::sort::sift_rs_f2a_scpool_read`.
    unsafe {
        rs_void(|eb| {
            crate::f2::cube::pool::sort::sift_rs_f2a_scpool_read(arg.cast(), off, len, dst, eb)
        })
    };
}
