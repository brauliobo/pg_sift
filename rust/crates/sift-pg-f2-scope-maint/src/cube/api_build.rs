use super::abi::*;
use super::route_api::{rs_out, rs_void};
use core::ffi::{c_char, c_void};
use sift_abi::HostScopeBuildStats;
pub(crate) unsafe fn sift_scope_merge(job: *const SiftScopeMergeJobC) {
    unsafe {
        rs_void(|| {
            crate::f2::cube::merge::sift_rs_f2a_scope_merge_with(
                &*job,
                |pass| crate::f2::cube::merge::sift_rs_f2a_merge_keys_serial(&*job, pass),
                None,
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
        let strs_s = sift_pg_base::guard::opt_slice(strs, n as usize);
        let lens_s = (!lens.is_null()).then(|| sift_pg_base::guard::opt_slice(lens, n as usize));
        rs_void(|| crate::f2::cube::build::sift_rs_f2a_scope_build_seed_strs(b, strs_s, lens_s));
    }
}
pub(crate) use crate::f2::cube::build::sift_rs_f2a_scope_build_set_list_cube as sift_scope_build_set_list_cube;
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_cube_live(
    m: &SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    e: crate::scope::store::entity::ScopeEntity<'_>,
    out: &mut SiftScopeCubeAccC,
    st_in: *mut SiftScopeDeltaStatsC,
) -> bool {
    unsafe {
        rs_out(false, |o| {
            crate::f2::cube::delta::patch::sift_rs_f2a_scope_cube_live(m, &*r, &*q, e, out, st_in.as_mut(), &mut *o)
        })
    }
}
pub(crate) unsafe fn sift_scope_dirty_rows(
    old: &SiftScopeMetaC,
    pm: *mut SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    held: *const SiftScopeRowHitC,
    nh: u32,
    whole: bool,
    out: *mut *mut SiftScopeDirtyC,
) -> u32 {
    unsafe {
        rs_out(0u32, |o| {
            crate::f2::cube::dirty::sift_rs_f2a_scope_dirty_rows(
                old,
                &*pm,
                sift_pg_base::guard::opt_slice(members, nm as usize),
                sift_pg_base::guard::opt_slice(held, nh as usize),
                whole,
                &mut *out,
                &mut *o,
            )
        })
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_inline_pool_cap(maint_eighth: u64) -> u64 {
    crate::f2::cube::build_run::sift_rs_f2a_scope_inline_pool_cap(maint_eighth)
}
pub(crate) unsafe fn sift_scope_par_merge_finish(
    job: *const SiftScopeMergeJobC,
    plan: *mut SiftScopeParMergePlanC,
    fs: *mut sift_abi::PgSharedFileSet,
    prefix: *const c_char,
    shm: *mut c_char,
) {
    unsafe {
        rs_void(|| {
            crate::f2::cube::merge_par::finish::sift_rs_f2a_scope_par_merge_finish(
                &*job,
                &mut *plan,
                fs.cast(),
                prefix,
                shm,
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
        rs_out(false, |o| {
            crate::f2::cube::merge_par::sift_rs_f2a_scope_par_merge_plan(job.as_ref(), np, &mut *plan, &mut *o)
        })
    }
}
pub(crate) unsafe fn sift_scope_par_merge_worker(
    job: &SiftScopeMergeJobC,
    plan: *mut SiftScopeParMergePlanC,
    fs: *mut sift_abi::PgSharedFileSet,
    prefix: *const c_char,
    shm: *mut c_char,
) {
    unsafe {
        rs_void(|| crate::f2::cube::merge_par::sift_rs_f2a_scope_par_merge_worker(job, plan, fs, prefix, shm));
    }
}
pub(crate) unsafe fn sift_scope_refresh_combined(
    old: &SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    dirty: *const SiftScopeDirtyC,
    ndirty: u32,
    src: &crate::cube::abi::SiftScopeGranSourceC,
    stats: *mut HostScopeBuildStats,
) {
    unsafe {
        rs_void(|| {
            crate::f2::cube::refresh::combined::sift_rs_f2a_scope_refresh_combined(
                old,
                &*spec,
                &*pm,
                &*swap,
                sift_pg_base::guard::opt_slice(dirty, ndirty as usize),
                src,
                stats.cast::<crate::cube::abi::direct_orch::BuildStats>().as_mut(),
            )
        })
    };
}
pub(crate) unsafe fn sift_scope_refresh_dirty(
    old: &SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    dirty: *const SiftScopeDirtyC,
    ndirty: u32,
    src: &crate::cube::abi::SiftScopeGranSourceC,
    stats: *mut HostScopeBuildStats,
) {
    unsafe {
        rs_void(|| {
            crate::f2::cube::refresh::dirty::sift_rs_f2a_scope_refresh_dirty(
                old,
                &*spec,
                &*pm,
                sift_pg_base::guard::opt_slice(dirty, ndirty as usize),
                src,
                stats.cast::<crate::cube::abi::direct_orch::BuildStats>().as_mut(),
            )
        })
    };
}
pub(crate) unsafe fn sift_scope_refresh_parts(
    old: &SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    src: &crate::cube::abi::SiftScopeGranSourceC,
    stats: *mut HostScopeBuildStats,
) {
    unsafe {
        rs_void(|| {
            crate::f2::cube::refresh::combined::sift_rs_f2a_scope_refresh_parts(
                old,
                &*spec,
                &*pm,
                &*swap,
                src,
                stats.cast::<crate::cube::abi::direct_orch::BuildStats>().as_mut(),
            )
        })
    };
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_ring_excl_mask(
    m: &crate::cube::abi::SiftScopeMetaC,
    r: *const c_void,
    ring: u32,
) -> u64 {
    unsafe {
        rs_out(0u64, |o| crate::f2::cube::object_excl::sift_rs_f2a_scope_ring_excl_mask(m, &*r.cast(), ring, &mut *o))
    }
}
pub(crate) fn sift_scope_rmask_build(
    m: &crate::cube::abi::SiftScopeMetaC,
    keys: &[i64],
    changes: Option<(&[i64], &crate::cube::abi::SiftScopeGranSourceC)>,
    span: *const SiftScopeSpanC,
    out: &mut SiftScopeReadMaskC,
) {
    unsafe { rs_void(|| crate::f2::cube::mask::sift_rs_f2a_scope_rmask_build(m, keys, changes, &*span, out)) };
}
pub fn sift_scope_rmask_members(
    m: &crate::cube::abi::SiftScopeMetaC,
    keys: &[i64],
    changes: Option<(&[i64], &crate::cube::abi::SiftScopeGranSourceC)>,
    out: &mut SiftScopeReadMaskC,
) {
    rs_void(|| crate::f2::cube::mask::sift_rs_f2a_scope_rmask_members(m, keys, changes, out));
}
