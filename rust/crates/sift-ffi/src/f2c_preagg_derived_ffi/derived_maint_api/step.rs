//! Direct Rust orchestration for `sift_derived_refresh`, `sift_derived_needs_refresh`,
//! `sift_derived_wants_restart`, `sift_derived_step`, and `sift_derived_maintain` (`refresh.c`).

pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_am::sift_derived_async_build;
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_am::sift_derived_refresh_mode;
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_bind::sift_derived_base_quarantined;
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_note_building;
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_now_and_io;
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_publish_hooks;
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_run_with_try;
#[inline]
pub(crate) unsafe fn sift_host_derived_step_open(
    indexoid: u32,
    is_manual: bool,
    out: *mut CStepOpen,
) -> bool {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_step_open(
            indexoid,
            is_manual,
            out.cast(),
        )
    }
}
pub(crate) use crate::f2_fsm_manifest_ffi::fsm_rt_release::sift_fsm_meta_pool_drain;
pub(crate) use crate::f2b_scope_ffi::bridge_rt::sift_f2s_bridge_build_begin;
pub(crate) use crate::f2b_scope_ffi::bridge_rt::sift_f2s_bridge_build_end;
pub(crate) use crate::f2b_scope_ffi::bridge_rt::sift_f2s_bridge_prune_shm;
pub(crate) use crate::f2b_scope_ffi::bridge_rt::sift_f2s_lineage_consumer_end;
pub(super) use crate::f2c_preagg_derived_ffi::derived_host_ops::{
    sift_host_derived_alloc_build, sift_host_derived_bind_cleanup, sift_host_derived_bind_open,
    sift_host_derived_build_guard_abort_quiet, sift_host_derived_build_guard_catch_finish,
    sift_host_derived_build_guard_disarm, sift_host_derived_build_guard_init,
    sift_host_derived_build_guard_ptr, sift_host_derived_identity,
    sift_host_derived_ops_call_build, sift_host_derived_ops_has_build,
    sift_host_derived_ops_refresh_needed,
};
pub(super) use crate::f2c_preagg_derived_ffi::derived_host_ops_ext::sift_host_derived_refresh_finish_obs;
pub(super) use crate::f2c_preagg_derived_ffi::derived_host_ops_ext::sift_host_derived_scope_snapshot_begin;
pub(super) use crate::f2c_preagg_derived_ffi::derived_host_ops_ext::sift_host_derived_step_close;
pub(super) use crate::f2c_preagg_derived_ffi::derived_host_ops_ext::sift_host_derived_wants_restart_close;
pub(super) use crate::f2c_preagg_derived_ffi::derived_host_ops_ext::sift_host_derived_wants_restart_open;
pub(super) use crate::f2c_preagg_derived_ffi::derived_host_plan::{
    sift_derived_track_col_delta, sift_host_derived_backpressure,
    sift_host_derived_index_quarantined, sift_host_derived_is_preagg_global,
    sift_host_derived_maint_budget_bytes, sift_host_derived_max_transform_seq,
    sift_host_derived_meta_note_ok, sift_host_derived_new_gen, sift_host_derived_plan_get,
    sift_host_derived_plan_hydrate, sift_host_derived_progress_begin_rollup,
    sift_host_derived_progress_build_parts_raw, sift_host_derived_progress_end_more,
    sift_host_derived_progress_phase, sift_host_derived_pub_can_write,
    sift_host_derived_read_meta_snap, sift_host_derived_request_tail_shrink,
    sift_host_derived_scope_delta_only, sift_host_derived_scope_needs_repack,
    sift_host_derived_scope_post_publish, sift_host_derived_scope_pre_publish,
    sift_host_derived_scope_snapshot_end, sift_host_derived_skip_dep_quarantined,
    sift_host_derived_stat_add_rescanned, sift_host_derived_step_watch_rel,
    sift_host_derived_tail_shrink_standby,
};
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_maintain_close;
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_maintain_open;
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_rel_nblocks;
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_rel_oid;
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_wal_bytes;
pub(crate) use crate::maint_pg_ffi::vacuum::sift_vacuum_snapshot_blocked;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::Ordering;

