use super::abi::*;
use super::route_api::{rs_out, rs_void};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostScopeBuildStats};
unsafe extern "C" fn merge_keys_serial_tr(
    job: *const SiftScopeMergeJobC,
    sb: *const u32,
    wide: bool,
    st: *mut c_void,
    rcx: *mut HostMemCtx,
    _arg: *mut c_void,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::merge::sift_rs_f2a_merge_keys_serial(
                    job,
                    sb,
                    wide,
                    st.cast(),
                    rcx,
                ),
            )
        });
    }
}
pub(crate) unsafe fn sift_scope_merge(job: *const SiftScopeMergeJobC, out: *mut StringInfoDataC) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::merge::sift_rs_f2a_scope_merge_with(
                    job,
                    out,
                    (merge_keys_serial_tr as *const u8).cast(),
                    ptr::null(),
                    ptr::null_mut(),
                ),
            )
        });
    }
}
pub(crate) unsafe fn sift_scope_build_seed_strs(
    b: &mut crate::cube::abi::RustScopeBuild,
    strs: *const *const c_char,
    lens: *const u32,
    n: u32,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::build::sift_rs_f2a_scope_build_seed_strs(b, strs, lens, n),
            )
        })
    };
}
pub(crate) use crate::f2::cube::build::sift_rs_f2a_scope_build_set_list_cube as sift_scope_build_set_list_cube;
pub(crate) unsafe fn sift_scope_build_try_preagg_part(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    base_gidx: u32,
    ngranules: u32,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::build_preagg::sift_rs_f2a_scope_build_try_preagg_part(
                    b, src, base_gidx, ngranules, o,
                ),
            )
        })
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_cube_live(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    e: *const sift_abi::HostScopeEntity,
    out: *mut SiftScopeCubeAccC,
    st_in: *mut SiftScopeDeltaStatsC,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::delta::patch::sift_rs_f2a_scope_cube_live(
                    m, r, q, e, out, st_in, o,
                ),
            )
        })
    }
}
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
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::dirty::sift_rs_f2a_scope_dirty_rows(
                    old, pm, members, nm, held, nh, whole, out, o,
                ),
            )
        })
    }
}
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
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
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
                ),
            )
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_inline_pool_cap(maint_eighth: u64) -> u64 {
    crate::f2::cube::build_run::sift_rs_f2a_scope_inline_pool_cap(maint_eighth)
}
pub(crate) unsafe fn sift_scope_member_iter_open(m: &SiftScopeMetaC) -> *mut SiftPairIterC {
    unsafe {
        rs_out(ptr::null_mut(), |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pair_ckpt::view::sift_rs_f2a_scope_member_iter_open(m, o),
            )
        })
    }
}
pub(crate) unsafe fn sift_scope_par_merge_finish(
    job: *const SiftScopeMergeJobC,
    plan: *mut SiftScopeParMergePlanC,
    fs: *mut sift_abi::PgSharedFileSet,
    prefix: *const c_char,
    shm: *mut c_char,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::merge_par::finish::sift_rs_f2a_scope_par_merge_finish(
                    job,
                    plan,
                    fs.cast(),
                    prefix,
                    shm,
                ),
            )
        })
    };
}
pub(crate) unsafe fn sift_scope_par_merge_plan(
    job: *const SiftScopeMergeJobC,
    np: i32,
    plan: *mut SiftScopeParMergePlanC,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::merge_par::sift_rs_f2a_scope_par_merge_plan(job, np, plan, o),
            )
        })
    }
}
pub(crate) unsafe fn sift_scope_par_merge_worker(
    job: *const SiftScopeMergeJobC,
    plan: *mut SiftScopeParMergePlanC,
    fs: *mut sift_abi::PgSharedFileSet,
    prefix: *const c_char,
    shm: *mut c_char,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::merge_par::sift_rs_f2a_scope_par_merge_worker(
                    job, plan, fs, prefix, shm,
                ),
            )
        })
    };
}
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
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::refresh::combined::sift_rs_f2a_scope_refresh_combined(
                    old, spec, pm, swap, dirty, ndirty, src, out, stats,
                ),
            )
        })
    };
}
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
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::refresh::dirty::sift_rs_f2a_scope_refresh_dirty(
                    old, spec, pm, dirty, ndirty, src, out, stats,
                ),
            )
        })
    };
}
pub(crate) unsafe fn sift_scope_refresh_parts(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut StringInfoDataC,
    stats: *mut HostScopeBuildStats,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::refresh::combined::sift_rs_f2a_scope_refresh_parts(
                    old, spec, pm, swap, src, out, stats,
                ),
            )
        })
    };
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_ring_excl_mask(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: *const c_void,
    ring: u32,
) -> u64 {
    unsafe {
        rs_out(0u64, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::object_excl::sift_rs_f2a_scope_ring_excl_mask(m, r, ring, o),
            )
        })
    }
}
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
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::mask::sift_rs_f2a_scope_rmask_build(
                    m, keys, nkeys, changed, nchanged, src, &*span, out,
                ),
            )
        })
    };
}
pub unsafe fn sift_scope_rmask_members(
    m: *const crate::cube::abi::SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    members: *const i64,
    nmembers: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut SiftScopeReadMaskC,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::mask::sift_rs_f2a_scope_rmask_members(
                    m, keys, nkeys, members, nmembers, src, out,
                ),
            )
        })
    };
}
pub unsafe extern "C" fn sift_scope_stream_range(
    out: *mut SiftScopeWriteC,
    section: *const SiftScopeSectionC,
    off: u64,
    len: u64,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::emit::sections::sift_rs_f2a_scope_stream_range(
                    out, section, off, len,
                ),
            )
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_write_flat(arg: *mut c_void, bytes: *const u8, n: u64) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::emit::sift_rs_f2a_scope_write_flat(arg, bytes.cast(), n),
            )
        })
    };
}
pub(crate) unsafe extern "C" fn sift_scpool_borrow(
    arg: *mut c_void,
    s: *const SiftScopeSectionC,
    off: u64,
    len: u64,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pool::sift_rs_f2a_scpool_borrow(arg.cast(), &*s, off, len, o),
            )
        })
    }
}
pub(crate) unsafe fn sift_scpool_copy_blocks(
    p: *mut SiftScopePoolC,
    src: *mut SiftScopeSpillC,
    off: u64,
    len: u64,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pool::sift_rs_f2a_scpool_copy_blocks(p, src, off, len, o),
            )
        })
    }
}
pub unsafe extern "C" fn sift_scpool_init(
    p: *mut SiftScopePoolC,
    mcxt: *mut HostMemCtx,
    limit: u64,
) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pool::sift_rs_f2a_scpool_init(p, mcxt, limit),
            )
        })
    };
}
pub unsafe extern "C" fn sift_scpool_read(arg: *mut c_void, off: u64, len: u64, dst: *mut u8) {
    unsafe {
        rs_void(|eb| {
            crate::status_of(
                eb,
                crate::f2::cube::pool::sort::sift_rs_f2a_scpool_read(
                    arg.cast(),
                    off,
                    len,
                    dst.cast(),
                ),
            )
        })
    };
}
