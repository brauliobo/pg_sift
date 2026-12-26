#![allow(unused_imports)]
//! Direct C-ABI entrypoints & `vac_run_op_try` dispatcher replacing `src/col/f2/vacuum/run.c` (989 C LOC).

#[inline]
pub(crate) unsafe fn sift_list_lookup_option(rel: *mut c_void) -> *const c_void {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::lookup_ddl::sift_list_lookup_option(rel)).cast()
    }
}
pub(crate) use crate::maint_pg_ffi::pace_crash::sift_f2_pace_pay;
pub(crate) use crate::maint_pg_ffi::pace_crash::sift_f2_pace_reset;
pub(crate) use crate::maint_pg_ffi::pace_crash::sift_f2_step_budget;
pub(crate) use crate::maint_pg_ffi::pace_crash::sift_maint_standby_blocks_tail;
pub(crate) use crate::maint_pg_ffi::pace_crash::sift_standby_safe_horizon;
pub(crate) use crate::maint_pg_ffi::pacer::sift_maint_worker_budget_bytes;
pub(crate) use crate::maint_pg_ffi::pacer::sift_pacer_should_yield;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_here_available;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_page_write_cost;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_skip;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_skip_until;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_stage;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_step_active;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_step_begin;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_step_bytes;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_step_can_write_est;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_step_end;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_step_spent;
pub(crate) use crate::maint_pg_ffi::sched::sift_maint_clean_get;
pub(crate) use crate::maint_pg_ffi::sched::sift_maint_clean_set;
pub(crate) use crate::maint_pg_ffi::step_drain::sift_maint_rel_vacuum_begin;
pub(crate) use crate::maint_pg_ffi::step_drain::sift_maint_rel_vacuum_compacted;
pub(crate) use crate::maint_pg_ffi::step_drain::sift_maint_rel_vacuum_end;
pub(crate) use crate::maint_pg_ffi::vacuum::sift_vacuum_owes;
pub(crate) use crate::maint_pg_ffi::vacuum::sift_vacuum_rewrite_budget;
pub(crate) use crate::maint_pg_ffi::vacuum::sift_vacuum_say_deferred;
pub(crate) use crate::maint_pg_ffi::vacuum::sift_vacuum_snapshot_blocked;
pub(crate) use crate::r3_core_ffi::crt::runtime::{
    sift_horizon_vacuum_read_begin, sift_part_lock_acquire,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::compact::{sift_compact_drains_l0, sift_compact_group_l0};
use crate::f2d_storage_ffi::abi::{
    CRelFileLocator, pg_alloc, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete,
    sift_f2d_mcxt_reset, sift_f2d_mcxt_switch, sift_f2d_rel_locator, sift_f2d_rel_nblocks,
    sift_f2d_top_xact_mcxt,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftCompactCut, CSiftF2Rel, CSiftF2Store, CSiftManifestRead, CSiftPartDesc, CSiftPartSpec,
    CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::compact_core_ffi::ext::sift_compact_merge_neighbours;
use crate::f2d_storage_ffi::compact_exec_ffi::CSiftCompactResult;
use crate::f2d_storage_ffi::pg_prims::{VacReadGuard, sift_f2_pg_vac_delay_point_try};
use crate::f2d_storage_ffi::prune_ffi::{sift_f2_hot_cut, sift_f2_rel_cut};
use crate::f2d_storage_ffi::vac_orch_ffi::{CSiftMaintCursor, CW14VacOp};
use crate::f2d_storage_ffi::vac_req_seal_ffi::{
    sift_f2_vac_clear_asked_rel, sift_f2_vac_seal_parts,
};
use crate::f2d_storage_ffi::vac_run_ffi::{
    CSiftMaintCleanStamp, CSiftVacRelocInputs, CSiftVacSweepInputs, CW14VacGroupIn, CW14VacPartCtx,
    sift_rs_vac_clean_and_reloc, sift_rs_vac_fold_high_cd, sift_rs_vac_hand_off,
    sift_rs_vac_run_compact_part, sift_rs_vac_run_step_body,
};
use crate::r3_col_ffi::compress::sift_colz_cctx_release;
use crate::r3_core_ffi::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::r3_core_ffi::horizon::sift_horizon_vacuum_read_end;
use crate::r3_core_ffi::memtrack::{sift_mem_release_os, sift_mem_trim_os};
use crate::r3_core_ffi::part_lock::sift_part_lock_release;
use crate::r3_core_ffi::worker::sift_worker_paced;
use crate::r3_f2_gp_ffi::del_ops_ffi::route_slab::sift_pend_del_foldable;
use crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_consolidate;
use crate::r3_f2_gp_ffi::l0_ffi::l0_api::sift_l0_slab_flush_at;
use crate::r3_f2_gp_ffi::l0_ffi::stage_api::sift_stage_flush;
use crate::r3_f2_pc_ffi::tier_vac_ffi::{
    sift_rs_vac_fsm_reusable, sift_rs_vac_index_fold_due, sift_rs_vac_rewrite_output_budget,
};
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};
use crate::tbc_rest_ffi::shm_lease::sift_lease_gen_cursor;

use super::batch_api::sift_compact_batch_stage;
use super::compact_api::sift_partition_compact_opts;
use super::pg_try::{
    CSiftCompactBatch, CSiftCompactGroup, PG_EXCLUSIVE_LOCK, PartLockGuard, SIFT_BLCKSZ,
    SIFT_PART_COMPACT, pg_try, pg_try_void, run_pg_call_out,
};
use super::plan_api::sift_compact_plan_all_cut;
use super::vac_maint_api::{
    sift_f2_compact_policy, sift_f2_fold_pages, sift_f2_maint_queue_rewrites,
    sift_f2_vac_has_high_cd, sift_f2_vac_request_compact,
};
use super::vac_par_api::{CSiftMaintWindow, sift_maint_index_window};
use super::vac_req_plan_api::{
    sift_f2_maint_request, sift_f2_vac_mode_runs_group, sift_f2_vac_plan_budget,
    sift_f2_vac_plan_partition, sift_f2_vac_planned_groups,
};

pub(crate) const SIFT_MK_SLAB_FLUSH: c_int = 1;
pub(crate) use crate::f2::storage::abi::consts::SIFT_COMPACT_FOREGROUND;
pub(crate) use crate::f2::storage::abi::consts::SIFT_MK_COMPACT_L2;
pub(crate) const SIFT_COMPACT_AUTOVACUUM: c_int = 1;
pub(crate) use crate::f2::storage::abi::consts::SIFT_COMPACT_LIGHT;
pub(crate) const SIFT_COMPACT_BACKGROUND: c_int = 3;
pub(crate) use crate::f2::storage::abi::consts::SIFT_COMPACT_TRY_JOIN;
pub(crate) const SIFT_MSTEP_DONE: c_int = 0;
pub(crate) const SIFT_MSTEP_MORE: c_int = 1;
pub(crate) const SIFT_F2_VACUUM_CLEANUP: c_int = 0;
pub(crate) const SIFT_F2_VACUUM_FULL: c_int = 2;
pub(crate) const SIFT_F2_VACUUM_MERGE_ALL: c_int = 3;
pub(crate) const SIFT_JOB_VACUUM: c_int = 4;
pub(crate) const SIFT_PHASE_WRITE: c_int = 2;
pub(crate) const SIFT_PHASE_RELOCATE: c_int = 3;
pub(crate) const SIFT_PHASE_TRUNCATE: c_int = 4;
pub(crate) use crate::f2::storage::abi::consts::SIFT_SLAB_DUE;
pub(crate) const SIFT_COL_DELTA_FOLD_MIN_PAGES: u32 = 4;
pub(crate) use crate::f2::storage::abi::consts::SIFT_COL_DELTA_FOLD_MAX_PAGES;
pub(crate) const SIFT_CDDIR_SOFT_FOLD_PAGES: u32 = 256;
pub(crate) use crate::f2::storage::abi::consts::SIFT_META_FLAG_L0_COUNT;
pub(crate) const SIFT_FSM_NCLASSES: c_int = 11;
pub(crate) const SIFT_FSM_SLAB_FIRST: u64 = 8;
pub(crate) const SIFT_PARTENTRY_HOT_ACTIVE: u16 = 1 << 4;
pub(crate) const SIFT_PARTENTRY_HAS_HOT_PART: u16 = 1 << 10;
pub(crate) const PG_INFO: c_int = 17;

/// C-ABI mirror of `SiftTailShrinkResult` (`src/core/f2/fsm/fsm.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftTailShrinkResult {
    pub pages_freed: u64,
    pub lock_skipped: bool,
    pub standby_skipped: bool,
    pub _pad: [u8; 6],
}

