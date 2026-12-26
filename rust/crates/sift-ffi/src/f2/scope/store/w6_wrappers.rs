//! Direct Rust call wrappers split from `w6_externs.rs` to stay under the 1,000 LOC limit.

use super::*;

pub(crate) use crate::f2::scope::common::sift_scope_pairs_multiset;
#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_am_owner(storage: *const CScopeStorageFull) -> *mut c_void {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::scope::common`.
    unsafe { crate::f2::scope::common::sift_scope_am_owner(storage.cast()) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_maint_step_active() -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::runtime_loops::sift_maint_step_active()
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_maint_step_lock_waiter() -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::step_drain::sift_maint_step_lock_waiter()
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_maint_step_bytes() -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::runtime_loops::sift_maint_step_bytes()
}

#[allow(dead_code)]
#[inline]
pub(super) unsafe fn sift_part_tail_read(
    rel: *mut c_void,
    e: *const c_void,
    out: *mut crate::f2d_storage_ffi::abi_structs::CSiftPartTailView,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::manifest::mf_rt_tail::sift_part_tail_read(rel, e.cast(), out.cast()) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_derived_record(
    ledger: *const CDerivedLedger,
    src_gen: u64,
) -> *const CDerivedRecord {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::preagg::derived_ledger_api::sift_derived_record(ledger.cast(), src_gen) }
        .cast()
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_f2_step_budget() -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::pace_crash::sift_f2_step_budget()
}

#[allow(dead_code)]
#[inline]
pub(super) unsafe fn sift_meta_resolve_minor(rel: *mut c_void) -> u16 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::io_meta::sift_meta_resolve_minor(rel) }
}

#[allow(dead_code)]
#[inline]
pub(super) unsafe fn sift_mem_init(
    t: *mut c_void,
    name: *const c_char,
    cx: *mut c_void,
    own: bool,
    cls: i32,
    np: i32,
    no: i32,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::r3_core_ffi::crt::runtime_ext::sift_mem_init(t.cast(), name, cx, own, cls, np, no)
    }
}

