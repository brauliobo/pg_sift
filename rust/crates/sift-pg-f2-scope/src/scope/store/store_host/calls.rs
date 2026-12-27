use super::*;

pub(crate) use crate::f2::scope::common::sift_scope_pairs_multiset;
#[inline]
pub(crate) unsafe fn sift_scope_am_owner(storage: *const CScopeStorageFull) -> *mut c_void {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::scope::common`.
    unsafe { crate::f2::scope::common::sift_scope_am_owner(storage.cast()) }
}

pub(crate) use crate::f2::scope::store::store_structs::sift_maint_step_active;

pub(crate) use crate::f2::scope::store::store_structs::sift_maint_step_lock_waiter;

#[inline]
pub(crate) fn sift_maint_step_bytes() -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::host::sift_maint_step_bytes()
}

#[inline]
pub(super) unsafe fn sift_part_tail_read(
    rel: *mut sift_abi::HostRel,
    e: *const c_void,
    out: *mut crate::shared::CSiftPartTailView,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_part_tail_read(rel, e.cast(), out) }
}

#[inline]
pub unsafe fn sift_derived_record(
    ledger: *const CDerivedLedger,
    src_gen: u64,
) -> *const CDerivedRecord {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::preagg::derived_ledger_api::sift_derived_record(ledger.cast(), src_gen) }
        .cast()
}

pub(crate) use crate::f2::scope::store::pg_leaf::sift_f2_step_budget;

#[inline]
pub(super) unsafe fn sift_meta_resolve_minor(rel: *mut sift_abi::HostRel) -> u16 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_meta_resolve_minor(rel) }
}

pub(super) use crate::f2::scope::store::mem_repl_rt::sift_mem_init;

#[inline]
pub(super) fn sift_maint_stage(phase: i32, done: u64, total: u64) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::host::sift_maint_stage(phase as u32, done, total)
}

#[inline]
pub(crate) fn sift_f2_progress_phase(phase: i32) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::host::sift_f2_progress_phase(phase)
}

pub(crate) use crate::f2::scope::store::store_structs::sift_maint_step_spent;

#[inline]
pub(crate) fn sift_maint_aux_workers(delta: i32) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    crate::host::sift_maint_aux_workers(delta)
}

#[inline]
pub(crate) unsafe fn sift_par_barrier_init(b: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_par_barrier_init(b) }
}

#[inline]
pub(crate) unsafe fn sift_par_barrier_arrive(m: *mut c_void, event: u32) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_par_barrier_arrive(m.cast(), event) }
}

#[inline]
pub(crate) unsafe fn sift_par_barrier_lead(m: *mut c_void, event: u32) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_par_barrier_lead(m.cast(), event) }
}

#[inline]
pub(crate) unsafe fn sift_par_barrier_await(m: *mut c_void, n: i32, event: u32) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_par_barrier_await(m.cast(), n, event) }
}

#[inline]
pub(crate) unsafe fn sift_par_wait(ldr: *mut sift_abi::HostParallelLeader) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_par_wait(ldr) }
}

#[inline]
pub(crate) unsafe fn sift_par_end(ldr: *mut sift_abi::HostParallelLeader) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_par_end(ldr) }
}

#[inline]
pub(crate) unsafe fn sift_par_worker_begin(w: *mut c_void, toc: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_par_worker_begin(w, toc) }
}

#[inline]
pub(crate) unsafe fn sift_par_worker_end(w: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_par_worker_end(w) }
}

#[inline]
pub(crate) fn sift_scope_build_key_bytes(shape: SiftScopeShapeC, timed: bool) -> usize {
    crate::f2::cube::api_core::sift_scope_build_key_bytes(shape, timed)
}

#[inline]
pub(crate) unsafe fn sift_scope_build_begin(
    spec: *const CScopeBuildSpec,
    pm: *mut SiftScopePairMapC,
) -> *mut crate::cube::abi::RustScopeBuild {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_core::sift_scope_build_begin(spec.cast(), pm) }
}

#[inline]
pub(crate) unsafe fn sift_scope_build_end(
    b: *mut crate::cube::abi::RustScopeBuild,
    out: *mut c_void,
    stats: *mut sift_abi::HostScopeBuildStats,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_core::sift_scope_build_end(b, out.cast(), stats) }
}

#[inline]
pub(crate) unsafe fn sift_scope_build_ring_order(
    b: *mut crate::cube::abi::RustScopeBuild,
    ring_order: *mut c_void,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_core::sift_scope_build_ring_order(b, ring_order.cast_const()) }
}

#[inline]
pub(crate) unsafe fn sift_scope_build_add_part_owned(
    b: *mut crate::cube::abi::RustScopeBuild,
    part_gen: u64,
    ngranules: u32,
    part_id: u64,
) -> u32 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_core::sift_scope_build_add_part_owned(b, part_gen, ngranules, part_id)
    }
}

#[inline]
pub(crate) unsafe fn sift_scope_build_on_granule(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_core::sift_scope_build_on_granule(b, src, gidx) }
}

#[inline]
pub(crate) unsafe fn sift_scope_inline_pool_cap(cap: u64) -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_build::sift_scope_inline_pool_cap(cap) }
}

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

#[inline]
pub(crate) unsafe fn sift_spm_member_at(
    pm: *const SiftScopePairMapC,
    i: u32,
) -> SiftScopeMemberSpanC {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_spm_member_at(pm, i) }
}

#[inline]
pub(crate) unsafe fn sift_spm_ordinal_at(pm: *const SiftScopePairMapC, idx: u64) -> u32 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_spm_ordinal_at(pm, idx) }
}

#[inline]
pub(crate) unsafe fn sift_scope_par_merge_plan(
    job: *mut SiftScopeMergeJobC,
    np: i32,
    plan: *mut SiftScopeParMergePlanC,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_build::sift_scope_par_merge_plan(job.cast_const(), np, plan) }
}

#[inline]
pub(crate) unsafe fn sift_scope_par_merge_worker(
    job: *mut SiftScopeMergeJobC,
    plan: *mut SiftScopeParMergePlanC,
    sfs: *mut sift_abi::PgSharedFileSet,
    prefix: *const c_char,
    shm: *mut c_void,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_build::sift_scope_par_merge_worker(
            job.cast_const(),
            plan,
            sfs,
            prefix,
            shm.cast(),
        )
    }
}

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
            job.cast_const(),
            plan,
            sfs,
            prefix,
            shm.cast(),
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_scope_merge(job: *mut SiftScopeMergeJobC, out: *mut c_void) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_build::sift_scope_merge(job.cast_const(), out.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_scope_write_flat(arg: *mut c_void, bytes: *const c_void, len: u64) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_build::sift_scope_write_flat(arg, bytes, len) }
}

#[inline]
pub(crate) unsafe extern "C" fn sift_scpool_write_cb(
    arg: *mut c_void,
    bytes: *const c_void,
    len: u64,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_scpool_write_cb(arg.cast(), bytes, len) }
}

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

#[inline]
pub(crate) unsafe fn sift_scope_refresh_combined(
    old: *const SiftScopeMetaC,
    spec: *mut CScopeBuildSpec,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    dirty: *const c_void,
    nd: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut c_void,
    stats: *mut sift_abi::HostScopeBuildStats,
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

#[inline]
pub(crate) unsafe fn sift_scope_refresh_parts(
    old: *const SiftScopeMetaC,
    spec: *mut CScopeBuildSpec,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut c_void,
    stats: *mut sift_abi::HostScopeBuildStats,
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

#[inline]
pub(crate) unsafe fn sift_scope_refresh_dirty(
    old: *const SiftScopeMetaC,
    spec: *mut CScopeBuildSpec,
    pm: *mut SiftScopePairMapC,
    dirty: *const c_void,
    nd: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut c_void,
    stats: *mut sift_abi::HostScopeBuildStats,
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

#[inline]
pub(crate) unsafe fn sift_pck2_exact(sec: *const SiftScopeSectionC) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_core::sift_pck2_exact(sec) }
}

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
