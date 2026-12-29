use super::super::derived_ledger_api::dir::{
    derived_ledger_write_cost, sift_derived_ledger_read, sift_derived_ledger_write,
    sift_derived_output_end, sift_derived_previous,
};
use super::super::derived_ledger_api::{
    CDerivedOutput, derived_cert_changed, derived_preserve_validated, derived_same_records,
};
use super::super::derived_plan_api::{derived_epochs_sufficient, derived_report_telemetry};
pub(crate) use super::maint_step::sift_derived_needs_refresh;
use super::refresh::{
    BuildPartsCbArgs, L1PartsCurrentCbArgs, LAST_REFRESH_PAYLOAD_UNCHANGED, SCOPE_REFRESH_PHASE,
    SIFT_AM_PREAGG, SIFT_AM_PROJ, SIFT_AM_SCOPE, SIFT_DERIVED_BUILDING, SIFT_DERIVED_DETACHED,
    SIFT_DERIVED_DIAG_HAS_DIRTY, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_READY, SIFT_MSTEP_BUSY,
    SIFT_MSTEP_DEFERRED, SIFT_MSTEP_DONE, SIFT_MSTEP_MORE, SIFT_PHASE_PUBLISH, build_parts_cb,
    checked_epochs_cb, l1_parts_current_cb, sift_derived_list_view_end, sift_derived_ops,
    sift_derived_schedule, sift_fsm_reclaim_maintenance, sift_host_derived_base_rel,
    sift_host_derived_capture_epochs_pg, sift_host_derived_maint_skip_snapshot,
    sift_host_derived_ops_kind, sift_maint_set_phase, sift_maint_stage, sift_maint_step_active,
    sift_spool_close, unchanged_sources_cb,
};
pub(super) use crate::f2::consts::MAINT_STEP_GONE;
pub(super) use crate::f2::preagg::derived::maintenance::{
    SiftHostDerivedRefreshFinishObsArgs, SiftHostDerivedStepCloseArgs,
    sift_host_derived_refresh_finish_obs, sift_host_derived_scope_snapshot_begin,
    sift_host_derived_step_close, sift_host_derived_wants_restart_close,
    sift_host_derived_wants_restart_open,
};
pub(super) use crate::f2::preagg::derived_host_plan::{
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
pub(super) use crate::f2::preagg::derived_run::{
    SiftHostDerivedOpsCallBuildArgs, sift_host_derived_alloc_build, sift_host_derived_bind_cleanup,
    sift_host_derived_bind_open, sift_host_derived_build_guard_abort_quiet,
    sift_host_derived_build_guard_catch_finish, sift_host_derived_build_guard_disarm,
    sift_host_derived_build_guard_init, sift_host_derived_build_guard_ptr,
    sift_host_derived_identity, sift_host_derived_ops_call_build, sift_host_derived_ops_has_build,
    sift_host_derived_ops_refresh_needed,
};
pub(crate) use crate::f2::preagg::pdl::derived_am::{
    sift_derived_async_build, sift_derived_refresh_mode,
};
pub(crate) use crate::f2::preagg::pdl::derived_bind::sift_derived_base_quarantined;
pub(crate) use crate::f2::preagg::pdl::derived_run::{
    sift_host_derived_maintain_close, sift_host_derived_maintain_open,
    sift_host_derived_note_building, sift_host_derived_now_and_io, sift_host_derived_publish_hooks,
    sift_host_derived_rel_nblocks, sift_host_derived_rel_oid, sift_host_derived_run_with_try,
    sift_host_derived_step_open, sift_host_derived_wal_bytes,
};
pub(crate) use crate::f2::scope::store::bridge_rt::{
    sift_f2s_bridge_build_begin, sift_f2s_bridge_build_end, sift_f2s_lineage_consumer_end,
};
use crate::host::sift_horizon_read_unguard;
pub(crate) use crate::host::{sift_fsm_meta_pool_drain, sift_vacuum_snapshot_blocked};
use crate::preagg::derived::abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedResumeCursor,
};
use crate::preagg::derived::budget::sift_derived_step_cap;
use crate::preagg::derived::demand::sift_derived_same_base;
use crate::preagg::derived::refresh::{
    sift_derived_defers_to_backpressure, sift_derived_effective_trigger,
    sift_derived_publish_needed, sift_derived_schedule_due, sift_derived_watermark_stale,
};
use crate::shared::{CDerivedListBuildView, SiftPartDesc};
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::Ordering;
const SIFT_F21_LOOKUP_REFS: u64 = 4_194_304;
use crate::f2::preagg::common::SIFT_F24_DERIVED_PAYLOAD_SLICES;
const SIFT_F24_CONTRIB_TREE: u64 = 35_184_372_088_832;
use crate::abi::consts::SIFT_DTRIG_NONE;
const SIFT_DTRIG_BASE_L0: u32 = 2;
pub(super) use crate::f2::preagg::common::SIFT_DTRIG_MANUAL;
pub use crate::shared::CManifestMaintainResult;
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
#[derive(Copy, Clone, Debug, Default)]
pub struct CStepOpen {
    pub heapoid: u32,
    pub blocks_before: u32,
    pub heap: *mut sift_abi::HostRel,
    pub index: *mut sift_abi::HostRel,
    pub locks: *mut c_void,
    pub status: c_int,
    pub _pad: i32,
}
pub(super) use crate::f2::preagg::api::synopsis_kll::sift_horizon_read_guard;
#[repr(C)]
struct RefreshTryCtx {
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const u8,
    base_rel: *mut c_void,
    ops: *const c_void,
    info: *const sift_abi::PgIndexInfo,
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
unsafe fn refresh_try_body(arg: *mut c_void) {
    unsafe {
        let c = &mut *arg.cast::<RefreshTryCtx>();
        let build = &mut *c.build;
        let prev = &*c.previous;
        let has_build_op = sift_host_derived_ops_has_build(c.ops.cast());
        let kind = sift_host_derived_ops_kind(c.ops.cast());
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
                c.base_rel.cast(),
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
                c.plan = sift_host_derived_plan_get(
                    c.base_rel.cast(),
                    true,
                    true,
                    &mut mver,
                    &mut trows,
                );
            } else {
                sift_host_derived_plan_hydrate(c.base_rel.cast(), &mut c.plan);
                let _ = sift_host_derived_plan_get(
                    c.base_rel.cast(),
                    false,
                    false,
                    &mut mver,
                    &mut trows,
                );
            }
            if !has_build_op && !c.current && build.ledger.epochs.is_null() {
                sift_host_derived_capture_epochs_pg(
                    c.base_rel.cast(),
                    c.plan.cast(),
                    &mut build.ledger,
                    super::super::derived_ledger_api::derived_epoch_cmp_qsort,
                );
            }
            if !has_build_op && !c.current && c.same && c.same_mode {
                build.unchanged =
                    unchanged_sources_cb(c.index, c.ops, c.plan.cast(), c.previous, &build.ledger);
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
                    && l1_parts_current_cb(L1PartsCurrentCbArgs {
                        heap: c.heap,
                        index: c.index,
                        base: c.base.cast(),
                        ops: c.ops,
                        ledger: c.previous,
                        plan: c.plan.cast(),
                        sync_stamps: true,
                        unchanged: build.unchanged,
                    })));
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
            && sift_host_derived_scope_delta_only(
                c.base_rel.cast(),
                c.index,
                c.previous,
                c.plan.cast(),
            );
        let op_refresh_needed = has_build_op
            && !c.plan.is_null()
            && sift_host_derived_ops_refresh_needed(
                c.ops.cast(),
                c.base_rel.cast(),
                c.index,
                c.previous,
                true,
            );
        let need_step = sift_f2_derived::orchestrate::derived_needs_refresh_step(
            sift_f2_derived::orchestrate::DerivedNeedsRefreshStepArgs {
                has_output: !build.ledger.output.is_null(),
                scope_snapshot: c.scope_snapshot,
                same_base: c.same,
                same_mode: c.same_mode,
                has_plan: !c.plan.is_null(),
                has_ops_build: has_build_op,
                state_changed: build.ledger.header.derived_state != prev.header.derived_state,
                synced_changed: build.ledger.header.synced_base_manifest_version
                    != prev.header.synced_base_manifest_version,
                scope_delta_only,
                ops_refresh_needed: op_refresh_needed,
            },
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
        if should_defer_to_backpressure(
            !c.step.is_null(),
            !c.base_rel.is_null(),
            building,
            sift_derived_defers_to_backpressure(&*c.previous),
        ) && sift_host_derived_backpressure(c.index)
        {
            parts = SIFT_MSTEP_DEFERRED;
        } else {
            if prev.n > 0 && (c.plan.is_null() || has_build_op) {
                sift_fsm_reclaim_maintenance(c.index);
            }
            if !c.plan.is_null() && !has_build_op {
                parts = build_parts_cb(BuildPartsCbArgs {
                    heap: c.heap,
                    index: c.index,
                    base: c.base.cast(),
                    previous: old,
                    plan: c.plan.cast(),
                    build: c.build,
                    info: c.info.cast(),
                    cap,
                    building,
                });
            }
        }
        if parts == SIFT_MSTEP_DONE && (!c.plan.is_null() || c.scope_snapshot) && has_build_op {
            if c.info.is_null() {
                sift_maint_stage(SCOPE_REFRESH_PHASE, 0, 1);
            }
            scope = sift_host_derived_ops_call_build(SiftHostDerivedOpsCallBuildArgs {
                ops: c.ops.cast(),
                heap: c.heap,
                index: c.index,
                base: c.base,
                old,
                plan: c.plan.cast(),
                build: c.build.cast(),
                info: c.info,
                cap,
            });
            if scope == SIFT_MSTEP_DONE || (scope == SIFT_MSTEP_MORE && build.ledger.n > 0) {
                build.rebuilt_batches += 1;
                build.written_bytes += build.ledger.header.total_derived_bytes;
                if build.trigger == SIFT_DTRIG_NONE {
                    build.trigger = SIFT_DTRIG_BASE_L0;
                }
                if c.info.is_null() && scope == SIFT_MSTEP_DONE {
                    sift_maint_stage(SCOPE_REFRESH_PHASE, 1, 1);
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
                c.base_rel.cast(),
                build.ledger.header.synced_base_manifest_version,
            );
            if mseq > build.ledger.corr_ack_seq {
                build.ledger.corr_ack_seq = mseq;
            }
        }
        let cert_changed = derived_cert_changed(&build.ledger, &*c.previous);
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
            &*c.previous,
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
                c.index.cast(),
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
                sift_host_derived_scope_post_publish(c.index, &superseded, c.build);
            }
            sift_host_derived_publish_hooks(c.index.cast(), c.info, false, false, is_more, true);
            if !c.step.is_null()
                && *c.step == SIFT_MSTEP_DONE
                && kind == SIFT_AM_SCOPE
                && build.ledger.n > 0
                && !build.cow_clean
                && sift_host_derived_scope_needs_repack(c.index, c.build)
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
unsafe fn refresh_try_catch(arg: *mut c_void) {
    unsafe {
        let c = &mut *arg.cast::<RefreshTryCtx>();
        let build = &mut *c.build;
        if !build.lookup_view.is_null() {
            sift_derived_list_view_end(build.lookup_view.cast::<CDerivedListBuildView>());
        }
        sift_f2s_bridge_build_end(c.bridge_pin, false);
        sift_f2s_lineage_consumer_end(c.lineage_consumer);
        c.lineage_consumer = -1;
        sift_horizon_read_unguard(c.base_rel.cast(), c.guarded);
        if c.scope_snapshot {
            sift_host_derived_scope_snapshot_end(c.build);
        }
        if !build.ledger.output.is_null() {
            sift_derived_output_end(c.build);
        }
        if !(*c.previous).input.is_null() {
            sift_spool_close((*c.previous).input.cast());
        }
        sift_host_derived_build_guard_catch_finish(c.build);
    }
}
pub(crate) unsafe fn sift_derived_refresh(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const u8,
    populate: bool,
    info: *const sift_abi::PgIndexInfo,
    step: *mut c_int,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_REFRESH);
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
        let mut previous = SiftDerivedLedger::default();
        let build = sift_host_derived_alloc_build();
        let base_rel = sift_host_derived_base_rel(base.cast());
        let kind = sift_host_derived_ops_kind(ops.cast());
        let has_build_op = sift_host_derived_ops_has_build(ops.cast());
        let guarded = !base_rel.is_null() && populate && sift_horizon_read_guard(base_rel.cast());
        let bridge_pin = if !base_rel.is_null() && populate && kind == SIFT_AM_SCOPE {
            sift_f2s_bridge_build_begin(base_rel.cast())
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
                plan =
                    sift_host_derived_plan_get(base_rel.cast(), true, false, &mut mver, &mut trows);
                if checked_epochs_cb(
                    index,
                    base_rel.cast(),
                    ops,
                    plan.cast(),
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
            sift_spool_close(previous.input.cast());
        }
        if scope_snapshot {
            sift_host_derived_scope_snapshot_end(build);
        }
        sift_f2s_lineage_consumer_end(ctx.lineage_consumer);
        sift_horizon_read_unguard(base_rel.cast(), guarded);
        let step_done = step.is_null() || *step == SIFT_MSTEP_DONE;
        let step_active_run = info.is_null()
            && !step.is_null()
            && *step != SIFT_MSTEP_BUSY
            && *step != SIFT_MSTEP_DEFERRED;
        let eff_trigger =
            sift_derived_effective_trigger(sift_maint_step_active(), (*build).trigger as c_int);
        sift_host_derived_refresh_finish_obs(SiftHostDerivedRefreshFinishObsArgs {
            index,
            base_rel: base_rel.cast(),
            _info: info.cast(),
            populate,
            changed: ctx.changed,
            is_scope: kind == SIFT_AM_SCOPE,
            step_done,
            step_active_run,
            derived_state: (*build).ledger.header.derived_state,
            synced_ver: (*build).ledger.header.synced_base_manifest_version,
            written_bytes: (*build).written_bytes,
            reused_batches: (*build).reused_batches,
            rebuilt_batches: (*build).rebuilt_batches,
            eff_trigger,
            start_ts: refresh_start,
            bridge_pin,
            has_io,
            io_snap: io_snap.as_ptr().cast(),
        });
        let unch = sift_f2_derived::orchestrate::eval_payload_unchanged(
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

#[inline]
pub const fn should_defer_to_backpressure(
    has_step: bool,
    has_base: bool,
    building: bool,
    defers_incremental: bool,
) -> bool {
    has_step && has_base && (building || defers_incremental)
}
