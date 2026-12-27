//! Derived refresh check, restart check, step, and maintain orchestration (`refresh.c`).

use core::ffi::c_int;
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::c::sift_host_free;
use crate::host::sift_horizon_read_unguard;

use super::super::derived_ledger_api::dir::{sift_derived_ledger_read, sift_derived_previous};
use super::super::derived_plan_api::derived_epochs_sufficient;
use super::refresh::{
    LAST_REFRESH_PAYLOAD_UNCHANGED, SIFT_AM_PREAGG, SIFT_AM_SCOPE, SIFT_DERIVED_READY,
    SIFT_MSTEP_BUSY, SIFT_MSTEP_DEFERRED, SIFT_MSTEP_DONE, SIFT_MSTEP_MORE, checked_epochs_cb,
    l1_parts_current_cb, sift_derived_ops, sift_fsm_reclaim_maintenance,
    sift_host_derived_check_interrupts, sift_host_derived_ops_kind,
    sift_host_derived_step_budget_spent, sift_maint_step_active, sift_spool_close,
};
use super::step::{
    CManifestMaintainResult, CRefreshMetaSnap, CStepOpen, MAINT_STEP_GONE, SIFT_DTRIG_MANUAL,
    sift_derived_async_build, sift_derived_base_quarantined, sift_derived_refresh,
    sift_derived_refresh_mode, sift_derived_track_col_delta, sift_fsm_meta_pool_drain,
    sift_horizon_read_guard, sift_host_derived_bind_cleanup, sift_host_derived_bind_open,
    sift_host_derived_identity, sift_host_derived_index_quarantined,
    sift_host_derived_maintain_close, sift_host_derived_maintain_open,
    sift_host_derived_meta_note_ok, sift_host_derived_new_gen, sift_host_derived_now_and_io,
    sift_host_derived_ops_has_build, sift_host_derived_ops_refresh_needed,
    sift_host_derived_plan_get, sift_host_derived_plan_hydrate,
    sift_host_derived_progress_begin_rollup, sift_host_derived_progress_end_more,
    sift_host_derived_progress_phase, sift_host_derived_read_meta_snap,
    sift_host_derived_rel_nblocks, sift_host_derived_rel_oid,
    sift_host_derived_request_tail_shrink, sift_host_derived_scope_delta_only,
    sift_host_derived_skip_dep_quarantined, sift_host_derived_step_close,
    sift_host_derived_step_open, sift_host_derived_step_watch_rel,
    sift_host_derived_tail_shrink_standby, sift_host_derived_wal_bytes,
    sift_host_derived_wants_restart_close, sift_host_derived_wants_restart_open,
};
use super::tail::{
    CDerivedPreReclaim, derived_fresh_tail, derived_reclaim_after, derived_reclaim_due,
    derived_reclaim_pre,
};
use crate::preagg::derived::abi::SiftDerivedLedger;
use crate::preagg::derived::abi::SiftDerivedLinkHeader;
use crate::preagg::derived::demand::sift_derived_same_base;
use crate::preagg::derived::refresh::sift_derived_needs_by_state;
use crate::preagg::derived::refresh::sift_derived_reclaim_floor;
use crate::preagg::derived::refresh::sift_derived_reclaim_owed;
use crate::preagg::derived::refresh::sift_derived_reclaim_retry_unfiltered;
use crate::preagg::derived::refresh::sift_derived_should_note_ok;
use crate::preagg::derived::refresh::sift_derived_step_post_refresh;