/// C-ABI mirror of `SiftColDeltaAnchor` (`src/core/f2/col_delta_anchor.h`, 32 bytes).
#[repr(C, align(8))]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftColDeltaAnchor {
    pub _head: [u8; 6],
    pub npages: u16,
    pub delta_head_blkno: u32,
    pub flags: u16,
    pub _tail: [u8; 18],
}

pub(crate) use crate::r3_tbl2_ffi::cd_fold::CSiftColDeltaGc;

/// C-ABI mirror of `SiftSlabDue` (`src/col/f2/del/slab.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CSiftSlabDue {
    pub state: c_int,
    pub head: u32,
    pub wait_xid: u64,
}

pub(crate) use super::rust_deps::CSiftFsmStats;

/// C-ABI mirror of `SiftColMetaPageData` (432 bytes, fields used in vacuum).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColMeta {
    pub common: [u8; 32],
    pub _pad0: u32,
    pub state_flags: u32,
    pub next_gen: u64,
    pub _pad1: u64,
    pub manifest_version: u64,
    pub _pad2: [u8; 12],
    pub high_water: u32,
    pub _pad3: u32,
    pub npartitions: u32,
    pub total_rows: u64,
    pub total_dead: u64,
    pub _pad4: [u8; 32],
    pub scope_dir_gen: u64,
    pub _pad5: [u8; 24],
    pub tier_dir_gen: u64,
    pub jrnl_blk: u32,
    pub _pad6: [u8; 44],
    pub failures_consec: u32,
    pub _pad7: [u8; 196],
    pub total_l0: u64,
}

