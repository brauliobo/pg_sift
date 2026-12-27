//! Shared C-leaf `extern "C"` declarations and direct Rust adapters for scope runtime
//! (`am_rt`, `bridge_rt`, `build_rt`, `refresh_main_rt`, `build_fused_rt`, `build_par_rt`).

#![allow(private_interfaces)]

pub(crate) mod calls;
pub(crate) use crate::f2::preagg::pdl::derived_am::sift_derived_refresh_mode;
pub(crate) use crate::scope::store::pg::sift_pg_dsa_get_addr;
pub(crate) use crate::scope::store::pg::sift_pg_fsm_note_orphans;
pub(crate) use crate::scope::store::pg::sift_pg_horizon_vac_begin;
pub(crate) use crate::scope::store::pg::sift_pg_mcxt_create_exact;
pub(crate) use crate::scope::store::pg::sift_pg_part_open_desc;
pub(crate) use crate::scope::store::pg::sift_pg_part_read_sec;
pub(crate) use crate::scope::store::pg::sift_pg_plan_cache_get;
pub(crate) use crate::scope::store::pg::sift_pg_rel_is_index;
pub(crate) use crate::scope::store::pg::sift_pg_rel_locator;
pub(crate) use crate::scope::store::pg::sift_pg_rel_oid;
pub(crate) use crate::scope::store::pg::sift_pg_scope_njournals;
pub(crate) use crate::scope::store::pg::sift_pg_scope_spec_at;
pub(crate) use crate::scope::store::pg::sift_pg_snap_unregister;
pub(crate) use crate::scope::store::pg::sift_pg_temp_file_limit;
pub(crate) use crate::scope::store::pg::sift_pg_uncommitted_track_part_guard;
pub(crate) use crate::scope::store::pg::sift_pg_w4_scope_am_options;
pub(crate) use crate::scope::store::pg::sift_pg_w4_table_close_nolock;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_bridge_cv_cancel;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_col_meta_ro_compat;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_derived_identity;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_derived_ledger_read;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_derived_note_unusable;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_derived_scope_root;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_err_budget_small;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_index_info_read;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_journals_validate;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_lock_heap_nowait;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_part_blocks_add;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_part_blocks_init;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_plan_ensure_hydrated;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_plan_has_l0;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_plan_memo_ctx;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_rel_is_tbl_am;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_scope_resolve_start;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_scope_take;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_unlock_heap;
pub(crate) use crate::scope::store::pg::sift_pg_w6a_validate_index_shape;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_alloc_huge;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_buffile_close;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_buffile_create_fs;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_buffile_create_temp;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_buffile_delete_fs;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_buffile_open_fs;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_build_stats_ptr;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_commit_scope_move;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_crc32c_step;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_current_resowner;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_fsm_reclaim;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_granule_progress;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_index_close_share;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_index_open_share;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_is_autovacuum;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_is_in_parallel_mode;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_latest_snapshot;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_limit_build_mem_min;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_limit_granule_rows;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_log_refresh_fallback;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_lz4r_open;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_lz4w_finish;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_lz4w_init;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_maint_request_refresh;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_manifest_read_scopes;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_max_par_maint_workers;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_mcxt_set_parent;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_note_stat;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_opt_stream_v2_allowed;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_pace_pay;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_par_barrier_event;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_par_enter;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_par_launch;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_par_setup;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_par_worker_num;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_par_worker_reg_exit;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_pool_detach_register;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_progress_incr_part_done;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_progress_par_incr_part;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_progress_set_parts_total;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_rel_uses_local_bufs;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_repalloc_huge;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_scan_progress;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_scope_keystores;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_settled_manifest;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_sfs_attach;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_sfs_init;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_table_open_fact_nowait;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_tbl_flush_and_fold;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_top_xact_mcxt;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_transform_repoint;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_try_settled_manifest;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_tx_snapshot;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_unreg_snap_owner;
pub(crate) use crate::scope::store::pg::sift_pg_w6b_vacuum_delay_point;

use core::ffi::{c_char, c_void};

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::f2::cube::abi::{
    SiftScopeL2RootC, SiftScopeMergeJobC, SiftScopeMetaC, SiftScopePairMapC,
    SiftScopeParMergePlanC, SiftScopePartMapEntryC, SiftScopePartSwapC, SiftScopeSectionC,
    SiftScopeShapeC, SiftScopeWriteC, StringInfoDataC, sift_f2a_bytes_read, sift_f2a_scope_part_at,
    sift_f2a_scope_root_at, sift_f2a_scope_write,
};
use crate::f2::cube::pairmap::sift_rs_f2a_spm_free;
use crate::host::sift_mem_budget_bytes;
use crate::host::sift_mem_delete_release;
use crate::host::sift_mem_end;
use crate::host::sift_mem_init_sub;
use crate::host::sift_mem_raw_bytes;
use crate::host::sift_mem_trim_os;
use crate::host::sift_mem_used;
use crate::host::sift_par_barrier_finish;
use crate::host::sift_par_barrier_join;
use crate::host::sift_par_barrier_leave;
use crate::host::sift_progress_build;
use crate::host::sift_progress_build_count;
use crate::host::sift_progress_build_end;
use crate::host::sift_progress_build_inputs;
use crate::host::sift_progress_build_unit;
use crate::host::sift_progress_checkpoint;
use crate::host::sift_progress_in_build;
use crate::shared::SiftPartDesc;
use sift_pg_base::pg::frame::pg_rs_call;