unsafe fn derived_needs_refresh_impl(
    index: *mut sift_abi::HostRel,
    heap: *mut sift_abi::HostRel,
    check_refresh_mode: bool,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let ops = sift_derived_ops(index);
        if ops.is_null() {
            return false;
        }
        let async_b = sift_derived_async_build(index);
        let async_r = sift_derived_refresh_mode(index) == 1; // SIFT_DERIVED_ASYNC = 1
        if check_refresh_mode && !async_b && !async_r {
            return false;
        }
        let mut guarded = sift_horizon_read_guard(index);
        let mut meta_buf = [0u8; 512];
        let mut meta_snap = CRefreshMetaSnap::default();
        sift_host_derived_read_meta_snap(index, meta_buf.as_mut_ptr().cast(), &mut meta_snap);
        let mut ledger = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
        sift_derived_ledger_read(index, meta_buf.as_ptr().cast(), &mut ledger, true);
        sift_horizon_read_unguard(index, guarded);
        let by_state = sift_derived_needs_by_state(
            ledger.header.derived_state,
            async_b,
            async_r,
            check_refresh_mode,
        );
        if by_state >= 0 {
            return by_state != 0;
        }
        let mut base_buf = [0u8; 64];
        let base_rel = sift_host_derived_bind_open(heap, index, base_buf.as_mut_ptr().cast());
        let bound = !base_rel.is_null();
        let mut same = false;
        let mut identity_ok = false;
        if bound {
            let mut identity = SiftDerivedLinkHeader::default();
            sift_host_derived_identity(base_buf.as_ptr().cast(), index, &mut identity);
            let mut bmeta = [0u8; 512];
            let mut bsnap = CRefreshMetaSnap::default();
            sift_host_derived_read_meta_snap(
                base_rel.cast(),
                bmeta.as_mut_ptr().cast(),
                &mut bsnap,
            );
            identity_ok = sift_derived_same_base(&ledger.header, &identity);
            same =
                identity_ok && ledger.header.synced_base_manifest_version == bsnap.manifest_version;
        }
        let has_build_op = sift_host_derived_ops_has_build(ops.cast());
        let kind = sift_host_derived_ops_kind(ops.cast());
        if identity_ok && !has_build_op {
            let base_guarded = sift_horizon_read_guard(base_rel.cast());
            let mut mver = 0u64;
            let mut trows = 0u64;
            let mut plan = sift_host_derived_plan_get(base_rel, false, true, &mut mver, &mut trows);
            guarded = sift_horizon_read_guard(index);
            sift_host_derived_read_meta_snap(index, meta_buf.as_mut_ptr().cast(), &mut meta_snap);
            sift_derived_ledger_read(index, meta_buf.as_ptr().cast(), &mut ledger, true);
            same = false;
            let epochs_ok =
                derived_epochs_sufficient(index, ops, meta_buf.as_ptr().cast(), &ledger);
            if epochs_ok {
                let mut check = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
                if sift_derived_track_col_delta(ops) {
                    sift_host_derived_plan_hydrate(base_rel, &mut plan);
                }
                same = checked_epochs_cb(
                    index,
                    base_rel,
                    ops,
                    plan,
                    &ledger,
                    meta_snap.derived_links,
                    &mut check,
                );
                if !check.epochs.is_null() {
                    sift_host_free(check.epochs);
                }
            }
            if !same && (epochs_ok || meta_snap.derived_links == 0) {
                sift_derived_previous(index, meta_buf.as_ptr().cast(), &mut ledger);
                same = l1_parts_current_cb(
                    heap,
                    index,
                    base_buf.as_ptr().cast(),
                    ops,
                    &ledger,
                    plan,
                    false,
                    ptr::null(),
                );
            }
            if !ledger.input.is_null() {
                sift_spool_close(ledger.input);
            }
            sift_horizon_read_unguard(index, guarded);
            sift_horizon_read_unguard(base_rel.cast(), base_guarded);
            sift_host_derived_bind_cleanup(heap, base_buf.as_mut_ptr().cast());
            return !same;
        }
        if identity_ok && kind == SIFT_AM_SCOPE && ledger.header.derived_state == SIFT_DERIVED_READY
        {
            let base_guarded = sift_horizon_read_guard(base_rel.cast());
            guarded = sift_horizon_read_guard(index);
            sift_host_derived_read_meta_snap(index, meta_buf.as_mut_ptr().cast(), &mut meta_snap);
            sift_derived_ledger_read(index, meta_buf.as_ptr().cast(), &mut ledger, false);
            let mut mver = 0u64;
            let mut trows = 0u64;
            let plan = sift_host_derived_plan_get(base_rel, false, false, &mut mver, &mut trows);
            same = (same || sift_host_derived_scope_delta_only(base_rel, index, &ledger, plan))
                && !sift_host_derived_ops_refresh_needed(
                    ops.cast(),
                    base_rel,
                    index,
                    &ledger,
                    false,
                );
            sift_horizon_read_unguard(index, guarded);
            sift_horizon_read_unguard(base_rel.cast(), base_guarded);
        }
        sift_host_derived_bind_cleanup(heap, base_buf.as_mut_ptr().cast());
        !same && (bound || ledger.header.derived_state == SIFT_DERIVED_READY)
    }
}