/// C-ABI mirror of `IndexVacuumInfo` (PG 18, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CIndexVacuumInfo {
    pub index: *mut c_void,
    pub _pad0: [u8; 8],
    pub analyze_only: bool,
    pub _pad1: [u8; 3],
    pub message_level: c_int,
    pub _tail: [u8; 16],
}

/// C-ABI mirror of `IndexBulkDeleteResult` (PG 18, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CIndexBulkDeleteResult {
    pub num_pages: u32,
    pub _pad0: u32,
    pub num_index_tuples: f64,
    pub tuples_removed: f64,
    pub _tail: [u8; 16],
}

const _: () = assert!(size_of::<CSiftTailShrinkResult>() == 16);
const _: () = assert!(size_of::<CSiftColDeltaAnchor>() == 32);
const _: () = assert!(size_of::<CSiftColDeltaGc>() == 16);
const _: () = assert!(size_of::<CSiftSlabDue>() == 16);
const _: () = assert!(size_of::<CSiftFsmStats>() == 192);
const _: () = assert!(size_of::<CSiftColMeta>() == 432);
const _: () = assert!(size_of::<CIndexVacuumInfo>() == 40);
const _: () = assert!(size_of::<CIndexBulkDeleteResult>() == 40);

pub(crate) struct RunHostCtx {
    pub rel: *mut c_void,
    pub spec: *const CSiftPartSpec,
    pub e: *const CSiftPartitionEntry,
    pub horizon: u64,
    pub cut: CSiftCompactCut,
    pub cx: *mut HostMemCtx,
    pub groups: *mut CSiftCompactGroup,
    pub fold_gens: *const u64,
    pub cmode: c_int,
    pub compact: u8,
    pub keep_dead: bool,
    pub scoped: bool,
    pub l0_only: bool,
    pub info: *mut CIndexVacuumInfo,
    pub stats: *mut CIndexBulkDeleteResult,
    pub vmode: c_int,
    pub tr: *mut c_void,
    pub errctx: *mut c_void,
    pub meta_before: CSiftColMeta,
    pub pass_gen_floor: u64,
    pub budget: u64,
    pub start: i64,
    pub mr: CSiftManifestRead,
    pub backpressure: bool,
    pub vac_hold: bool,
    pub vac_read: *mut bool,
    pub window: *mut CSiftMaintWindow,
    pub meta_after: CSiftColMeta,
}

impl RunHostCtx {
    pub(crate) fn base(
        rel: *mut c_void,
        spec: *const CSiftPartSpec,
        horizon: u64,
        cut: CSiftCompactCut,
    ) -> Self {
        // SAFETY: POD zero-init for optional fields.
        unsafe {
            Self {
                rel,
                spec,
                e: ptr::null(),
                horizon,
                cut,
                cx: ptr::null_mut(),
                groups: ptr::null_mut(),
                fold_gens: ptr::null(),
                cmode: 0,
                compact: 0,
                keep_dead: false,
                scoped: false,
                l0_only: false,
                info: ptr::null_mut(),
                stats: ptr::null_mut(),
                vmode: 0,
                tr: ptr::null_mut(),
                errctx: ptr::null_mut(),
                meta_before: zeroed(),
                pass_gen_floor: 0,
                budget: 0,
                start: 0,
                mr: zeroed(),
                backpressure: false,
                vac_hold: false,
                vac_read: ptr::null_mut(),
                window: ptr::null_mut(),
                meta_after: zeroed(),
            }
        }
    }
}

unsafe extern "C" {

    pub(crate) fn sift_xid_unassignable() -> bool;

}

