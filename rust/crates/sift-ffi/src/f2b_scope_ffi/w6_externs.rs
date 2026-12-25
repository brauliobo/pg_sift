//! Shared C-leaf `extern "C"` declarations and direct Rust adapters for Wave 6
//! (`am_rt`, `bridge_rt`, `build_rt`, `refresh_main_rt`, `build_fused_rt`, `build_par_rt`).

#![allow(private_interfaces)]

pub(crate) use super::pg_host::{
    sift_pg_dsa_get_addr, sift_pg_fsm_note_orphans, sift_pg_horizon_vac_begin,
    sift_pg_mcxt_create_exact, sift_pg_part_move_tail, sift_pg_part_open_desc,
    sift_pg_part_read_sec, sift_pg_plan_cache_get, sift_pg_rel_is_index, sift_pg_rel_locator,
    sift_pg_rel_oid, sift_pg_scope_njournals, sift_pg_scope_spec_at, sift_pg_snap_unregister,
    sift_pg_temp_file_limit, sift_pg_uncommitted_track_part_guard, sift_pg_w4_scope_am_options,
    sift_pg_w4_table_close_nolock, sift_pg_w6a_bridge_cv_cancel, sift_pg_w6a_col_meta_ro_compat,
    sift_pg_w6a_derived_identity, sift_pg_w6a_derived_ledger_read,
    sift_pg_w6a_derived_note_unusable, sift_pg_w6a_derived_scope_root,
    sift_pg_w6a_err_budget_small, sift_pg_w6a_index_info_read, sift_pg_w6a_journals_validate,
    sift_pg_w6a_lock_heap_nowait, sift_pg_w6a_part_blocks_add, sift_pg_w6a_part_blocks_init,
    sift_pg_w6a_plan_ensure_hydrated, sift_pg_w6a_plan_has_l0, sift_pg_w6a_plan_memo_ctx,
    sift_pg_w6a_rel_is_tbl_am, sift_pg_w6a_scope_resolve_start, sift_pg_w6a_scope_take,
    sift_pg_w6a_unlock_heap, sift_pg_w6a_validate_index_shape, sift_pg_w6b_alloc_huge,
    sift_pg_w6b_buffile_close, sift_pg_w6b_buffile_create_fs, sift_pg_w6b_buffile_create_temp,
    sift_pg_w6b_buffile_delete_fs, sift_pg_w6b_buffile_open_fs, sift_pg_w6b_build_stats_ptr,
    sift_pg_w6b_commit_scope_move, sift_pg_w6b_crc32c_step, sift_pg_w6b_current_resowner,
    sift_pg_w6b_fsm_reclaim, sift_pg_w6b_granule_progress, sift_pg_w6b_index_close_share,
    sift_pg_w6b_index_open_share, sift_pg_w6b_is_autovacuum, sift_pg_w6b_is_in_parallel_mode,
    sift_pg_w6b_latest_snapshot, sift_pg_w6b_limit_build_mem_min, sift_pg_w6b_limit_granule_rows,
    sift_pg_w6b_log_refresh_fallback, sift_pg_w6b_lz4r_open, sift_pg_w6b_lz4w_finish,
    sift_pg_w6b_lz4w_init, sift_pg_w6b_maint_request_refresh, sift_pg_w6b_manifest_read_scopes,
    sift_pg_w6b_max_par_maint_workers, sift_pg_w6b_mcxt_set_parent, sift_pg_w6b_note_stat,
    sift_pg_w6b_opt_stream_v2_allowed, sift_pg_w6b_pace_pay, sift_pg_w6b_par_barrier_event,
    sift_pg_w6b_par_enter, sift_pg_w6b_par_launch, sift_pg_w6b_par_setup,
    sift_pg_w6b_par_worker_num, sift_pg_w6b_par_worker_reg_exit, sift_pg_w6b_phase_visit,
    sift_pg_w6b_pool_detach_register, sift_pg_w6b_progress_incr_part_done,
    sift_pg_w6b_progress_par_incr_part, sift_pg_w6b_progress_set_parts_total,
    sift_pg_w6b_rel_uses_local_bufs, sift_pg_w6b_repalloc_huge, sift_pg_w6b_scan_progress,
    sift_pg_w6b_scope_keystores, sift_pg_w6b_settled_manifest, sift_pg_w6b_sfs_attach,
    sift_pg_w6b_sfs_init, sift_pg_w6b_table_open_fact_nowait, sift_pg_w6b_tbl_flush_and_fold,
    sift_pg_w6b_top_xact_mcxt, sift_pg_w6b_transform_repoint, sift_pg_w6b_try_settled_manifest,
    sift_pg_w6b_tx_snapshot, sift_pg_w6b_unreg_snap_owner, sift_pg_w6b_vacuum_delay_point,
};
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_am::sift_derived_refresh_mode;