/// Checks if derived index wants restart (`sift_derived_wants_restart`).
///
/// # Safety
/// `index` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_wants_restart(index: *mut sift_abi::HostRel) -> bool {
    // SAFETY: acquires conditional heap+input locks via PG leaf and checks refresh need.
    unsafe {
        let mut heap = ptr::null_mut();
        let mut locks = ptr::null_mut();
        let mut heapoid = 0u32;
        if !sift_host_derived_wants_restart_open(index, &mut heap, &mut locks, &mut heapoid) {
            return false;
        }
        let needed = derived_needs_refresh_impl(index, heap, true);
        sift_host_derived_wants_restart_close(heap, locks, heapoid);
        needed
    }
}

/// Checks if derived index needs refresh (`sift_derived_needs_refresh`).
///
/// # Safety
/// `heap` and `index` must be valid.
pub(crate) unsafe fn sift_derived_needs_refresh(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) -> bool {
    // SAFETY: delegates to `derived_needs_refresh_impl`.
    unsafe { derived_needs_refresh_impl(index, heap, false) }
}

unsafe fn derived_step_impl(indexoid: u32, res: *mut CManifestMaintainResult) -> c_int {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let start = sift_host_derived_now_and_io(ptr::null_mut());
        let wal_before = sift_host_derived_wal_bytes();
        let mut open = CStepOpen::default();
        if !sift_host_derived_step_open(indexoid, !res.is_null(), &mut open) {
            return open.status;
        }
        let blocks_before = open.blocks_before;
        if !res.is_null() {
            (*res).blocks_before = i64::from(blocks_before);
            (*res).blocks_after = i64::from(blocks_before);
        }
        sift_host_derived_step_watch_rel(open.heapoid);
        sift_host_derived_step_watch_rel(indexoid);
        let mut base_buf = [0u8; 64];
        let base_rel =
            sift_host_derived_bind_open(open.heap, open.index, base_buf.as_mut_ptr().cast());
        if !base_rel.is_null() {
            sift_host_derived_step_watch_rel(sift_host_derived_rel_oid(base_rel.cast()));
        }
        let mut step = SIFT_MSTEP_DONE;
        let mut have_meta_after = false;
        let mut fresh_tail = false;
        let mut meta_after = [0u8; 512];
        if base_rel.is_null() && sift_derived_base_quarantined(open.heap, open.index) {
            sift_host_derived_skip_dep_quarantined();
            step = SIFT_MSTEP_DEFERRED;
        } else if !sift_host_derived_index_quarantined(open.index) {
            let began = sift_host_derived_progress_begin_rollup(open.index);
            let is_preagg =
                sift_host_derived_ops_kind(sift_derived_ops(open.index).cast()) == SIFT_AM_PREAGG;
            let pre = if !res.is_null() {
                derived_reclaim_pre(open.index, blocks_before, is_preagg)
            } else {
                CDerivedPreReclaim::default()
            };
            let pass_gen_floor = if !res.is_null() && (pre.quarantined_bloat || !is_preagg) {
                sift_host_derived_new_gen(open.index)
            } else {
                0
            };
            sift_host_derived_progress_phase(c"prepare".as_ptr(), 0);
            let changed = sift_derived_refresh(
                open.heap,
                open.index,
                base_buf.as_ptr().cast(),
                true,
                ptr::null(),
                &mut step,
            );
            sift_host_derived_progress_end_more(began, step == SIFT_MSTEP_MORE);
            let spent = sift_host_derived_step_budget_spent();
            let mut carry_tail = false;
            let mut check_fresh = false;
            let unch = LAST_REFRESH_PAYLOAD_UNCHANGED.load(Ordering::Relaxed);
            sift_derived_step_post_refresh(
                !res.is_null(),
                is_preagg,
                changed,
                unch,
                step == SIFT_MSTEP_DONE,
                (&raw const pre).cast(),
                sift_host_derived_rel_nblocks(open.index) <= blocks_before,
                &mut carry_tail,
                &mut check_fresh,
            );
            fresh_tail = carry_tail
                || (check_fresh
                    && derived_fresh_tail(
                        open.index,
                        blocks_before,
                        meta_after.as_mut_ptr().cast(),
                    ));
            have_meta_after = fresh_tail && !carry_tail;
            if have_meta_after {
                sift_fsm_meta_pool_drain(open.index);
            }
            if changed && !spent && !fresh_tail && sift_host_derived_tail_shrink_standby(open.index)
            {
                sift_fsm_reclaim_maintenance(open.index);
            }
            if res.is_null() && step == SIFT_MSTEP_DONE && derived_reclaim_due(open.index) {
                sift_host_derived_request_tail_shrink(open.index);
            }
            if !res.is_null()
                && step == SIFT_MSTEP_DONE
                && !spent
                && !fresh_tail
                && sift_derived_reclaim_owed((&raw const pre).cast(), changed, is_preagg)
            {
                let mut skip =
                    sift_derived_reclaim_floor((&raw const pre).cast(), changed, pass_gen_floor);
                loop {
                    step = derived_reclaim_after(open.index, ptr::null(), skip);
                    if step == SIFT_MSTEP_MORE && !sift_maint_step_active() {
                        sift_host_derived_check_interrupts();
                    } else if step == SIFT_MSTEP_DONE
                        && skip != 0
                        && pre.quarantined_bloat
                        && sift_derived_reclaim_retry_unfiltered(
                            true,
                            skip,
                            true,
                            sift_host_derived_step_budget_spent(),
                            sift_host_derived_rel_nblocks(open.index),
                            blocks_before,
                            derived_reclaim_due(open.index),
                        )
                    {
                        skip = 0;
                    } else {
                        break;
                    }
                }
            }
            let check_fail = !changed
                && step != SIFT_MSTEP_BUSY
                && step != SIFT_MSTEP_DEFERRED
                && !(step == SIFT_MSTEP_MORE && spent);
            let failures = if check_fail {
                let mut mbuf = [0u8; 512];
                let mut msnap = CRefreshMetaSnap::default();
                sift_host_derived_read_meta_snap(open.index, mbuf.as_mut_ptr().cast(), &mut msnap);
                msnap.failures_consec
            } else {
                0
            };
            if sift_derived_should_note_ok(
                changed,
                step == SIFT_MSTEP_BUSY,
                step == SIFT_MSTEP_DEFERRED,
                step == SIFT_MSTEP_MORE,
                spent,
                failures,
            ) {
                sift_host_derived_meta_note_ok(open.index, start);
            }
        }
        let mut blocks_after = 0u32;
        sift_host_derived_step_close(
            &open,
            base_buf.as_mut_ptr().cast(),
            step,
            start,
            wal_before,
            fresh_tail,
            have_meta_after,
            meta_after.as_ptr().cast(),
            &mut blocks_after,
        );
        if !res.is_null() {
            (*res).blocks_after = i64::from(blocks_after);
        }
        let _ = (MAINT_STEP_GONE, SIFT_DTRIG_MANUAL);
        step
    }
}

/// Runs one maintenance step on a derived index (`sift_derived_step`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_step(indexoid: u32) -> c_int {
    // SAFETY: delegates to `derived_step_impl`.
    unsafe { derived_step_impl(indexoid, ptr::null_mut()) }
}

/// Runs full synchronous maintenance on a derived index (`sift_derived_maintain`).
///
/// # Safety
/// `res` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_maintain(indexoid: u32, res: *mut CManifestMaintainResult) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let heap = sift_host_derived_maintain_open(indexoid);
        let mut blocks_before = i64::from(INVALID_BLOCK_NUMBER);
        loop {
            sift_host_derived_check_interrupts();
            (*res).step = (derived_step_impl(indexoid, res)) as u32;
            if blocks_before == i64::from(INVALID_BLOCK_NUMBER) {
                blocks_before = (*res).blocks_before;
            }
            if (*res).step != SIFT_MSTEP_MORE as u32 || sift_maint_step_active() {
                break;
            }
        }
        (*res).blocks_before = blocks_before;
        (*res).busy = (*res).step == SIFT_MSTEP_BUSY as u32;
        sift_host_derived_maintain_close(heap.cast());
    }
}
