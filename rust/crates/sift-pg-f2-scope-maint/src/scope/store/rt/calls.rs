use super::*;
pub(crate) use crate::f2::scope::common::sift_scope_pairs_multiset;
use core::ffi::c_void;
#[inline]
pub(crate) unsafe fn sift_scope_am_owner(storage: &CScopeStorageFull) -> *mut sift_abi::HostRel {
    unsafe { crate::f2::scope::common::sift_scope_am_owner(core::ptr::from_ref(storage).cast()) }.cast()
}
pub(crate) use crate::f2::scope::store::types::{sift_maint_step_active, sift_maint_step_lock_waiter};
pub(crate) use crate::host::sift_maint_step_bytes;
#[inline]
pub(crate) unsafe fn sift_part_tail_read(
    rel: *mut sift_abi::HostRel,
    e: *const sift_abi::handles::SiftPartitionEntry,
    out: *mut crate::shared::CSiftPartTailView,
) {
    unsafe { crate::host::sift_part_tail_read(rel, e.cast(), out) }
}
#[inline]
pub unsafe fn sift_derived_record(ledger: &SiftDerivedLedger, src_gen: u64) -> *const SiftDerivedRecord {
    unsafe { crate::f2::preagg::derived_ledger_api::sift_derived_record(core::ptr::from_ref(ledger).cast(), src_gen) }
        .cast()
}
pub(crate) use crate::f2::scope::store::mem_repl_rt::sift_mem_init;
pub(crate) use crate::f2::scope::store::pg_leaf::sift_f2_step_budget;
pub(crate) use crate::host::sift_meta_resolve_minor;
#[inline]
pub(crate) fn sift_maint_stage(phase: i32, done: u64, total: u64) {
    crate::host::sift_maint_stage(phase as u32, done, total)
}
pub(crate) use crate::cube::api::{
    sift_scope_build_add_part_owned, sift_scope_build_begin, sift_scope_build_end, sift_scope_build_key_bytes,
    sift_scope_build_on_granule, sift_scope_build_ring_order,
};
pub(crate) use crate::cube::api_build::{
    sift_scope_inline_pool_cap, sift_scope_merge, sift_scope_par_merge_finish, sift_scope_par_merge_plan,
    sift_scope_par_merge_worker,
};
pub(crate) use crate::cube::api_io::{sift_spm_member_at, sift_spm_ordinal_at, sift_topk_order_add};
pub(crate) use crate::f2::scope::store::types::sift_maint_step_spent;
pub(crate) use crate::host::{sift_f2_progress_phase, sift_maint_aux_workers, sift_par_barrier_init};
pub(crate) use crate::host::{
    sift_par_barrier_arrive, sift_par_barrier_await, sift_par_barrier_lead, sift_par_end, sift_par_wait,
    sift_par_worker_begin, sift_par_worker_end,
};
#[inline]
pub(crate) unsafe fn sift_scope_dirty_rows(
    old: &SiftScopeMetaC,
    pm: *mut SiftScopePairMapC,
    members: *const i64,
    nmembers: u32,
    held: *const c_void,
    nheld: u32,
    has_dsets: bool,
    out: *mut *mut c_void,
) -> u32 {
    unsafe {
        crate::f2::cube::api_build::sift_scope_dirty_rows(
            old,
            pm,
            members,
            nmembers,
            held.cast(),
            nheld,
            has_dsets,
            out.cast(),
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_scope_refresh_combined(
    old: &SiftScopeMetaC,
    spec: *mut CScopeBuildSpec,
    pm: *mut SiftScopePairMapC,
    swap: &SiftScopePartSwapC,
    dirty: *const c_void,
    nd: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    stats: *mut sift_abi::HostScopeBuildStats,
) {
    unsafe {
        crate::f2::cube::api_build::sift_scope_refresh_combined(
            old,
            spec.cast_const().cast(),
            pm,
            swap,
            dirty.cast(),
            nd,
            src,
            stats,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_scope_refresh_parts(
    old: &SiftScopeMetaC,
    spec: *mut CScopeBuildSpec,
    pm: *mut SiftScopePairMapC,
    swap: &SiftScopePartSwapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    stats: *mut sift_abi::HostScopeBuildStats,
) {
    unsafe { crate::f2::cube::api_build::sift_scope_refresh_parts(old, spec.cast_const().cast(), pm, swap, src, stats) }
}
#[inline]
pub(crate) unsafe fn sift_scope_refresh_dirty(
    old: &SiftScopeMetaC,
    spec: *mut CScopeBuildSpec,
    pm: *mut SiftScopePairMapC,
    dirty: *const c_void,
    nd: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    stats: *mut sift_abi::HostScopeBuildStats,
) {
    unsafe {
        crate::f2::cube::api_build::sift_scope_refresh_dirty(
            old,
            spec.cast_const().cast(),
            pm,
            dirty.cast(),
            nd,
            src,
            stats,
        )
    }
}
pub(crate) use crate::f2::cube::api::{sift_pck2_exact, sift_pck2_overlay_pairmap};