use core::ffi::{c_char, c_void};

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::f2a_cube_ffi::abi::{
    SiftScopeL2RootC, SiftScopeMemberSpanC, SiftScopeMergeJobC, SiftScopeMetaC, SiftScopePairMapC,
    SiftScopeParMergePlanC, SiftScopePartMapEntryC, SiftScopePartSwapC, SiftScopeSectionC,
    SiftScopeShapeC, SiftScopeWriteC, StringInfoDataC, sift_f2a_bytes_read,
    sift_f2a_l2_month_dir_off, sift_f2a_scope_part_at, sift_f2a_scope_root_at,
    sift_f2a_scope_write,
};
use crate::f2a_cube_ffi::pairmap::sift_rs_f2a_spm_free;
use crate::r3_core_ffi::memtrack::{
    sift_mem_budget_bytes, sift_mem_delete_release, sift_mem_end, sift_mem_init_sub,
    sift_mem_raw_bytes, sift_mem_trim_os, sift_mem_used,
};
use crate::r3_core_ffi::parbuild::{
    sift_par_barrier_finish, sift_par_barrier_join, sift_par_barrier_leave,
};
use crate::r3_core_ffi::progress_ops::{
    sift_progress_build, sift_progress_build_count, sift_progress_build_end,
    sift_progress_build_inputs, sift_progress_build_phase, sift_progress_build_unit,
    sift_progress_checkpoint, sift_progress_in_build,
};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::cfg_structs::CScopeSpec;
use super::pack_open::CSiftManifestScopeRef;
use super::pg_leaf::{sift_pg_derived_append, sift_pg_manifest_new_gen, sift_pg_stringinfo_init};
use super::store_structs::CManifestRead;
use super::w5a_structs::CPlanSnapshot;
use super::w6_structs::{
    CDerivedBuild, CDerivedLedger, CDerivedLinkHeader, CDerivedRecord, CExtVec, CMemTracker,
    CPartMove, CScopeBuildSpec, CScopeOptions, CScopeStorageFull,
};
use core::sync::atomic::{AtomicU64, Ordering, fence};

#[inline]
pub(crate) unsafe fn sift_pg_w5b_part_l0_head(rel: *mut c_void, e: *const c_void) -> u32 {
    let mut tv: crate::f2d_storage_ffi::abi_structs::CSiftPartTailView =
        unsafe { core::mem::zeroed() };
    unsafe { sift_part_tail_read(rel, e, &mut tv) };
    tv.l0_head
}