use crate::r3_core_ffi::horizon::sift_horizon_read_unguard;

use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::r3_f2_pc_ffi::lookup_route_ffi::CDerivedListBuildView;

use super::super::derived_abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedResumeCursor,
};
use super::super::derived_budget::sift_derived_step_cap;
use super::super::derived_demand_ffi::sift_derived_same_base;
use super::super::derived_ledger_api::dir::{
    derived_ledger_write_cost, sift_derived_ledger_read, sift_derived_ledger_write,
    sift_derived_output_end, sift_derived_previous,
};
use super::super::derived_ledger_api::{
    CDerivedOutput, derived_cert_changed, derived_preserve_validated, derived_same_records,
};
use super::super::derived_plan_api::{derived_epochs_sufficient, derived_report_telemetry};
use super::super::derived_refresh_ffi::{
    sift_derived_defers_to_backpressure, sift_derived_effective_trigger,
    sift_derived_needs_refresh_step, sift_derived_payload_unchanged, sift_derived_publish_needed,
    sift_derived_schedule_due, sift_derived_watermark_stale,
};
pub(crate) use super::maint_step::sift_derived_needs_refresh;
use super::refresh::{
    LAST_REFRESH_PAYLOAD_UNCHANGED, SIFT_AM_PREAGG, SIFT_AM_PROJ, SIFT_AM_SCOPE,
    SIFT_DERIVED_BUILDING, SIFT_DERIVED_DETACHED, SIFT_DERIVED_DIAG_HAS_DIRTY,
    SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_READY, SIFT_MSTEP_BUSY, SIFT_MSTEP_DEFERRED,
    SIFT_MSTEP_DONE, SIFT_MSTEP_MORE, SIFT_PHASE_PUBLISH, SIFT_PHASE_SCOPE_REFRESH, build_parts_cb,
    checked_epochs_cb, l1_parts_current_cb, sift_derived_list_view_end, sift_derived_ops,
    sift_derived_schedule, sift_fsm_reclaim_maintenance, sift_host_derived_base_rel,
    sift_host_derived_capture_epochs_pg, sift_host_derived_maint_skip_snapshot,
    sift_host_derived_ops_kind, sift_maint_set_phase, sift_maint_stage, sift_maint_step_active,
    sift_spool_close, unchanged_sources_cb,
};

pub(super) const SIFT_MSTEP_GONE: c_int = 5;
const SIFT_F21_LOOKUP_REFS: u64 = 4_194_304;
const SIFT_F24_DERIVED_PAYLOAD_SLICES: u64 = 137_438_953_472;
const SIFT_F24_CONTRIB_TREE: u64 = 35_184_372_088_832;
const SIFT_DTRIG_NONE: u32 = 0;
const SIFT_DTRIG_BASE_L0: u32 = 2;
pub(super) const SIFT_DTRIG_MANUAL: c_int = 5;