#[inline]
pub(crate) unsafe fn sift_manifest_read_range(
    rel: *mut c_void,
    lo: *const u8,
    hi: *const u8,
) -> CSiftManifestRead {
    unsafe {
        crate::f2::storage::compact::exec_core::drop_api::sift_manifest_read_range(rel, lo, hi)
    }
}

#[inline]
pub(crate) unsafe fn sift_manifest_read_parts(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    np_out: *mut c_int,
) -> *mut CSiftPartDesc {
    unsafe {
        crate::f2::storage::compact::exec_core::drop_api::sift_manifest_read_parts(rel, e, np_out)
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_scoped(rel: *mut c_void) -> bool {
    unsafe { crate::f2::scope::store::scope_open_rt::sift_f2_scoped(rel) }
}

#[inline]
pub(crate) unsafe fn sift_f2_scope_refresh(rel: *mut c_void) -> c_int {
    unsafe { crate::f2::scope::store::refresh_main_rt::sift_f2_scope_refresh(rel) }
}

#[inline]
pub(crate) unsafe fn sift_f2_scope_refresh_merged(rel: *mut c_void) -> c_int {
    unsafe { crate::f2::scope::store::refresh_main_rt::sift_f2_scope_refresh_merged(rel) }
}

#[inline]
pub(crate) unsafe fn sift_f2_scope_request_refresh(rel: *mut c_void) -> bool {
    unsafe { crate::f2::scope::store::ops_api::sift_f2_scope_request_refresh(rel) }
}

#[inline]
pub(crate) unsafe fn sift_f2s_bridge_needed(rel: *mut c_void) -> bool {
    unsafe { crate::f2::scope::store::bridge_rt::sift_f2s_bridge_needed(rel) }
}

#[inline]
pub(crate) unsafe fn sift_f2s_bridge_prune(rel: *mut c_void) {
    unsafe { crate::f2::scope::store::bridge_rt::sift_f2s_bridge_prune(rel) };
}

#[inline]
pub(crate) unsafe fn sift_col_track_on(rel: *mut c_void) -> bool {
    unsafe { crate::r3_f1_bm_ffi::root::rowkey::sift_col_track_on(rel) }
}

#[inline]
pub(crate) unsafe fn sift_col_open_meta(rel: *mut c_void, out: *mut CSiftColMeta) -> *mut c_void {
    (unsafe { crate::f2::storage::root::rel::meta_ops::sift_col_open_meta(rel, out.cast()) })
        .cast_mut()
        .cast()
}

#[inline]
pub(crate) unsafe fn sift_col_meta_note_ok(
    rel: *mut c_void,
    job: c_int,
    start: i64,
    is_flush: bool,
) {
    unsafe {
        crate::f2::storage::root::rel::meta_ops::sift_col_meta_note_ok(rel, job, start, is_flush)
    };
}

#[inline]
pub(crate) unsafe fn sift_f2_trace_begin(
    tr: *mut c_void,
    rel: *mut c_void,
    job: c_int,
    verbose: bool,
) {
    unsafe { crate::f2::manifest::prog_vm_rt::sift_f2_trace_begin(tr.cast(), rel, job, verbose) };
}

#[inline]
pub(crate) unsafe fn sift_f2_trace_phase(tr: *mut c_void, phase: *const c_char) {
    unsafe { crate::f2::manifest::prog_vm_rt::sift_f2_trace_phase(tr.cast_const().cast(), phase) };
}

#[inline]
pub(crate) unsafe fn sift_f2_trace_phase_total(tr: *mut c_void, phase: *const c_char, total: u64) {
    unsafe {
        crate::f2::manifest::prog_vm_rt::sift_f2_trace_phase_total(
            tr.cast_const().cast(),
            phase,
            total,
        )
    };
}

#[inline]
pub(crate) unsafe fn sift_f2_trace_step(n: i64, bytes: u64) {
    crate::f2::manifest::prog_vm_rt::sift_f2_trace_step(n, bytes);
}

#[inline]
pub(crate) unsafe fn sift_f2_trace_end(tr: *mut c_void) {
    unsafe { crate::f2::manifest::prog_vm_rt::sift_f2_trace_end(tr.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_f2_say_vacuum(
    tr: *mut c_void,
    level: c_int,
    removed: f64,
    lock_skipped: bool,
) {
    unsafe {
        crate::f2::manifest::prog_vm_rt::sift_f2_say_vacuum(
            tr.cast_const().cast(),
            level,
            removed,
            lock_skipped,
        )
    };
}
pub(crate) use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_f2v_finish_sweep_u64set, sift_f2v_is_autovac, sift_f2v_limits_cd_fold,
    sift_f2v_maint_ring_swap, sift_f2v_now_us, sift_f2v_rel_id, sift_f2v_rel_indisvalid,
    sift_f2v_rel_is_index, sift_f2v_sweep_env, sift_f2v_vac_update_costs,
};

pub(crate) use super::vac_pg_leaves::{
    sift_f2v_has_tier_or_ttl, sift_f2v_meta_read, sift_f2v_read_col_delta_anchor, sift_f2v_visit,
};

pub(crate) use super::pg_try::{sift_col_delta_fold_gens, sift_col_delta_gc};
pub(crate) use super::rust_deps::{
    sift_compact_pack_tails, sift_del_bulk, sift_f2_journal_trim, sift_f2_rel,
    sift_f2_settled_manifest, sift_f2_store_open, sift_f2_tail_rehome_settled,
    sift_f2_tail_relocate_ex, sift_f2_tier_maintain, sift_f2_track_seal_step,
    sift_fsm_meta_pool_drain, sift_fsm_quarantine_backpressure,
    sift_fsm_quarantine_backpressure_for, sift_fsm_reclaim, sift_fsm_reclaim_maintenance,
    sift_fsm_reusable_blocks, sift_fsm_stats_fast, sift_fsm_sweep_due, sift_fsm_tail_shrink,
    sift_l0_slab_due, sift_manifest_find_entry, sift_manifest_pack_due,
};

#[inline]
pub(crate) fn release_chunk() {
    sift_colz_cctx_release();
    sift_mem_trim_os();
}

unsafe fn rewrite_output_budget(spent: u64) -> u64 {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        let budget = sift_f2_step_budget();
        let cost = sift_maint_page_write_cost(ptr::null_mut(), 1);
        pg_rs_call_out(ptr::null_mut(), 0u64, |out, eb| {
            sift_rs_vac_rewrite_output_budget(budget, spent, cost, out, eb)
        })
    }
}

/// # Safety
/// Always safe to call on a PG backend.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_vac_output_budget() -> u64 {
    // SAFETY: returns remaining write budget in maintenance step or `u64::MAX`.
    unsafe {
        if sift_maint_step_active() {
            rewrite_output_budget(0)
        } else {
            u64::MAX
        }
    }
}

/// # Safety
/// Always safe to call on a PG backend.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_vac_can_rewrite(output: u64, nparts: c_int) -> bool {
    // SAFETY: checks whether estimated write cost fits in step budget.
    unsafe {
        let pages = output.div_ceil(SIFT_BLCKSZ as u64) + 1;
        sift_maint_step_can_write_est(
            sift_f2_step_budget(),
            sift_maint_page_write_cost(ptr::null_mut(), pages),
            nparts == 1,
        )
    }
}

/// Internal raw helper shared by `vac_req_plan_api.rs` and `sift_f2_fold_due`.
///
/// # Safety
/// `rel` must be a valid open `Relation`.
pub(crate) unsafe fn sift_f2_fold_due_raw(
    rel: *mut c_void,
    npages: u32,
    flags: u16,
    bytes: u64,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        let (mut max_pages, mut _fb, mut _l0) = (0u32, 0u64, 0u32);
        sift_f2v_limits_cd_fold(&mut max_pages, &mut _fb, &mut _l0);
        if !sift_f2v_rel_is_index(rel) {
            return npages >= SIFT_COL_DELTA_FOLD_MAX_PAGES
                || (npages >= SIFT_COL_DELTA_FOLD_MIN_PAGES
                    && u64::from(npages) * (SIFT_BLCKSZ as u64) * 64 >= bytes);
        }
        let share = bytes / ((SIFT_BLCKSZ as u64) * 8);
        let cap = (2 * u64::from(SIFT_COL_DELTA_FOLD_MAX_PAGES)).max(share);
        let idx_max = cap.min(u64::from(max_pages)) as u32;
        let ceiling = SIFT_CDDIR_SOFT_FOLD_PAGES.min(max_pages).min(idx_max);
        pg_rs_call_out(rel, false, |due, eb| {
            sift_rs_vac_index_fold_due(
                npages,
                flags,
                bytes,
                ceiling,
                SIFT_COL_DELTA_FOLD_MIN_PAGES,
                due,
                eb,
            )
        })
    }
}