#[inline]
pub(crate) unsafe fn sift_pg_w5b_part_open(
    rel: *mut c_void,
    blk: u32,
    part_gen: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::pg_leaf::sift_pg_part_open(rel, blk, part_gen, 0, out, err) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6a_fsm_release(
    index: *mut c_void,
    ext: *const c_void,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::store_structs::sift_pg_fsm_release(index, ext.cast(), n, 0, err) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_meta_resolve_minor(rel: *mut c_void) -> i32 {
    i32::from(unsafe { sift_meta_resolve_minor(rel) })
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_mem_init_maint(
    mem: *mut CMemTracker,
    name: *const c_char,
    cx: *mut c_void,
) {
    unsafe { sift_mem_init(mem.cast(), name, cx, false, 2, 1, 1) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_write_barrier() {
    fence(Ordering::Release);
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_atomic_u64_init(p: *mut u64, v: u64) {
    unsafe { (*p.cast::<AtomicU64>()).store(v, Ordering::Relaxed) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_atomic_u64_read(p: *mut u64) -> u64 {
    unsafe { (*p.cast::<AtomicU64>()).load(Ordering::Relaxed) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_atomic_u64_fetch_add(p: *mut u64, v: u64) -> u64 {
    unsafe { (*p.cast::<AtomicU64>()).fetch_add(v, Ordering::SeqCst) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_atomic_u64_write(p: *mut u64, v: u64) {
    unsafe { (*p.cast::<AtomicU64>()).store(v, Ordering::Relaxed) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_lz4r_close(r: *mut c_void) {
    unsafe { super::scope_cow_api::sift_lz4r_close(r) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_build_span(
    total: u32,
    who: i32,
    np: i32,
    first_out: *mut u32,
    end_out: *mut u32,
) {
    let (tot, w, n) = (u64::from(total), who as u64, np as u64);
    let size = tot / n;
    let extra = tot % n;
    let first = size * w + extra.min(w);
    let end = first + size + u64::from(w < extra);
    unsafe {
        *first_out = first as u32;
        *end_out = end as u32;
    }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_part_is_packed_or_remote(part: *const c_void) -> bool {
    let base = part.cast::<u8>();
    unsafe { *base.add(172) != 0 || !(*base.add(176).cast::<*const c_void>()).is_null() }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_maint_stage(phase: i32, s: i32, n: i32) {
    unsafe { sift_maint_stage(phase, s as u64, n as u64) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_scope_note(mode: *const c_char, built: bool) {
    unsafe { sift_pg_w6b_note_stat(0, u64::from(built), 0, mode) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_note_fallback_reason(reason: *const c_char) {
    unsafe { sift_pg_w6b_note_stat(1, 0, 0, reason) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_note_dirty(nkeys: u32, nmembers: u32) {
    unsafe { sift_pg_w6b_note_stat(2, u64::from(nkeys), u64::from(nmembers), core::ptr::null()) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_note_rebuilt_parts(n: u64) {
    unsafe { sift_pg_w6b_note_stat(3, n, 0, core::ptr::null()) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_note_folded_rows(n: u64) {
    unsafe { sift_pg_w6b_note_stat(4, n, 0, core::ptr::null()) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_note_granule_visits(n: u64) {
    unsafe { sift_pg_w6b_note_stat(5, n, 0, core::ptr::null()) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_note_par_workers(n: i32) {
    unsafe { sift_pg_w6b_note_stat(6, n as u64, 0, core::ptr::null()) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_clear_internal_rebuild_reason() {
    unsafe { sift_pg_w6b_note_stat(7, 0, 0, core::ptr::null()) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6a_note_full_build(kind: *const c_char, rebuilt_parts: u64) {
    unsafe { sift_pg_w6b_note_stat(8, rebuilt_parts, 0, kind) };
}

#[inline]
pub(crate) unsafe fn open_temp_mcxt(
    rel: *mut c_void,
    name: *const c_char,
) -> (*mut c_void, *mut c_void) {
    let mut cx: *mut c_void = core::ptr::null_mut();
    let old = unsafe {
        let cur = super::pg_leaf::sift_host_current_mcxt();
        pg_rs_call(rel, |eb| {
            super::pg_leaf::sift_pg_mcxt_create(cur.cast(), name, false, &mut cx, eb)
        });
        super::pg_leaf::sift_pg_mcxt_switch(cx)
    };
    (cx, old)
}

#[inline]
pub(crate) unsafe fn spm_free(pm: *mut SiftScopePairMapC) {
    if !pm.is_null() {
        unsafe { pg_rs_call(core::ptr::null_mut(), |eb| sift_rs_f2a_spm_free(pm, eb)) };
    }
}

#[inline]
pub(crate) unsafe fn scope_root_at(
    m: *const SiftScopeMetaC,
    idx: u32,
    out: *mut SiftScopeL2RootC,
) -> *const SiftScopeL2RootC {
    unsafe {
        pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_f2a_scope_root_at(m.cast(), idx, out, eb)
        })
    };
    out
}

#[inline]
pub(crate) unsafe fn scope_part_at(
    m: *const SiftScopeMetaC,
    idx: u32,
    out: *mut SiftScopePartMapEntryC,
) -> *const SiftScopePartMapEntryC {
    unsafe {
        pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_f2a_scope_part_at(m.cast(), idx, out, eb)
        })
    };
    out
}

#[inline]
pub(crate) unsafe fn scope_bytes_read(
    s: *const SiftScopeSectionC,
    off: u64,
    len: usize,
    dst: *mut c_void,
) {
    unsafe {
        pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_f2a_bytes_read(s.cast(), off, len as u64, dst, eb)
        })
    };
}

#[inline]
pub(crate) unsafe fn scope_write(sw: *mut SiftScopeWriteC, data: *const c_void, len: u64) {
    unsafe {
        pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_f2a_scope_write(sw.cast(), data, len, eb)
        })
    };
}

#[inline]
pub(crate) unsafe fn scope_l2_month_dir_off(r: *const SiftScopeL2RootC) -> u64 {
    unsafe { sift_f2a_l2_month_dir_off(r) }
}

#[inline]
pub(crate) const fn scope_rebuild_cost(
    dirty_granules: u64,
    live_granules: u64,
    dirty_chunks: u32,
    chunks: u32,
) -> bool {
    chunks > 0 && 4 * dirty_granules > 3 * live_granules && 4 * dirty_chunks >= 3 * chunks
}

#[inline]
pub(crate) unsafe fn parts_allow_part_align(
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
) -> bool {
    if part_ids.is_null() || nparts == 0 {
        return false;
    }
    let (mut total_grans, mut ndistinct, mut prev) = (0u64, 0u32, 0u64);
    for i in 0..nparts as usize {
        total_grans += u64::from(unsafe { (*parts.add(i)).ngranules });
        let pid = unsafe { *part_ids.add(i) };
        if pid != 0 && pid != prev {
            prev = pid;
            ndistinct += 1;
        }
    }
    ndistinct <= 8
        || total_grans
            >= u64::from(ndistinct) * super::w6_structs::SIFT_SCOPE_PART_ALIGN_GRANS as u64
}

#[inline]
pub(crate) unsafe fn close_probe(pm: &SiftScopePairMapC) {
    if !pm.probe.is_null() {
        let close_fn = unsafe {
            *(pm.probe
                .cast::<u8>()
                .add(56)
                .cast::<Option<unsafe extern "C" fn(*mut c_void)>>())
        };
        let arg = unsafe { *(pm.probe.cast::<*mut c_void>()) };
        if let Some(f) = close_fn {
            unsafe { f(arg) };
        }
    }
}

/* ---- Direct Rust wrappers replacing redundant C trampolines ---- */

#[inline]
pub(crate) unsafe fn sift_pg_w6a_derived_same_base(
    a: *const CDerivedLinkHeader,
    b: *const CDerivedLinkHeader,
) -> bool {
    unsafe {
        crate::f2c_preagg_derived_ffi::derived_demand_ffi::sift_derived_same_base(
            a.cast(),
            b.cast(),
        )
    }
}

#[inline]
pub(crate) fn sift_pg_w6a_progress_build_inputs(done: u64, rem: u64) {
    sift_progress_build_inputs(done, rem);
}

#[inline]
pub(crate) fn sift_pg_w6b_budget_maint_mem() -> u64 {
    sift_mem_budget_bytes(2, 1, 1) as u64
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_progress_build(rel: *mut c_void, phase: *const c_char) {
    unsafe { sift_progress_build(rel, rel, phase) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_progress_build_phase(phase: *const c_char, total: u64) {
    unsafe { sift_progress_build_phase(phase, total) };
}

#[inline]
pub(crate) fn sift_pg_w6b_progress_build_count(a: u64, b: u64) {
    sift_progress_build_count(a, b);
}

#[inline]
pub(crate) fn sift_pg_w6b_progress_build_end() {
    sift_progress_build_end();
}

#[inline]
pub(crate) fn sift_pg_w6b_progress_in_build() -> bool {
    sift_progress_in_build()
}

#[inline]
pub(crate) fn sift_pg_w6b_progress_unit() {
    sift_progress_build_unit();
    if sift_progress_in_build() {
        sift_progress_checkpoint();
    }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_mem_init_sub(
    mem: *mut CMemTracker,
    name: *const c_char,
    cx: *mut c_void,
    budget: u64,
) {
    unsafe { sift_mem_init_sub(mem.cast(), name, cx, false, budget as usize) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_mem_end(mem: *mut CMemTracker) {
    unsafe { sift_mem_end(mem.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_mem_used(mem: *mut CMemTracker) -> usize {
    unsafe { sift_mem_used(mem.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_mem_delete_release(cx: *mut c_void) {
    unsafe { sift_mem_delete_release(cx) };
}

#[inline]
pub(crate) fn sift_pg_w6b_mem_trim_os() {
    sift_mem_trim_os();
}

#[inline]
pub(crate) fn sift_pg_w6b_mem_raw_maint() -> u64 {
    sift_mem_raw_bytes(2) as u64
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_par_barrier_join(
    m: *mut c_void,
    b: *mut c_void,
    pcxt: *mut c_void,
) {
    unsafe { sift_par_barrier_join(m.cast(), b.cast(), pcxt) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_par_barrier_finish(m: *mut c_void) {
    unsafe { sift_par_barrier_finish(m.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_par_barrier_leave(m: *mut c_void) {
    unsafe { sift_par_barrier_leave(m.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6a_derived_append(
    build: *mut CDerivedBuild,
    rec: *const CDerivedRecord,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_derived_append(build.cast(), rec.cast(), err) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_manifest_new_gen(
    rel: *mut c_void,
    n: u64,
    gen_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_manifest_new_gen(rel, n, gen_out, err) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_si_init_w6b(d: *mut StringInfoDataC) {
    unsafe {
        pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_pg_stringinfo_init(d.cast(), eb)
        })
    };
}

#[inline]
pub(crate) unsafe fn sift_pg_w5b_unregister_snapshot(
    snap: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_snap_unregister(snap) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_pg_w6a_uncommitted_track(
    guard: *mut c_void,
    part: *const SiftPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_uncommitted_track_part_guard(guard, part.cast(), err) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_mem_pool_cap(budget: u64, div: i32) -> usize {
    let share = budget / (div.max(1) as u64);
    share
        .min(((super::MAX_ALLOC_SIZE / 2) - 1) as u64)
        .max(sift_abi::pg::BLCKSZ as u64) as usize
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_gate(gate_id: i32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { super::store_structs::sift_pg_f2_gate(if gate_id == 0 { 5 } else { 6 }, err) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_part_move_tail(
    rel: *mut c_void,
    part: *const c_void,
    cut: u32,
    to: *const c_void,
    nto: i32,
    mv_out: *mut CPartMove,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_part_move_tail(rel, part, cut, to, nto, mv_out, err) }
}

#[allow(dead_code)]
unsafe extern "C" {
    pub(crate) fn sift_scope_pairs_multiset(rel: *mut c_void, sp: *const c_void) -> bool;
    pub(crate) fn sift_scope_am_owner(storage: *const CScopeStorageFull) -> *mut c_void;

    // Canonical reused PG leaves from earlier waves
    pub(crate) fn sift_maint_step_active() -> bool;
    pub(crate) fn sift_maint_step_lock_waiter() -> bool;
    pub(crate) fn sift_maint_step_bytes() -> u64;
    fn sift_part_tail_read(
        rel: *mut c_void,
        e: *const c_void,
        out: *mut crate::f2d_storage_ffi::abi_structs::CSiftPartTailView,
    );

    // W6A unique leaves
    pub(crate) fn sift_derived_record(
        ledger: *const CDerivedLedger,
        src_gen: u64,
    ) -> *const CDerivedRecord;
    pub(crate) fn sift_f2_step_budget() -> u64;
    // W6B unique leaves + direct C externs
    fn sift_meta_resolve_minor(rel: *mut c_void) -> u16;
    fn sift_mem_init(
        t: *mut c_void,
        name: *const c_char,
        cx: *mut c_void,
        own: bool,
        cls: i32,
        np: i32,
        no: i32,
    );
    fn sift_maint_stage(phase: i32, done: u64, total: u64);
    pub(crate) fn sift_f2_progress_phase(phase: i32);
    pub(crate) fn sift_maint_step_spent(budget: u64) -> bool;
    pub(crate) fn sift_maint_aux_workers(delta: i32);
    pub(crate) fn sift_par_barrier_init(b: *mut c_void);
    pub(crate) fn sift_par_barrier_arrive(m: *mut c_void, event: u32) -> bool;
    pub(crate) fn sift_par_barrier_lead(m: *mut c_void, event: u32);
    pub(crate) fn sift_par_barrier_await(m: *mut c_void, n: i32, event: u32);
    pub(crate) fn sift_par_wait(ldr: *mut c_void);
    pub(crate) fn sift_par_end(ldr: *mut c_void);
    pub(crate) fn sift_par_worker_begin(w: *mut c_void, toc: *mut c_void);
    pub(crate) fn sift_par_worker_end(w: *mut c_void);
    // C cube / pool / merge entrypoints
    pub(crate) fn sift_scope_build_key_bytes(shape: SiftScopeShapeC, timed: bool) -> usize;
    pub(crate) fn sift_scope_build_begin(
        spec: *const CScopeBuildSpec,
        pm: *mut SiftScopePairMapC,
    ) -> *mut c_void;
    pub(crate) fn sift_scope_build_end(b: *mut c_void, out: *mut c_void, stats: *mut c_void);
    pub(crate) fn sift_scope_build_ring_order(b: *mut c_void, ring_order: *mut c_void);
    pub(crate) fn sift_scope_build_add_part_owned(
        b: *mut c_void,
        part_gen: u64,
        ngranules: u32,
        part_id: u64,
    ) -> u32;
    pub(crate) fn sift_scope_build_on_granule(b: *mut c_void, src: *const c_void, gidx: u32);
    pub(crate) fn sift_scope_inline_pool_cap(cap: u64) -> u64;
    pub(crate) fn sift_topk_order_add(order: *mut c_void, cx: *mut c_void, base: u32, range: u32);
    pub(crate) fn sift_spm_member_at(pm: *const SiftScopePairMapC, i: u32) -> SiftScopeMemberSpanC;
    pub(crate) fn sift_spm_ordinal_at(pm: *const SiftScopePairMapC, idx: u64) -> u32;
    pub(crate) fn sift_scope_par_merge_plan(
        job: *mut SiftScopeMergeJobC,
        np: i32,
        plan: *mut SiftScopeParMergePlanC,
    ) -> bool;
    pub(crate) fn sift_scope_par_merge_worker(
        job: *mut SiftScopeMergeJobC,
        plan: *mut SiftScopeParMergePlanC,
        sfs: *mut c_void,
        prefix: *const c_char,
        shm: *mut c_void,
    );
    pub(crate) fn sift_scope_par_merge_finish(
        job: *mut SiftScopeMergeJobC,
        plan: *mut SiftScopeParMergePlanC,
        sfs: *mut c_void,
        prefix: *const c_char,
        shm: *mut c_void,
    );
    pub(crate) fn sift_scope_merge(job: *mut SiftScopeMergeJobC, out: *mut c_void);
    pub(crate) fn sift_scope_write_flat(arg: *mut c_void, bytes: *const c_void, len: u64);
    pub(crate) fn sift_scpool_write_cb(arg: *mut c_void, bytes: *const c_void, len: u64);
    pub(crate) fn sift_scpool_borrow(
        arg: *mut c_void,
        sec: *const SiftScopeSectionC,
        off: u64,
        len: u64,
    ) -> bool;
    pub(crate) fn sift_scpool_copy_blocks(
        pool: *mut c_void,
        lz4: *mut c_void,
        off: u64,
        len: u64,
    ) -> bool;
    pub(crate) fn sift_scope_dirty_rows(
        old: *const SiftScopeMetaC,
        pm: *mut SiftScopePairMapC,
        members: *const i64,
        nmembers: u32,
        held: *const c_void,
        nheld: u32,
        has_dsets: bool,
        out: *mut *mut c_void,
    ) -> u32;
    pub(crate) fn sift_scope_refresh_combined(
        old: *const SiftScopeMetaC,
        spec: *mut CScopeBuildSpec,
        pm: *mut SiftScopePairMapC,
        swap: *const SiftScopePartSwapC,
        dirty: *const c_void,
        nd: u32,
        src: *const c_void,
        out: *mut c_void,
        stats: *mut c_void,
    );
    pub(crate) fn sift_scope_refresh_parts(
        old: *const SiftScopeMetaC,
        spec: *mut CScopeBuildSpec,
        pm: *mut SiftScopePairMapC,
        swap: *const SiftScopePartSwapC,
        src: *const c_void,
        out: *mut c_void,
        stats: *mut c_void,
    );
    pub(crate) fn sift_scope_refresh_dirty(
        old: *const SiftScopeMetaC,
        spec: *mut CScopeBuildSpec,
        pm: *mut SiftScopePairMapC,
        dirty: *const c_void,
        nd: u32,
        src: *const c_void,
        out: *mut c_void,
        stats: *mut c_void,
    );
    pub(crate) fn sift_pck2_exact(sec: *const SiftScopeSectionC) -> bool;
    pub(crate) fn sift_pck2_overlay_pairmap(
        sec: *const SiftScopeSectionC,
        edits: *mut SiftScopePairMapC,
        changed: *const i64,
        nchanged: u32,
        nkeys: u32,
    ) -> *mut SiftScopePairMapC;
    pub(crate) fn sift_scope_stream_range(
        sw: *mut SiftScopeWriteC,
        sec: *const SiftScopeSectionC,
        off: u64,
        len: u64,
    );
}

pub(crate) use crate::r3_core_ffi::horizon::sift_horizon_vacuum_read_end as sift_pg_horizon_vac_end;
pub(crate) use crate::r3_core_ffi::horizon::sift_horizon_vacuum_read_end as sift_pg_w4_horizon_end;
pub(crate) use sift_derived_record as sift_pg_w6a_derived_record;
pub(crate) use sift_derived_refresh_mode as sift_pg_w6a_derived_refresh_mode;
pub(crate) use sift_f2_progress_phase as sift_pg_w6b_progress_phase;
pub(crate) use sift_f2_step_budget as sift_pg_w6a_f2_step_budget;
pub(crate) use sift_maint_aux_workers as sift_pg_w6b_maint_aux_workers;
pub(crate) use sift_maint_step_active as sift_pg_w6a_maint_step_active;
pub(crate) use sift_maint_step_bytes as sift_pg_w4_maint_step_bytes;
pub(crate) use sift_maint_step_bytes as sift_pg_w6a_maint_step_bytes;
pub(crate) use sift_maint_step_lock_waiter as sift_pg_w6a_maint_step_lock_waiter;
pub(crate) use sift_maint_step_spent as sift_pg_w6b_maint_step_spent;
pub(crate) use sift_par_barrier_arrive as sift_pg_w6b_par_barrier_arrive;
pub(crate) use sift_par_barrier_await as sift_pg_w6b_par_barrier_await;
pub(crate) use sift_par_barrier_init as sift_pg_w6b_par_barrier_init;
pub(crate) use sift_par_barrier_lead as sift_pg_w6b_par_barrier_lead;
pub(crate) use sift_par_end as sift_pg_w6b_par_end;
pub(crate) use sift_par_wait as sift_pg_w6b_par_wait;
pub(crate) use sift_par_worker_begin as sift_pg_w6b_par_worker_begin;
pub(crate) use sift_par_worker_end as sift_pg_w6b_par_worker_end;
pub(crate) use sift_pg_dsa_get_addr as sift_pg_w6b_dsa_get_address;
pub(crate) use sift_pg_fsm_note_orphans as sift_pg_w6b_fsm_note_orphans;
pub(crate) use sift_pg_horizon_vac_begin as sift_pg_w4_horizon_begin;
pub(crate) use sift_pg_mcxt_create_exact as sift_pg_w6b_mcxt_exact_create;
pub(crate) use sift_pg_part_open_desc as sift_pg_w5a_part_open_desc;
pub(crate) use sift_pg_part_read_sec as sift_pg_w6b_part_read_sec_alloc;
pub(crate) use sift_pg_plan_cache_get as sift_pg_w4_plan_cache_get;
pub(crate) use sift_pg_rel_is_index as sift_pg_w6a_rel_is_index;
pub(crate) use sift_pg_temp_file_limit as sift_pg_w6b_temp_file_limit;
pub(crate) use sift_pg_w4_scope_am_options as sift_pg_w6a_am_options_read;
pub(crate) use sift_scope_pairs_multiset as sift_pg_pairs_multiset;