/// C-ABI mirror of `MaintainResult` (`src/core/sql/inspect_ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintainResult {
    pub busy: bool,
    pub _pad0: [u8; 7],
    pub dead_rows: i64,
    pub promoted: i32,
    pub merged: i32,
    pub blocks_before: i64,
    pub blocks_after: i64,
    pub step: c_int,
    pub _pad1: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CRefreshMetaSnap {
    pub compat_flags: u64,
    pub derived_links: u32,
    pub failures_consec: u32,
    pub manifest_version: u64,
    pub shrink_blocked: u16,
    pub _pad: [u8; 6],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CStepOpen {
    pub heapoid: u32,
    pub blocks_before: u32,
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub locks: *mut c_void,
    pub status: c_int,
    pub _pad: i32,
}

unsafe extern "C" {

    pub(super) fn sift_horizon_read_guard(rel: *mut c_void) -> bool;

}

#[repr(C)]
struct RefreshTryCtx {
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    base_rel: *mut c_void,
    ops: *const c_void,
    info: *const c_void,
    step: *mut c_int,
    meta_buf: *mut c_void,
    meta_snap: CRefreshMetaSnap,
    previous: *mut SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
    plan: *const c_void,
    populate: bool,
    same: bool,
    same_mode: bool,
    scope_snapshot: bool,
    current: bool,
    guarded: bool,
    changed: bool,
    bridge_pin: c_int,
    lineage_consumer: c_int,
}

unsafe extern "C" fn refresh_try_body(arg: *mut c_void) {
    // SAFETY: zero live `Drop` locals across PG calls inside `PG_TRY`.
    unsafe {
        let c = &mut *arg.cast::<RefreshTryCtx>();
        let build = &mut *c.build;
        let prev = &*c.previous;
        let has_build_op = sift_host_derived_ops_has_build(c.ops);
        let kind = sift_host_derived_ops_kind(c.ops);
        let mut superseded = MaybeUninit::<SiftPartDesc>::zeroed().assume_init();
        let mut has_superseded = false;

        if c.base_rel.is_null() {
            build.ledger.header.derived_state = SIFT_DERIVED_DETACHED;
        } else if sift_derived_schedule_due(
            c.populate,
            c.current,
            !c.info.is_null(),
            build.ledger.header.link_mode,
            c.previous,
        ) && sift_derived_schedule(c.heap, c.index, c.base, c.info, c.build.cast())
        {
            if !c.step.is_null() {
                *c.step = if build.ledger.header.derived_state == SIFT_DERIVED_BUILDING {
                    SIFT_MSTEP_MORE
                } else {
                    SIFT_MSTEP_DONE
                };
            }
        } else if c.scope_snapshot {
            let mut synced_ver = 0u64;
            sift_host_derived_scope_snapshot_begin(
                c.base_rel,
                c.index,
                c.info,
                c.build.cast(),
                &mut synced_ver,
                &mut c.lineage_consumer,
            );
            build.ledger.header.synced_base_manifest_version = synced_ver;
            build.ledger.header.derived_state = SIFT_DERIVED_READY;
        } else if c.populate {
            let mut mver = 0u64;
            let mut trows = 0u64;
            if c.plan.is_null() {
                c.plan = sift_host_derived_plan_get(c.base_rel, true, true, &mut mver, &mut trows);
            } else {
                sift_host_derived_plan_hydrate(c.base_rel, &mut c.plan);
                let _ = sift_host_derived_plan_get(c.base_rel, false, false, &mut mver, &mut trows);
            }
            if !has_build_op && !c.current && build.ledger.epochs.is_null() {
                sift_host_derived_capture_epochs_pg(
                    c.base_rel,
                    c.plan,
                    &mut build.ledger,
                    super::super::derived_ledger_api::derived_epoch_cmp_qsort,
                );
            }
            if !has_build_op && !c.current && c.same && c.same_mode {
                build.unchanged =
                    unchanged_sources_cb(c.index, c.ops, c.plan, c.previous, &build.ledger);
            }
            if !c.info.is_null() && has_build_op && trows > 0 {
                sift_host_derived_progress_build_parts_raw(c.index, trows);
            }
            build.ledger.header.synced_base_manifest_version = mver;
            build.ledger.header.derived_state = SIFT_DERIVED_READY;
        } else {
            build.ledger.header.derived_state = SIFT_DERIVED_BUILDING;
        }

        let fast_current = !c.plan.is_null()
            && c.same
            && c.same_mode
            && c.populate
            && prev.header.derived_state == SIFT_DERIVED_READY
            && !has_build_op
            && (c.current
                || (derived_epochs_sufficient(c.index, c.ops, c.meta_buf, c.previous)
                    && l1_parts_current_cb(
                        c.heap,
                        c.index,
                        c.base,
                        c.ops,
                        c.previous,
                        c.plan,
                        true,
                        build.unchanged,
                    )));

        if fast_current {
            if c.info.is_null() {
                sift_host_derived_progress_phase(c"scan".as_ptr(), 0);
                derived_report_telemetry(ptr::null(), ptr::null(), 0);
            }
            if !c.current && sift_derived_watermark_stale(c.previous, &build.ledger) {
                let mut validated = *prev;
                let mut output = CDerivedOutput {
                    records: prev.input,
                    sort: ptr::null_mut(),
                    pending: ptr::null_mut(),
                    written: 0,
                    _pad0: 0,
                    last_gen: 0,
                    lookup_refs: (c.meta_snap.compat_flags & SIFT_F21_LOOKUP_REFS) != 0,
                    has_slices: (c.meta_snap.compat_flags & SIFT_F24_DERIVED_PAYLOAD_SLICES) != 0,
                    has_contrib_nodes: (c.meta_snap.compat_flags & SIFT_F24_CONTRIB_TREE) != 0,
                    _pad1: [0; 5],
                };
                validated.header.synced_base_manifest_version =
                    build.ledger.header.synced_base_manifest_version;
                if !build.ledger.epochs.is_null() {
                    validated.validated = build.ledger.validated;
                    validated.epochs = build.ledger.epochs;
                    validated.has_dv = build.ledger.has_dv;
                }
                validated.resume = SiftDerivedResumeCursor::default();
                validated.diag_flags &= !SIFT_DERIVED_DIAG_HAS_DIRTY;
                validated.diag_dirty_granules = 0;
                validated.output = (&raw mut output).cast();
                let guard = sift_host_derived_build_guard_ptr(c.build.cast());
                sift_derived_ledger_write(c.index, &validated, c.previous, guard);
                c.changed = true;
            } else {
                sift_host_derived_build_guard_disarm(c.build.cast());
            }
            return;
        }

        let scope_delta_only = kind == SIFT_AM_SCOPE
            && !c.plan.is_null()
            && build.ledger.header.synced_base_manifest_version
                != prev.header.synced_base_manifest_version
            && sift_host_derived_scope_delta_only(c.base_rel, c.index, c.previous, c.plan);
        let op_refresh_needed = has_build_op
            && !c.plan.is_null()
            && sift_host_derived_ops_refresh_needed(c.ops, c.base_rel, c.index, c.previous, true);
        let need_step = sift_derived_needs_refresh_step(
            !build.ledger.output.is_null(),
            c.scope_snapshot,
            c.same,
            c.same_mode,
            !c.plan.is_null(),
            has_build_op,
            build.ledger.header.derived_state != prev.header.derived_state,
            build.ledger.header.synced_base_manifest_version
                != prev.header.synced_base_manifest_version,
            scope_delta_only,
            op_refresh_needed,
        );
        if !need_step {
            sift_host_derived_build_guard_disarm(c.build.cast());
            return;
        }

        let old = if c.same {
            c.previous.cast_const()
        } else {
            ptr::null()
        };
        if !old.is_null() {
            build.ledger.corr_ack_seq = (*old).corr_ack_seq;
            build.ledger.next_slice_id = (*old).next_slice_id;
        }
        let building = !c.same || prev.header.derived_state == SIFT_DERIVED_BUILDING;
        let is_global = kind == SIFT_AM_PREAGG && sift_host_derived_is_preagg_global(c.index);
        let cap = sift_derived_step_cap(
            build.budget,
            building,
            has_build_op,
            !c.step.is_null(),
            is_global,
        );
        if kind == SIFT_AM_SCOPE && sift_maint_step_active() {
            build.publication_cost = derived_ledger_write_cost(c.index, c.previous);
        }
        let mut parts = SIFT_MSTEP_DONE;
        let mut scope = SIFT_MSTEP_DONE;
        if !c.step.is_null()
            && !building
            && !c.base_rel.is_null()
            && sift_derived_defers_to_backpressure(c.previous)
            && sift_host_derived_backpressure(c.index)
        {
            parts = SIFT_MSTEP_DEFERRED;
        } else {
            if prev.n > 0 && (c.plan.is_null() || has_build_op) {
                sift_fsm_reclaim_maintenance(c.index);
            }
            if !c.plan.is_null() && !has_build_op {
                parts = build_parts_cb(
                    c.heap, c.index, c.base, old, c.plan, c.build, c.info, cap, building,
                );
            }
        }
        if parts == SIFT_MSTEP_DONE && (!c.plan.is_null() || c.scope_snapshot) && has_build_op {
            if c.info.is_null() {
                sift_maint_stage(SIFT_PHASE_SCOPE_REFRESH, 0, 1);
            }
            scope = sift_host_derived_ops_call_build(
                c.ops,
                c.heap,
                c.index,
                c.base,
                old,
                c.plan,
                c.build.cast(),
                c.info,
                cap,
            );
            if scope == SIFT_MSTEP_DONE || (scope == SIFT_MSTEP_MORE && build.ledger.n > 0) {
                build.rebuilt_batches += 1;
                build.written_bytes += build.ledger.header.total_derived_bytes;
                if build.trigger == SIFT_DTRIG_NONE {
                    build.trigger = SIFT_DTRIG_BASE_L0;
                }
                if c.info.is_null() && scope == SIFT_MSTEP_DONE {
                    sift_maint_stage(SIFT_PHASE_SCOPE_REFRESH, 1, 1);
                }
            }
        }
        let scope_more = scope == SIFT_MSTEP_MORE && build.ledger.n > 0;
        if parts == SIFT_MSTEP_BUSY
            || parts == SIFT_MSTEP_DEFERRED
            || (scope != SIFT_MSTEP_DONE && !scope_more)
        {
            if !c.step.is_null() {
                *c.step = if parts == SIFT_MSTEP_BUSY || parts == SIFT_MSTEP_DEFERRED {
                    parts
                } else {
                    scope
                };
            }
            sift_host_derived_build_guard_abort_quiet(c.build.cast());
            return;
        }
        if parts == SIFT_MSTEP_MORE || scope_more {
            if !c.step.is_null() {
                *c.step = SIFT_MSTEP_MORE;
            }
            build.ledger.header.synced_base_manifest_version = 0;
            if !c.same || prev.header.derived_state == SIFT_DERIVED_BUILDING {
                build.ledger.header.derived_state = SIFT_DERIVED_BUILDING;
                sift_host_derived_note_building(c.index, kind == SIFT_AM_SCOPE);
            }
        }
        if kind == SIFT_AM_PREAGG
            && parts == SIFT_MSTEP_DONE
            && build.ledger.header.derived_state == SIFT_DERIVED_READY
            && build.ledger.header.synced_base_manifest_version > 0
        {
            let mseq = sift_host_derived_max_transform_seq(
                c.base_rel,
                build.ledger.header.synced_base_manifest_version,
            );
            if mseq > build.ledger.corr_ack_seq {
                build.ledger.corr_ack_seq = mseq;
            }
        }
        let cert_changed = derived_cert_changed(&build.ledger, c.previous);
        let records_same = c.same
            && build.ledger.header.derived_state == prev.header.derived_state
            && build.ledger.header.link_mode == prev.header.link_mode
            && derived_same_records(&build.ledger, c.previous);
        c.changed = sift_derived_publish_needed(
            &build.ledger,
            c.previous,
            records_same,
            cert_changed,
            has_build_op || !c.populate,
        );
        derived_preserve_validated(
            &mut build.ledger,
            c.previous,
            c.same,
            build.settled,
            build.nsettled,
        );
        if c.changed
            && build.publication_cost > 0
            && !build.publication_admitted
            && !sift_host_derived_pub_can_write(build.publication_cost)
        {
            if !c.step.is_null() {
                *c.step = SIFT_MSTEP_MORE;
            }
            c.changed = false;
        }
        if c.changed {
            let is_more = !c.step.is_null() && *c.step == SIFT_MSTEP_MORE;
            sift_host_derived_publish_hooks(
                c.index,
                c.info,
                kind == SIFT_AM_PROJ,
                prev.n > 0 || prev.header.derived_state == SIFT_DERIVED_BUILDING,
                is_more,
                false,
            );
            if c.scope_snapshot && !scope_more {
                has_superseded = sift_host_derived_scope_pre_publish(
                    c.heap,
                    c.index,
                    c.base,
                    c.build.cast(),
                    &mut superseded,
                );
            }
            if c.info.is_null() {
                sift_maint_set_phase(SIFT_PHASE_PUBLISH);
            }
            sift_host_derived_progress_phase(c"write".as_ptr(), 1);
            if records_same && prev.keyed && !prev.input.is_null() {
                build.ledger.input = prev.input;
            }
            let guard = sift_host_derived_build_guard_ptr(c.build.cast());
            sift_derived_ledger_write(c.index, &build.ledger, c.previous, guard);
            if has_superseded {
                sift_host_derived_scope_post_publish(c.index, &superseded, c.build.cast());
            }
            sift_host_derived_publish_hooks(c.index, c.info, false, false, is_more, true);
            if !c.step.is_null()
                && *c.step == SIFT_MSTEP_DONE
                && kind == SIFT_AM_SCOPE
                && build.ledger.n > 0
                && !build.cow_clean
                && sift_host_derived_scope_needs_repack(c.index, c.build.cast())
            {
                *c.step = SIFT_MSTEP_MORE;
            }
        } else {
            sift_host_derived_build_guard_disarm(c.build.cast());
        }
        if build.base_rows_rescanned > 0 {
            sift_host_derived_stat_add_rescanned(build.base_rows_rescanned);
        }
    }
}

unsafe extern "C" fn refresh_try_catch(arg: *mut c_void) {
    // SAFETY: runs in `PG_CATCH` before `CopyErrorData`/`FlushErrorState`/`sift_error_rethrow`.
    unsafe {
        let c = &mut *arg.cast::<RefreshTryCtx>();
        let build = &mut *c.build;
        if !build.lookup_view.is_null() {
            sift_derived_list_view_end(build.lookup_view.cast::<CDerivedListBuildView>());
        }
        sift_f2s_bridge_build_end(c.bridge_pin, false);
        sift_f2s_lineage_consumer_end(c.lineage_consumer);
        c.lineage_consumer = -1;
        sift_horizon_read_unguard(c.base_rel, c.guarded);
        if c.scope_snapshot {
            sift_host_derived_scope_snapshot_end(c.build.cast());
        }
        if !build.ledger.output.is_null() {
            sift_derived_output_end(c.build);
        }
        if !(*c.previous).input.is_null() {
            sift_spool_close((*c.previous).input);
        }
        sift_host_derived_build_guard_catch_finish(c.build.cast());
    }
}

/// Refreshes a derived index (`sift_derived_refresh`).
///
/// # Safety
/// All pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_refresh(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    populate: bool,
    info: *const c_void,
    step: *mut c_int,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DER_REFRESH,
    );
    // SAFETY: zero live `Drop` locals across PG_TRY/PG calls.
    unsafe {
        let ops = sift_derived_ops(index);
        if populate && sift_vacuum_snapshot_blocked() {
            if !step.is_null() {
                sift_host_derived_maint_skip_snapshot();
                *step = SIFT_MSTEP_DEFERRED;
            }
            return false;
        }
        let mut meta_buf = [0u8; 512];
        let mut meta_snap = CRefreshMetaSnap::default();
        sift_host_derived_read_meta_snap(index, meta_buf.as_mut_ptr().cast(), &mut meta_snap);
        let mut io_snap = [0u8; 256];
        let refresh_start = sift_host_derived_now_and_io(io_snap.as_mut_ptr().cast());
        let mut previous = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
        let build = sift_host_derived_alloc_build();
        let base_rel = sift_host_derived_base_rel(base);
        let kind = sift_host_derived_ops_kind(ops);
        let has_build_op = sift_host_derived_ops_has_build(ops);
        let guarded = !base_rel.is_null() && populate && sift_horizon_read_guard(base_rel);
        let bridge_pin = if !base_rel.is_null() && populate && kind == SIFT_AM_SCOPE {
            sift_f2s_bridge_build_begin(base_rel)
        } else {
            -1
        };
        (*build).budget = sift_host_derived_maint_budget_bytes();
        (*build).ledger.has_diag = true;
        sift_host_derived_identity(base, index, &mut (*build).ledger.header);
        let mut plan: *const c_void = ptr::null();
        let mut current = false;
        if populate && !base_rel.is_null() && !has_build_op && info.is_null() {
            sift_derived_ledger_read(index, meta_buf.as_ptr().cast(), &mut previous, true);
            if sift_derived_same_base(&(*build).ledger.header, &previous.header)
                && previous.header.derived_state == SIFT_DERIVED_READY
            {
                let mut mver = 0u64;
                let mut trows = 0u64;
                plan = sift_host_derived_plan_get(base_rel, true, false, &mut mver, &mut trows);
                if checked_epochs_cb(
                    index,
                    base_rel,
                    ops,
                    plan,
                    &previous,
                    meta_snap.derived_links,
                    &mut (*build).ledger,
                ) {
                    current =
                        derived_epochs_sufficient(index, ops, meta_buf.as_ptr().cast(), &previous);
                }
            }
        }
        if !current {
            sift_derived_previous(index, meta_buf.as_ptr().cast(), &mut previous);
        }
        let same = sift_derived_same_base(&(*build).ledger.header, &previous.header);
        let scope_snapshot =
            !base_rel.is_null() && populate && kind == SIFT_AM_SCOPE && (!same || previous.n == 0);
        let same_mode = ((*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS)
            == (previous.header.link_mode == SIFT_DERIVED_GRANULE_LINKS);
        sift_host_derived_build_guard_init(build.cast(), index);

        let mut ctx = RefreshTryCtx {
            heap,
            index,
            base,
            base_rel,
            ops,
            info,
            step,
            meta_buf: meta_buf.as_mut_ptr().cast(),
            meta_snap,
            previous: &mut previous,
            build,
            plan,
            populate,
            same,
            same_mode,
            scope_snapshot,
            current,
            guarded,
            changed: false,
            bridge_pin,
            lineage_consumer: -1,
        };
        sift_host_derived_run_with_try(refresh_try_body, refresh_try_catch, (&raw mut ctx).cast());
        let has_io = !(*build).ledger.output.is_null();
        if has_io {
            sift_derived_output_end(build);
        }
        if !previous.input.is_null() {
            sift_spool_close(previous.input);
        }
        if scope_snapshot {
            sift_host_derived_scope_snapshot_end(build.cast());
        }
        sift_f2s_lineage_consumer_end(ctx.lineage_consumer);
        sift_horizon_read_unguard(base_rel, guarded);
        let step_done = step.is_null() || *step == SIFT_MSTEP_DONE;
        let step_active_run = info.is_null()
            && !step.is_null()
            && *step != SIFT_MSTEP_BUSY
            && *step != SIFT_MSTEP_DEFERRED;
        let eff_trigger =
            sift_derived_effective_trigger(sift_maint_step_active(), (*build).trigger as c_int);
        sift_host_derived_refresh_finish_obs(
            index,
            base_rel,
            info,
            populate,
            ctx.changed,
            kind == SIFT_AM_SCOPE,
            step_done,
            step_active_run,
            (*build).ledger.header.derived_state,
            (*build).ledger.header.synced_base_manifest_version,
            (*build).written_bytes,
            (*build).reused_batches,
            (*build).rebuilt_batches,
            eff_trigger,
            refresh_start,
            bridge_pin,
            has_io,
            io_snap.as_ptr().cast(),
        );
        let unch = sift_derived_payload_unchanged(
            ctx.changed,
            (*build).written_bytes,
            (*build).rebuilt_batches,
            previous.n,
            (*build).ledger.n,
            previous.header.total_derived_bytes,
            (*build).ledger.header.total_derived_bytes,
        );
        LAST_REFRESH_PAYLOAD_UNCHANGED.store(unch, Ordering::Relaxed);
        ctx.changed
    }
}
