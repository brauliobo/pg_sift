//! Direct C-ABI entrypoints for external F2 scope/agg callers of `f2a_cube_ffi`.

use core::ffi::{c_char, c_void};
#[allow(unused_imports)]
use core::mem::MaybeUninit;
#[allow(unused_imports)]
use core::ptr;

#[allow(unused_imports)]
use sift_abi::HostMemCtx;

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
            crate::f2a_cube_ffi::merge::sift_rs_f2a_merge_keys_serial(
                job,
                sb,
                wide,
                st.cast(),
                rcx,
                eb,
            )
        });
    }
}

/// Direct C-ABI entrypoint `sift_scope_merge`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_merge(
    job: *const SiftScopeMergeJobC,
    out: *mut StringInfoDataC,
) {
    // SAFETY: delegates via `rs_void` to `merge::sift_rs_f2a_scope_merge_with`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::merge::sift_rs_f2a_scope_merge_with(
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_build_seed_strs(
    b: *mut c_void,
    strs: *const *const c_char,
    lens: *const u32,
    n: u32,
) {
    // SAFETY: delegates via `rs_void` to `build::sift_rs_f2a_scope_build_seed_strs`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::build::sift_rs_f2a_scope_build_seed_strs(b, strs, lens, n, eb)
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_build_set_list_cube`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_build_set_list_cube(
    b: *mut c_void,
    data: *const c_char,
    len: u64,
) {
    // SAFETY: delegates directly to `build::sift_rs_f2a_scope_build_set_list_cube`.
    unsafe { crate::f2a_cube_ffi::build::sift_rs_f2a_scope_build_set_list_cube(b, data, len) }
}

/// Direct C-ABI entrypoint `sift_scope_build_try_preagg_part`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_build_try_preagg_part(
    b: *mut c_void,
    src: *const c_void,
    base_gidx: u32,
    ngranules: u32,
) -> bool {
    // SAFETY: delegates via `rs_out` to `build_preagg::sift_rs_f2a_scope_build_try_preagg_part`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::build_preagg::sift_rs_f2a_scope_build_try_preagg_part(
                b, src, base_gidx, ngranules, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_cube_live`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_cube_live(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    e: *const c_void,
    out: *mut SiftScopeCubeAccC,
    st_in: *mut SiftScopeDeltaStatsC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `delta::patch::sift_rs_f2a_scope_cube_live`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::delta::patch::sift_rs_f2a_scope_cube_live(
                m, r, q, e, out, st_in, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_cube_take_out`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_cube_take_out(
    acc: *mut SiftScopeCubeAccC,
    sub: *const SiftScopeCubeAccC,
    q: *const SiftScopeQueryNeedsC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `delta::sift_rs_f2a_scope_cube_take_out`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::delta::sift_rs_f2a_scope_cube_take_out(acc, sub, q, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_dict_count`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_dict_count(m: *const c_void) -> u32 {
    // SAFETY: delegates via `rs_out` to `sdict::sift_rs_f2a_scope_dict_count`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2a_cube_ffi::sdict::sift_rs_f2a_scope_dict_count(m, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_dict_find`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_dict_find(m: *const c_void, s: *const c_char, len: u32) -> i64 {
    // SAFETY: delegates via `rs_out` to `sdict::sift_rs_f2a_scope_dict_find`.
    unsafe {
        rs_out(0i64, |o, eb| {
            crate::f2a_cube_ffi::sdict::sift_rs_f2a_scope_dict_find(m, s, len, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_dict_get`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_dict_get(
    m: *const c_void,
    code: u32,
    len_out: *mut u32,
    owned: *mut *mut c_char,
) -> *const c_char {
    // SAFETY: delegates via `rs_out` to `sdict::sift_rs_f2a_scope_dict_get`.
    unsafe {
        rs_out(ptr::null(), |o, eb| {
            crate::f2a_cube_ffi::sdict::sift_rs_f2a_scope_dict_get(m, code, len_out, owned, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_dirty_rows`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_dirty_rows(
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
            crate::f2a_cube_ffi::dirty::sift_rs_f2a_scope_dirty_rows(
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
            crate::f2a_cube_ffi::ent_month_read::cursor::sift_rs_f2a_scope_entity_month_cube(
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

/// Direct C-ABI entrypoint `sift_scope_entity_month_day_presence`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_entity_month_day_presence(
    m: *const c_void,
    entity_id: i64,
    day_lo: i32,
    day_hi: i32,
    include_live: bool,
    include_excl: bool,
    meas_mask: SiftMeasMaskC,
    grp_masks: *const SiftMeasMaskC,
    ngrps: i32,
    any_row_out: *mut bool,
    present_mask_out: *mut SiftMeasMaskC,
    skip_mask_out: *mut SiftMeasMaskC,
    unknown_out: *mut bool,
) -> bool {
    // SAFETY: delegates via `rs_out` to `ent_month_day::sift_rs_f2a_scope_entity_month_day_presence`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::ent_month_day::sift_rs_f2a_scope_entity_month_day_presence(
                m,
                entity_id,
                day_lo,
                day_hi,
                include_live,
                include_excl,
                meas_mask,
                grp_masks,
                ngrps,
                any_row_out,
                present_mask_out,
                skip_mask_out,
                unknown_out,
                o,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_entity_month_presence`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_entity_month_presence(
    m: *const SiftScopeMetaC,
    entity_id: i64,
    month_lo: i32,
    month_hi: i32,
    include_live: bool,
    include_excl: bool,
    meas_mask: SiftMeasMaskC,
    grp_masks: *const SiftMeasMaskC,
    ngrps: i32,
    present_mask_out: *mut SiftMeasMaskC,
    skip_mask_out: *mut SiftMeasMaskC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `ent_month_read::cursor::sift_rs_f2a_scope_entity_month_presence`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::ent_month_read::cursor::sift_rs_f2a_scope_entity_month_presence(
                m,
                entity_id,
                month_lo,
                month_hi,
                include_live,
                include_excl,
                meas_mask,
                grp_masks,
                ngrps,
                present_mask_out,
                skip_mask_out,
                o,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_entity_months`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_entity_months(
    m: *const SiftScopeMetaC,
    entity_id: i64,
    include_live: bool,
    include_excl: bool,
    months: *mut i32,
    max: u32,
) -> u32 {
    // SAFETY: delegates via `rs_out` to `ent_month_read::cursor::sift_rs_f2a_scope_entity_months`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2a_cube_ffi::ent_month_read::cursor::sift_rs_f2a_scope_entity_months(
                m,
                entity_id,
                include_live,
                include_excl,
                months,
                max,
                o,
                eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_excl_cube`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_excl_cube(
    m: *const c_void,
    key_ord: u32,
    month: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `object_excl::sift_rs_f2a_scope_excl_cube`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::object_excl::sift_rs_f2a_scope_excl_cube(
                m, key_ord, month, distinct, out, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_excl_months`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_excl_months(
    m: *const c_void,
    key_ord: u32,
    months: *mut *mut i32,
) -> u32 {
    // SAFETY: delegates via `rs_out` to `object_excl::sift_rs_f2a_scope_excl_months`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2a_cube_ffi::object_excl::sift_rs_f2a_scope_excl_months(
                m, key_ord, months, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_excl_year_cube`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_excl_year_cube(
    m: *const c_void,
    key_ord: u32,
    year: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `object_excl::sift_rs_f2a_scope_excl_year_cube`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::object_excl::sift_rs_f2a_scope_excl_year_cube(
                m, key_ord, year, distinct, out, o, eb,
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
    crate::f2a_cube_ffi::build_run::sift_rs_f2a_scope_inline_pool_cap(maint_eighth)
}

/// Direct C-ABI entrypoint `sift_scope_key_gross_cube`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_key_gross_cube(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `delta::live::sift_rs_f2a_scope_key_gross_cube`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::delta::live::sift_rs_f2a_scope_key_gross_cube(m, r, q, out, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_member_iter_open`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_member_iter_open(
    m: *const SiftScopeMetaC,
) -> *mut SiftPairIterC {
    // SAFETY: delegates via `rs_out` to `pair_ckpt::view::sift_rs_f2a_scope_member_iter_open`.
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::f2a_cube_ffi::pair_ckpt::view::sift_rs_f2a_scope_member_iter_open(m, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_months_live`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_months_live(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    e: *const c_void,
    months: *mut *mut i32,
) -> u32 {
    // SAFETY: delegates via `rs_out` to `delta::patch::sift_rs_f2a_scope_months_live`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2a_cube_ffi::delta::patch::sift_rs_f2a_scope_months_live(m, r, e, months, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_object_cube_live`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_object_cube_live(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    e: *const c_void,
    out: *mut SiftScopeCubeAccC,
    st_out: *mut SiftScopeDeltaStatsC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `delta::live::sift_rs_f2a_scope_object_cube_live`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::delta::live::sift_rs_f2a_scope_object_cube_live(
                m, r, q, e, out, st_out, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_par_merge_finish`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_par_merge_finish(
    job: *const SiftScopeMergeJobC,
    plan: *mut SiftScopeParMergePlanC,
    fs: *mut c_void,
    prefix: *const c_char,
    shm: *mut c_char,
) {
    // SAFETY: delegates via `rs_void` to `merge_par::finish::sift_rs_f2a_scope_par_merge_finish`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::merge_par::finish::sift_rs_f2a_scope_par_merge_finish(
                job, plan, fs, prefix, shm, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_par_merge_plan`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_par_merge_plan(
    job: *const SiftScopeMergeJobC,
    np: i32,
    plan: *mut SiftScopeParMergePlanC,
) -> bool {
    // SAFETY: delegates via `rs_out` to `merge_par::sift_rs_f2a_scope_par_merge_plan`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::merge_par::sift_rs_f2a_scope_par_merge_plan(job, np, plan, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_par_merge_worker`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_par_merge_worker(
    job: *const SiftScopeMergeJobC,
    plan: *mut SiftScopeParMergePlanC,
    fs: *mut c_void,
    prefix: *const c_char,
    shm: *mut c_char,
) {
    // SAFETY: delegates via `rs_void` to `merge_par::sift_rs_f2a_scope_par_merge_worker`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::merge_par::sift_rs_f2a_scope_par_merge_worker(
                job, plan, fs, prefix, shm, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_refresh_combined`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_refresh_combined(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    dirty: *const SiftScopeDirtyC,
    ndirty: u32,
    src: *const c_void,
    out: *mut StringInfoDataC,
    stats: *mut c_void,
) {
    // SAFETY: delegates via `rs_void` to `refresh::combined::sift_rs_f2a_scope_refresh_combined`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::refresh::combined::sift_rs_f2a_scope_refresh_combined(
                old, spec, pm, swap, dirty, ndirty, src, out, stats, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_refresh_dirty`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_refresh_dirty(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    pm: *mut SiftScopePairMapC,
    dirty: *const SiftScopeDirtyC,
    ndirty: u32,
    src: *const c_void,
    out: *mut StringInfoDataC,
    stats: *mut c_void,
) {
    // SAFETY: delegates via `rs_void` to `refresh::dirty::sift_rs_f2a_scope_refresh_dirty`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::refresh::dirty::sift_rs_f2a_scope_refresh_dirty(
                old, spec, pm, dirty, ndirty, src, out, stats, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_refresh_parts`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_refresh_parts(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    src: *const c_void,
    out: *mut StringInfoDataC,
    stats: *mut c_void,
) {
    // SAFETY: delegates via `rs_void` to `refresh::combined::sift_rs_f2a_scope_refresh_parts`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::refresh::combined::sift_rs_f2a_scope_refresh_parts(
                old, spec, pm, swap, src, out, stats, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_ring_excl_mask`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_ring_excl_mask(
    m: *const c_void,
    r: *const c_void,
    ring: u32,
) -> u64 {
    // SAFETY: delegates via `rs_out` to `object_excl::sift_rs_f2a_scope_ring_excl_mask`.
    unsafe {
        rs_out(0u64, |o, eb| {
            crate::f2a_cube_ffi::object_excl::sift_rs_f2a_scope_ring_excl_mask(m, r, ring, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_rmask_build`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_rmask_build(
    m: *const c_void,
    keys: *const i64,
    nkeys: u32,
    changed: *const i64,
    nchanged: u32,
    src: *const c_void,
    span: *const SiftScopeSpanC,
    out: *mut SiftScopeReadMaskC,
) {
    // SAFETY: delegates via `rs_void` to `mask::sift_rs_f2a_scope_rmask_build`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::mask::sift_rs_f2a_scope_rmask_build(
                m, keys, nkeys, changed, nchanged, src, span, out, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_rmask_members`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_rmask_members(
    m: *const c_void,
    keys: *const i64,
    nkeys: u32,
    members: *const i64,
    nmembers: u32,
    src: *const c_void,
    out: *mut SiftScopeReadMaskC,
) {
    // SAFETY: delegates via `rs_void` to `mask::sift_rs_f2a_scope_rmask_members`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::mask::sift_rs_f2a_scope_rmask_members(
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
            crate::f2a_cube_ffi::emit::sections::sift_rs_f2a_scope_stream_range(
                out, section, off, len, eb,
            )
        })
    };
}

/// Direct C-ABI entrypoint `sift_scope_topk_write`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_topk_write(
    out: *mut c_void,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
    nrings: u32,
    wide: bool,
) -> u32 {
    // SAFETY: delegates via `rs_out` to `ring_io::sift_rs_f2a_scope_topk_write`.
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::f2a_cube_ffi::ring_io::sift_rs_f2a_scope_topk_write(
                out, recs, nrecs, nrings, wide, o, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_scope_write_flat`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_write_flat(arg: *mut c_void, bytes: *const c_void, n: u64) {
    // SAFETY: delegates via `rs_void` to `emit::sift_rs_f2a_scope_write_flat`.
    unsafe {
        rs_void(|eb| crate::f2a_cube_ffi::emit::sift_rs_f2a_scope_write_flat(arg, bytes, n, eb))
    };
}

/// Direct C-ABI entrypoint `sift_scpool_append`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scpool_append(p: *mut SiftScopePoolC, data: *const c_void, len: u64) {
    // SAFETY: delegates via `rs_void` to `pool::sift_rs_f2a_scpool_append`.
    unsafe { rs_void(|eb| crate::f2a_cube_ffi::pool::sift_rs_f2a_scpool_append(p, data, len, eb)) };
}

/// Direct C-ABI entrypoint `sift_scpool_borrow`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scpool_borrow(
    arg: *mut c_void,
    s: *const SiftScopeSectionC,
    off: u64,
    len: u64,
) -> bool {
    // SAFETY: delegates via `rs_out` to `pool::sift_rs_f2a_scpool_borrow`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::pool::sift_rs_f2a_scpool_borrow(arg, s, off, len, o, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_scpool_copy_blocks`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scpool_copy_blocks(
    p: *mut SiftScopePoolC,
    src: *mut SiftScopeSpillC,
    off: u64,
    len: u64,
) -> bool {
    // SAFETY: delegates via `rs_out` to `pool::sift_rs_f2a_scpool_copy_blocks`.
    unsafe {
        rs_out(false, |o, eb| {
            crate::f2a_cube_ffi::pool::sift_rs_f2a_scpool_copy_blocks(p, src, off, len, o, eb)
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
    unsafe { rs_void(|eb| crate::f2a_cube_ffi::pool::sift_rs_f2a_scpool_init(p, mcxt, limit, eb)) };
}

/// Direct C-ABI entrypoint `sift_scpool_init_blk`.
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scpool_init_blk(
    p: *mut SiftScopePoolC,
    mcxt: *mut HostMemCtx,
    limit: u64,
    blk: u32,
    nslots: u32,
) {
    // SAFETY: delegates via `rs_void` to `pool::sift_rs_f2a_scpool_init_blk`.
    unsafe {
        rs_void(|eb| {
            crate::f2a_cube_ffi::pool::sift_rs_f2a_scpool_init_blk(p, mcxt, limit, blk, nslots, eb)
        })
    };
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
            crate::f2a_cube_ffi::pool::sort::sift_rs_f2a_scpool_read(arg, off, len, dst, eb)
        })
    };
}