use crate::scope::store::abi::CDerivedBuild;
use crate::scope::store::abi::CDerivedLedger;
use crate::scope::store::abi::CDerivedLinkHeader;
use crate::scope::store::abi::CDerivedRecord;
use crate::scope::store::abi::CMemTracker;
use crate::scope::store::abi::CScopeBuildSpec;
use crate::scope::store::abi::CScopeStorageFull;
use crate::scope::store::pg_leaf::sift_pg_derived_append;
use crate::scope::store::pg_leaf::sift_pg_stringinfo_init;
use core::sync::atomic::{AtomicU64, Ordering, fence};

#[inline]
pub(crate) unsafe fn sift_pg_w5b_part_l0_head(rel: *mut HostRel, e: *const c_void) -> u32 {
    let mut tv: crate::shared::CSiftPartTailView = unsafe { core::mem::zeroed() };
    unsafe { sift_part_tail_read(rel, e, &mut tv) };
    tv.l0_head
}

#[inline]
pub(crate) unsafe fn sift_pg_w5b_part_open(
    rel: *mut HostRel,
    blk: u32,
    part_gen: u64,
    out: *mut *mut sift_pg_col::host::types::CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::scope::store::pg_leaf::sift_pg_part_open(rel, blk, part_gen, 0, out, err) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6a_fsm_release(
    index: *mut HostRel,
    ext: *const c_void,
    n: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::scope::store::types::sift_pg_fsm_release(index, ext.cast(), n, 0, err) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_meta_resolve_minor(rel: *mut HostRel) -> i32 {
    i32::from(unsafe { sift_meta_resolve_minor(rel) })
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_mem_init_maint(
    mem: *mut CMemTracker,
    name: *const c_char,
    cx: *mut HostMemCtx,
) {
    unsafe { sift_mem_init(mem.cast(), name, cx, false, 2, 1, 1) };
}

#[inline]
pub(crate) fn sift_pg_w6b_write_barrier() {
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
    unsafe { crate::scope::store::cow::api::sift_lz4r_close(r) };
}

#[inline]
pub(crate) fn sift_pg_w6b_build_span(
    total: u32,
    who: i32,
    np: i32,
    first_out: &mut u32,
    end_out: &mut u32,
) {
    let (tot, w, n) = (u64::from(total), who as u64, np as u64);
    let size = tot / n;
    let extra = tot % n;
    let first = size * w + extra.min(w);
    let end = first + size + u64::from(w < extra);
    *first_out = first as u32;
    *end_out = end as u32;
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_part_is_packed_or_remote(
    part: *const sift_pg_col::host::types::CSiftPart,
) -> bool {
    let base = part.cast::<u8>();
    unsafe { *base.add(172) != 0 || !(*base.add(176).cast::<*const c_void>()).is_null() }
}

#[inline]
pub(crate) fn sift_pg_w6b_maint_stage(phase: i32, s: i32, n: i32) {
    sift_maint_stage(phase, s as u64, n as u64);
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
pub(crate) fn sift_pg_w6b_note_dirty(nkeys: u32, nmembers: u32) {
    unsafe { sift_pg_w6b_note_stat(2, u64::from(nkeys), u64::from(nmembers), core::ptr::null()) };
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
#[inline]
pub(crate) fn sift_pg_w6b_note_rebuilt_parts(n: u64) {
    unsafe { sift_pg_w6b_note_stat(3, n, 0, core::ptr::null()) };
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
#[inline]
pub(crate) fn sift_pg_w6b_note_folded_rows(n: u64) {
    unsafe { sift_pg_w6b_note_stat(4, n, 0, core::ptr::null()) };
}

#[inline]
pub(crate) fn sift_pg_w6b_note_granule_visits(n: u64) {
    unsafe { sift_pg_w6b_note_stat(5, n, 0, core::ptr::null()) };
}

#[inline]
pub(crate) fn sift_pg_w6b_note_par_workers(n: i32) {
    unsafe { sift_pg_w6b_note_stat(6, n as u64, 0, core::ptr::null()) };
}

#[inline]
pub(crate) fn sift_pg_w6b_clear_internal_rebuild_reason() {
    unsafe { sift_pg_w6b_note_stat(7, 0, 0, core::ptr::null()) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6a_note_full_build(kind: *const c_char, rebuilt_parts: u64) {
    unsafe { sift_pg_w6b_note_stat(8, rebuilt_parts, 0, kind) };
}

#[inline]
pub(crate) unsafe fn open_temp_mcxt(
    rel: *mut HostRel,
    name: *const c_char,
) -> (*mut HostMemCtx, *mut HostMemCtx) {
    let mut cx = core::ptr::null_mut();
    let old = unsafe {
        let cur = crate::scope::store::pg_leaf::sift_host_current_mcxt();
        pg_rs_call(rel, |eb| {
            crate::scope::store::pg_leaf::sift_pg_mcxt_create(cur, name, false, &mut cx, eb)
        });
        crate::scope::store::pg_leaf::sift_pg_mcxt_switch(cx)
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
            sift_f2a_scope_root_at(m, idx, out, eb)
        })
    };
    out
}

#[inline]
pub(crate) unsafe fn scope_part_at(
    m: *const SiftScopeMetaC,
    idx: u32,
    out: &mut SiftScopePartMapEntryC,
) -> *const SiftScopePartMapEntryC {
    unsafe {
        pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_f2a_scope_part_at(m, idx, out, eb)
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
            sift_f2a_bytes_read(s, off, len as u64, dst, eb)
        })
    };
}

#[inline]
pub(crate) unsafe fn scope_write(sw: *mut SiftScopeWriteC, data: *const c_void, len: u64) {
    unsafe {
        pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_f2a_scope_write(sw, data, len, eb)
        })
    };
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
            >= u64::from(ndistinct) * crate::scope::store::abi::SIFT_SCOPE_PART_ALIGN_GRANS as u64
}

#[inline]
pub(crate) fn close_probe(pm: &SiftScopePairMapC) {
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
    unsafe { crate::f2::preagg::derived::demand::sift_derived_same_base(a.cast(), b.cast()) }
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
pub(crate) unsafe fn sift_pg_w6b_progress_build(rel: *mut HostRel, phase: *const c_char) {
    unsafe { sift_progress_build(rel, rel, phase) };
}

pub(crate) use crate::f2::cube::abi::externs::refresh::sift_f2a_bld_progress_phase as sift_pg_w6b_progress_build_phase;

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
    cx: *mut HostMemCtx,
    budget: u64,
) {
    unsafe { sift_mem_init_sub(mem, name, cx, false, budget as usize) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_mem_end(mem: *mut CMemTracker) {
    unsafe { sift_mem_end(mem) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_mem_used(mem: *mut CMemTracker) -> usize {
    unsafe { sift_mem_used(mem) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_mem_delete_release(cx: *mut HostMemCtx) {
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
    unsafe { sift_par_barrier_join(m.cast(), b, pcxt) };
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

pub(crate) use crate::scope::store::pg_leaf::sift_pg_manifest_new_gen as sift_pg_w6b_manifest_new_gen;

#[inline]
pub(crate) unsafe fn sift_pg_w6b_si_init_w6b(d: *mut StringInfoDataC) {
    unsafe {
        pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_pg_stringinfo_init(d.cast(), eb)
        })
    };
}

#[inline]
pub(crate) unsafe fn sift_pg_w5b_unregister_snapshot(snap: *mut sift_abi::HostSnap) {
    unsafe { sift_pg_snap_unregister(snap) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w6a_uncommitted_track(
    guard: *mut sift_abi::HostBuildGuard,
    part: *const SiftPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_uncommitted_track_part_guard(guard, part.cast(), err) }
}

#[inline]
pub(crate) fn sift_pg_w6b_mem_pool_cap(budget: u64, div: i32) -> usize {
    let share = budget / (div.max(1) as u64);
    share
        .min(((crate::scope::store::MAX_ALLOC_SIZE / 2) - 1) as u64)
        .max(sift_abi::pg::BLCKSZ as u64) as usize
}

#[inline]
pub(crate) unsafe fn sift_pg_w6b_gate(gate_id: i32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::scope::store::types::sift_pg_f2_gate(if gate_id == 0 { 5 } else { 6 }, err) }
}

pub(crate) use crate::scope::store::pg::sift_pg_part_move_tail as sift_pg_w6b_part_move_tail;

pub(crate) use crate::scope::store::rt::calls::*;

pub(crate) use crate::host::sift_horizon_vacuum_read_end as sift_pg_horizon_vac_end;
pub(crate) use crate::host::sift_horizon_vacuum_read_end as sift_pg_w4_horizon_end;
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