/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_fold_due(
    rel: *mut c_void,
    anchor: CSiftColDeltaAnchor,
    bytes: u64,
) -> bool {
    // SAFETY: forwards to `sift_f2_fold_due_raw`.
    unsafe { sift_f2_fold_due_raw(rel, u32::from(anchor.npages), anchor.flags, bytes) }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants.
pub(crate) unsafe fn sift_f2_vac_stage_chunk(
    batch: *mut CSiftCompactBatch,
    source: *mut c_void,
    n: c_int,
) -> u64 {
    // SAFETY: stages chunk and releases zstd/OS memory.
    unsafe {
        let written = sift_compact_batch_stage(batch, source, n);
        release_chunk();
        written
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_vac_compact_group(
    rel: *mut c_void,
    spec: *const CSiftPartSpec,
    e: *const CSiftPartitionEntry,
    gens: *const u64,
    ngens: c_int,
    action: c_int,
    keep_level: bool,
    keep_dead: bool,
    scoped: bool,
    horizon: u64,
    cut: CSiftCompactCut,
    cx: *mut HostMemCtx,
    res: *mut CSiftCompactResult,
    progress: *mut bool,
) -> bool {
    // SAFETY: runs `sift_partition_compact_opts` in `cx` (or temporary context) and updates `progress`.
    unsafe {
        let tmp = if cx.is_null() {
            sift_mem_allocset_create(sift_f2d_current_mcxt(), c"sift vacuum compaction".as_ptr())
        } else {
            ptr::null_mut()
        };
        let old = sift_f2d_mcxt_switch(if !cx.is_null() { cx } else { tmp });
        let ok = sift_partition_compact_opts(
            rel,
            (*e).part_id,
            (*e).key_lo.as_ptr(),
            gens,
            ngens,
            spec,
            cut,
            horizon,
            action,
            keep_level,
            keep_dead,
            scoped,
            res,
        );
        if ok && !progress.is_null() {
            let r = &*res;
            *progress |= r.promoted
                || r.dead_dropped > 0
                || r.aborted_dropped > 0
                || (r.nparts_out > 0 && r.nparts_out < ngens);
        }
        sift_f2d_mcxt_switch(old);
        if !tmp.is_null() {
            sift_f2d_mcxt_delete(tmp);
            if ok {
                release_chunk();
            }
        } else if !ok {
            sift_f2d_mcxt_reset(cx);
        }
        ok
    }
}

pub(crate) use super::vac_run_ops::vac_run_op_try;

pub(crate) use super::vac_run_clean::{
    sift_compact_foreground, sift_f2_vac_fold_high_cd, sift_f2_vac_shrink_tail,
};

/// Caller upholds PostgreSQL C-ABI invariants.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_vac_compact_partition(
    rel: *mut c_void,
    spec: *const CSiftPartSpec,
    e: *const CSiftPartitionEntry,
    horizon: u64,
    cut: CSiftCompactCut,
    cx: *mut HostMemCtx,
    budget: u64,
    written: *mut u64,
    paced: *const super::vac_maint_api::CSiftMaintClaim,
    all: bool,
    l0_only: bool,
    keep_dead: bool,
    compact: u8,
    progress: *mut bool,
) -> c_int {
    // SAFETY: zero live `Drop` locals across `pg_rs_call`.
    unsafe {
        let mut np: c_int = 0;
        let mut ngroups: c_int = 0;
        let parts = sift_manifest_read_parts(rel, e, &mut np);
        let mut settle_deltas = false;
        let mode = if !paced.is_null() {
            if (*paced).kind == SIFT_MK_COMPACT_L2 {
                SIFT_COMPACT_BACKGROUND
            } else {
                SIFT_COMPACT_LIGHT
            }
        } else if sift_f2v_is_autovac() {
            SIFT_COMPACT_AUTOVACUUM
        } else {
            SIFT_COMPACT_FOREGROUND
        };
        let spent = if sift_maint_step_active() {
            sift_maint_step_bytes()
        } else {
            0
        };
        let full_budget = sift_f2_vac_plan_budget(budget);
        let plan_budget = if spent > 0 {
            full_budget.min(rewrite_output_budget(spent))
        } else {
            full_budget
        };
        let groups = if all {
            sift_compact_plan_all_cut(
                parts,
                np,
                sift_maint_worker_budget_bytes(4, 1) as u64,
                &cut,
                &mut ngroups,
            )
        } else {
            sift_f2_vac_plan_partition(
                rel,
                spec,
                e,
                parts,
                np,
                horizon,
                cut,
                keep_dead,
                mode,
                compact,
                plan_budget,
                &mut ngroups,
                &mut settle_deltas,
                !paced.is_null() && (*paced).part_id != 0,
            )
        };
        if !all
            && ngroups == 0
            && plan_budget < full_budget
            && sift_f2_vac_planned_groups(
                rel,
                spec,
                e,
                horizon,
                cut,
                keep_dead,
                mode,
                compact,
                ptr::null_mut(),
                ptr::null_mut(),
            ) > 0
        {
            return SIFT_MSTEP_MORE;
        }
        if ngroups == 0
            && settle_deltas
            && !l0_only
            && !sift_maint_step_spent(sift_f2_step_budget())
        {
            let _ = sift_col_delta_gc(rel, (*e).part_id, (*e).key_lo.as_ptr(), horizon);
        }
        let (mut _mp, mut _fb, mut l0_max) = (0u32, 0u64, 0u32);
        sift_f2v_limits_cd_fold(&mut _mp, &mut _fb, &mut l0_max);
        let dead_scale = sift_f2_compact_policy(rel).dead_scale;
        let gs = pg_alloc(
            ptr::null_mut(),
            (ngroups.max(1) as usize) * size_of::<CW14VacGroupIn>(),
            true,
        )
        .cast::<CW14VacGroupIn>();
        for k in 0..ngroups.max(0) as usize {
            let g = groups.add(k);
            *gs.add(k) = CW14VacGroupIn {
                output_bytes: (*g).output_bytes,
                n: (*g).n,
                is_join: (*g).join,
                keep_level: (*g).keep_level,
                runs_in_mode: sift_f2_vac_mode_runs_group(mode, parts, np, g),
                drains_l0: sift_compact_drains_l0(
                    parts.cast(),
                    np,
                    g.cast(),
                    c_int::from((*e).l0_count),
                    keep_dead,
                    dead_scale,
                ),
                is_l0_group: sift_compact_group_l0(parts.cast(), np, g.cast(), false, 0.0),
                _pad: [0; 3],
            };
        }
        let mut hctx = RunHostCtx::base(rel, spec, horizon, cut);
        hctx.e = e;
        hctx.cx = cx;
        hctx.groups = groups;
        hctx.cmode = mode;
        hctx.compact = compact;
        hctx.keep_dead = keep_dead;
        hctx.scoped = ngroups > 0 && sift_f2s_bridge_needed(rel);
        hctx.l0_only = l0_only;
        let pctx = CW14VacPartCtx {
            budget,
            spent,
            output_budget: sift_f2_vac_output_budget(),
            horizon_u64: horizon,
            l0_count: u32::from((*e).l0_count),
            l0_max,
            mode,
            paced_tier: if !paced.is_null() { (*paced).tier } else { 0 },
            compact_flags: compact,
            all,
            l0_only,
            keep_dead,
            paced: !paced.is_null(),
            is_autovac: sift_f2v_is_autovac(),
            _pad: [0; 2],
        };
        let mut step = SIFT_MSTEP_DONE;
        pg_rs_call(rel, |eb| {
            sift_rs_vac_run_compact_part(
                (&raw mut hctx).cast(),
                &pctx,
                gs,
                ngroups,
                written,
                progress,
                &mut step,
                eb,
            )
        });
        pg_free(gs.cast());
        step
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_vacuum_run_step(
    info: *mut CIndexVacuumInfo,
    mut stats: *mut CIndexBulkDeleteResult,
    mode: c_int,
    step_out: *mut c_int,
) -> *mut CIndexBulkDeleteResult {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        let rel = (*info).index;
        run_pg_call_out(rel, stats, || {
            sift_f2v_visit(3);
            let full = mode == SIFT_F2_VACUUM_FULL || mode == SIFT_F2_VACUUM_MERGE_ALL;
            let f = pg_try(move || sift_f2_rel(rel))?;
            let mut meta_before: CSiftColMeta = zeroed();
            let mb_ptr = &raw mut meta_before;
            pg_try_void(move || sift_f2v_meta_read(rel, mb_ptr))?;
            let capture_cutoff = stats.is_null();
            if stats.is_null() {
                stats = pg_alloc(ptr::null_mut(), size_of::<CIndexBulkDeleteResult>(), true).cast();
            }
            let changed = (*stats).tuples_removed > 0.0 || meta_before.failures_consec > 0;
            if (*info).analyze_only {
                return Ok(stats);
            }
            if !sift_worker_paced() {
                pg_try_void(move || sift_f2v_vac_update_costs())?;
            }
            sift_mem_trim_os();
            let cx = pg_try(move || {
                sift_mem_allocset_create(sift_f2d_current_mcxt(), c"sift compaction".as_ptr())
            })?;
            let mut prev_ring: *mut c_void = ptr::null_mut();
            sift_f2v_maint_ring_swap(true, &mut prev_ring);
            let budget_owner = sift_f2v_is_autovac() && sift_maint_step_begin();
            let mut vac_read = false;
            let mut loc = CRelFileLocator::default();
            sift_f2d_rel_locator(rel, &mut loc);
            let pass_gen_floor = meta_before
                .next_gen
                .min(sift_lease_gen_cursor((&raw const loc).cast()));
            let budget = if full {
                u64::MAX
            } else {
                sift_vacuum_rewrite_budget(false)
            };
            let horizon = pg_try(move || sift_standby_safe_horizon(rel, false))?;
            let cut_raw = sift_f2_rel_cut(f.cast());
            let cut: CSiftCompactCut = ptr::read((&raw const cut_raw).cast());
            let mut errctx = [0u64; 25];
            let mut tr = [0u64; 32];
            struct RunFinallyGuard {
                rel: *mut c_void,
                vac_read: *mut bool,
                vac_hold: bool,
                vac_done: bool,
                vac_owed: bool,
                budget_owner: bool,
                prev_ring: *mut c_void,
                cx: *mut HostMemCtx,
                errctx: *mut c_void,
            }
            impl Drop for RunFinallyGuard {
                fn drop(&mut self) {
                    // SAFETY: mirrors `PG_FINALLY` in `sift_f2_vacuum_run_step`.
                    unsafe {
                        if !self.errctx.is_null() {
                            sift_errctx_pop(self.errctx.cast());
                        }
                        if *self.vac_read {
                            sift_horizon_vacuum_read_end(self.rel);
                        }
                        if self.vac_hold {
                            sift_maint_rel_vacuum_end(
                                sift_f2v_rel_id(self.rel),
                                self.vac_done,
                                self.vac_owed,
                            );
                        }
                        if self.budget_owner {
                            sift_maint_step_end();
                            sift_f2_pace_reset();
                        }
                        let mut pr = self.prev_ring;
                        sift_f2v_maint_ring_swap(false, &mut pr);
                        sift_colz_cctx_release();
                        sift_f2d_mcxt_delete(self.cx);
                    }
                }
            }
            let mut fin = RunFinallyGuard {
                rel,
                vac_read: &raw mut vac_read,
                vac_hold: false,
                vac_done: false,
                vac_owed: false,
                budget_owner,
                prev_ring,
                cx,
                errctx: ptr::null_mut(),
            };
            let mut hctx = RunHostCtx::base(rel, &(*f).spec, horizon, cut);
            hctx.cx = cx;
            hctx.info = info;
            hctx.stats = stats;
            hctx.vmode = mode;
            hctx.tr = tr.as_mut_ptr().cast();
            hctx.errctx = errctx.as_mut_ptr().cast();
            hctx.meta_before = meta_before;
            hctx.pass_gen_floor = pass_gen_floor;
            hctx.budget = budget;
            hctx.start = sift_f2v_now_us();
            hctx.vac_read = &raw mut vac_read;
            let tr_ptr = hctx.tr;
            let ec_ptr = hctx.errctx;
            let verbose = (*info).message_level == PG_INFO;
            let vh = pg_try(move || {
                let mut hold = false;
                if !sift_f2v_is_autovac() || full {
                    hold = sift_maint_rel_vacuum_begin(sift_f2v_rel_id(rel), capture_cutoff);
                }
                sift_f2_trace_begin(tr_ptr, rel, SIFT_JOB_VACUUM, verbose);
                hold
            })?;
            sift_errctx_push(ec_ptr.cast(), sift_f2v_rel_id(rel));
            fin.errctx = ec_ptr;
            fin.vac_hold = vh;
            hctx.vac_hold = vh;
            let mut run_step = SIFT_MSTEP_DONE;
            let (mut vd, mut vo) = (false, false);
            let mut eb = sift_abi::SiftErrBuf::default();
            let st = sift_rs_vac_run_step_body(
                (&raw mut hctx).cast(),
                mode,
                changed,
                budget,
                &mut run_step,
                &mut vd,
                &mut vo,
                &mut eb,
            );
            if st != sift_abi::SiftStatus::Ok {
                return Err(crate::f2d_storage_ffi::err_from_buf(st, &eb));
            }
            fin.vac_done = vd;
            fin.vac_owed = vo;
            if !step_out.is_null() {
                *step_out = run_step;
            }
            Ok(stats)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_vacuum_run(
    info: *mut CIndexVacuumInfo,
    stats: *mut CIndexBulkDeleteResult,
    mode: c_int,
) -> *mut CIndexBulkDeleteResult {
    // SAFETY: forwards to `sift_f2_vacuum_run_step`.
    unsafe { sift_f2_vacuum_run_step(info, stats, mode, ptr::null_mut()) }
}

#[inline]
pub(crate) unsafe fn sift_mem_allocset_create(
    parent: *mut HostMemCtx,
    name: *const core::ffi::c_char,
) -> *mut HostMemCtx {
    // SAFETY: forwards opaque PG MemoryContext pointer across `HostMemCtx` alias.
    unsafe {
        crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent.cast(), name).cast()
    }
}