#[allow(dead_code)]
#[inline]
pub(super) unsafe fn sift_maint_stage(phase: i32, done: u64, total: u64) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::runtime_loops::sift_maint_stage(phase as u32, done, total)
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_f2_progress_phase(phase: i32) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::f2::manifest::prog_vm_rt::sift_f2_progress_phase(phase)
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_maint_step_spent(budget: u64) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::runtime_loops::sift_maint_step_spent(budget)
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_maint_aux_workers(delta: i32) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::maint_pg_ffi::runtime_loops::sift_maint_aux_workers(delta)
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_par_barrier_init(b: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::worker_par::sift_par_barrier_init(b) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_par_barrier_arrive(m: *mut c_void, event: u32) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::worker_par::sift_par_barrier_arrive(m.cast(), event) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_par_barrier_lead(m: *mut c_void, event: u32) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::worker_par::sift_par_barrier_lead(m.cast(), event) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_par_barrier_await(m: *mut c_void, n: i32, event: u32) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::worker_par::sift_par_barrier_await(m.cast(), n, event) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_par_wait(ldr: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::worker_par::sift_par_wait(ldr) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_par_end(ldr: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::worker_par::sift_par_end(ldr) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_par_worker_begin(w: *mut c_void, toc: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::worker_par::sift_par_worker_begin(w, toc) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_par_worker_end(w: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::worker_par::sift_par_worker_end(w) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_build_key_bytes(shape: SiftScopeShapeC, timed: bool) -> usize {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_core::sift_scope_build_key_bytes(shape, timed) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_build_begin(
    spec: *const CScopeBuildSpec,
    pm: *mut SiftScopePairMapC,
) -> *mut c_void {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_core::sift_scope_build_begin(spec.cast(), pm) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_build_end(b: *mut c_void, out: *mut c_void, stats: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_core::sift_scope_build_end(b, out.cast(), stats) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_build_ring_order(b: *mut c_void, ring_order: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_core::sift_scope_build_ring_order(b, ring_order.cast_const().cast())
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_build_add_part_owned(
    b: *mut c_void,
    part_gen: u64,
    ngranules: u32,
    part_id: u64,
) -> u32 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_core::sift_scope_build_add_part_owned(b, part_gen, ngranules, part_id)
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_build_on_granule(b: *mut c_void, src: *const c_void, gidx: u32) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_core::sift_scope_build_on_granule(b, src, gidx) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_inline_pool_cap(cap: u64) -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_build::sift_scope_inline_pool_cap(cap) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_topk_order_add(
    order: *mut c_void,
    cx: *mut c_void,
    base: u32,
    range: u32,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_topk_order_add(order.cast(), cx.cast(), base, range) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_spm_member_at(
    pm: *const SiftScopePairMapC,
    i: u32,
) -> SiftScopeMemberSpanC {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_spm_member_at(pm, i) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_spm_ordinal_at(pm: *const SiftScopePairMapC, idx: u64) -> u32 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_spm_ordinal_at(pm, idx) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_par_merge_plan(
    job: *mut SiftScopeMergeJobC,
    np: i32,
    plan: *mut SiftScopeParMergePlanC,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_build::sift_scope_par_merge_plan(job.cast_const().cast(), np, plan)
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_par_merge_worker(
    job: *mut SiftScopeMergeJobC,
    plan: *mut SiftScopeParMergePlanC,
    sfs: *mut c_void,
    prefix: *const c_char,
    shm: *mut c_void,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_build::sift_scope_par_merge_worker(
            job.cast_const().cast(),
            plan,
            sfs,
            prefix,
            shm.cast(),
        )
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_par_merge_finish(
    job: *mut SiftScopeMergeJobC,
    plan: *mut SiftScopeParMergePlanC,
    sfs: *mut c_void,
    prefix: *const c_char,
    shm: *mut c_void,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_build::sift_scope_par_merge_finish(
            job.cast_const().cast(),
            plan,
            sfs,
            prefix,
            shm.cast(),
        )
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_merge(job: *mut SiftScopeMergeJobC, out: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_build::sift_scope_merge(job.cast_const().cast(), out.cast()) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_write_flat(arg: *mut c_void, bytes: *const c_void, len: u64) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_build::sift_scope_write_flat(arg, bytes, len) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe extern "C" fn sift_scpool_write_cb(
    arg: *mut c_void,
    bytes: *const c_void,
    len: u64,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_scpool_write_cb(arg.cast(), bytes, len) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe extern "C" fn sift_scpool_borrow(
    arg: *mut c_void,
    sec: *const SiftScopeSectionC,
    off: u64,
    len: u64,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_build::sift_scpool_borrow(arg, sec, off, len) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scpool_copy_blocks(
    pool: *mut c_void,
    lz4: *mut c_void,
    off: u64,
    len: u64,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_build::sift_scpool_copy_blocks(pool.cast(), lz4.cast(), off, len)
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_dirty_rows(
    old: *const SiftScopeMetaC,
    pm: *mut SiftScopePairMapC,
    members: *const i64,
    nmembers: u32,
    held: *const c_void,
    nheld: u32,
    has_dsets: bool,
    out: *mut *mut c_void,
) -> u32 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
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

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_refresh_combined(
    old: *const SiftScopeMetaC,
    spec: *mut CScopeBuildSpec,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    dirty: *const c_void,
    nd: u32,
    src: *const c_void,
    out: *mut c_void,
    stats: *mut c_void,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_build::sift_scope_refresh_combined(
            old,
            spec.cast_const().cast(),
            pm,
            swap,
            dirty.cast(),
            nd,
            src,
            out.cast(),
            stats,
        )
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_refresh_parts(
    old: *const SiftScopeMetaC,
    spec: *mut CScopeBuildSpec,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    src: *const c_void,
    out: *mut c_void,
    stats: *mut c_void,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_build::sift_scope_refresh_parts(
            old,
            spec.cast_const().cast(),
            pm,
            swap,
            src,
            out.cast(),
            stats,
        )
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_refresh_dirty(
    old: *const SiftScopeMetaC,
    spec: *mut CScopeBuildSpec,
    pm: *mut SiftScopePairMapC,
    dirty: *const c_void,
    nd: u32,
    src: *const c_void,
    out: *mut c_void,
    stats: *mut c_void,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_build::sift_scope_refresh_dirty(
            old,
            spec.cast_const().cast(),
            pm,
            dirty.cast(),
            nd,
            src,
            out.cast(),
            stats,
        )
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_pck2_exact(sec: *const SiftScopeSectionC) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_core::sift_pck2_exact(sec) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_pck2_overlay_pairmap(
    sec: *const SiftScopeSectionC,
    edits: *mut SiftScopePairMapC,
    changed: *const i64,
    nchanged: u32,
    nkeys: u32,
) -> *mut SiftScopePairMapC {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_core::sift_pck2_overlay_pairmap(sec, edits, changed, nchanged, nkeys)
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_stream_range(
    sw: *mut SiftScopeWriteC,
    sec: *const SiftScopeSectionC,
    off: u64,
    len: u64,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_build::sift_scope_stream_range(sw, sec, off, len) }
}
