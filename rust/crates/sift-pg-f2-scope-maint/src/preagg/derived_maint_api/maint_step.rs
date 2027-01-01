use super::super::derived_ledger_api::dir::{sift_derived_ledger_read, sift_derived_previous};
use super::super::derived_plan_api::freshness::derived_epochs_sufficient;
use super::refresh::{
    LAST_REFRESH_PAYLOAD_UNCHANGED, SIFT_AM_PREAGG, SIFT_AM_SCOPE, SIFT_DERIVED_READY, SIFT_MSTEP_BUSY,
    SIFT_MSTEP_DEFERRED, SIFT_MSTEP_DONE, SIFT_MSTEP_MORE, checked_epochs_cb, l1_parts_current_cb, sift_derived_ops,
    sift_fsm_reclaim_maintenance, sift_host_derived_check_interrupts, sift_host_derived_ops_kind,
    sift_host_derived_step_budget_spent, sift_maint_step_active,
};
use super::step::{
    CManifestMaintainResult, CRefreshMetaSnap, CStepOpen, MAINT_STEP_GONE, SIFT_DTRIG_MANUAL, sift_derived_async_build,
    sift_derived_base_quarantined, sift_derived_refresh, sift_derived_refresh_mode, sift_derived_track_col_delta,
    sift_fsm_meta_pool_drain, sift_horizon_read_guard, sift_host_derived_bind_cleanup, sift_host_derived_bind_open,
    sift_host_derived_identity, sift_host_derived_index_quarantined, sift_host_derived_maintain_close,
    sift_host_derived_maintain_open, sift_host_derived_meta_note_ok, sift_host_derived_new_gen,
    sift_host_derived_now_and_io, sift_host_derived_ops_has_build, sift_host_derived_ops_refresh_needed,
    sift_host_derived_plan_get, sift_host_derived_plan_hydrate, sift_host_derived_progress_begin_rollup,
    sift_host_derived_progress_end_more, sift_host_derived_progress_phase, sift_host_derived_read_meta_snap,
    sift_host_derived_rel_nblocks, sift_host_derived_rel_oid, sift_host_derived_request_tail_shrink,
    sift_host_derived_scope_delta_only, sift_host_derived_skip_dep_quarantined, sift_host_derived_step_close,
    sift_host_derived_step_open, sift_host_derived_step_watch_rel, sift_host_derived_tail_shrink_standby,
    sift_host_derived_wal_bytes,
};
use super::tail::{derived_fresh_tail, derived_reclaim_after, derived_reclaim_due, derived_reclaim_pre};
use crate::host::sift_horizon_read_unguard;
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedLinkHeader};
use crate::preagg::derived::demand::sift_derived_same_base;
use crate::preagg::pdl::derived_run::sift_host_derived_index_heap_oid;
use crate::scope::store::pg::probe::input_locks::InputLocks;
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::orchestrate::{
    Reclaim, eval_step_post_refresh, needs_refresh_by_state, reclaim_floor, reclaim_owed,
};
use sift_pg_base::pg::{LockMode, OpenRel};

#[inline]
pub const fn restart_self_heal_needed(check_refresh_mode: bool, failures_consec: u32) -> bool {
    check_refresh_mode && failures_consec > 0
}

#[inline]
pub const fn should_reclaim_after_step(
    changed: bool,
    step_more: bool,
    spent: bool,
    fresh_tail: bool,
    standby_ok: bool,
) -> bool {
    step_more || (changed && !spent && !fresh_tail && standby_ok)
}

unsafe fn derived_needs_refresh_impl(
    index: &sift_abi::HostRel,
    heap: &sift_abi::HostRel,
    check_refresh_mode: bool,
) -> bool {
    unsafe {
        let ops = sift_derived_ops(Some(index));
        let async_b = sift_derived_async_build(index);
        let async_r = sift_derived_refresh_mode(index) == 1; // SIFT_DERIVED_ASYNC = 1
        if check_refresh_mode && !async_b && !async_r {
            return false;
        }
        let mut guarded = sift_horizon_read_guard(index.as_ptr());
        let mut meta_buf = [0u8; 512];
        let mut meta_snap = CRefreshMetaSnap::default();
        sift_host_derived_read_meta_snap(Some(index), meta_buf.as_mut_ptr().cast(), &mut meta_snap);
        let mut ledger = SiftDerivedLedger::default();
        sift_derived_ledger_read(index.as_ptr(), meta_buf.as_ptr().cast(), &mut ledger, true);
        sift_horizon_read_unguard(index.as_ptr(), guarded);
        if restart_self_heal_needed(check_refresh_mode, meta_snap.failures_consec) {
            return true;
        }
        let state = ledger.header.derived_state;
        if let Some(owed) = needs_refresh_by_state(state, async_b, async_r, check_refresh_mode) {
            return owed;
        }
        let mut base_buf = [0u8; 64];
        let base_rel = sift_host_derived_bind_open(heap, index, base_buf.as_mut_ptr().cast());
        let bound = !base_rel.is_null();
        let (mut same, mut identity_ok) = (false, false);
        if bound {
            let mut identity = SiftDerivedLinkHeader::default();
            sift_host_derived_identity(base_buf.as_ptr().cast(), Some(index), &mut identity);
            let mut bmeta = [0u8; 512];
            let mut bsnap = CRefreshMetaSnap::default();
            sift_host_derived_read_meta_snap(
                base_rel.cast::<sift_abi::HostRel>().as_ref(),
                bmeta.as_mut_ptr().cast(),
                &mut bsnap,
            );
            identity_ok = sift_derived_same_base(&ledger.header, &identity);
            same = identity_ok && ledger.header.synced_base_manifest_version == bsnap.manifest_version;
        }
        let has_build_op = sift_host_derived_ops_has_build(ops);
        let kind = sift_host_derived_ops_kind(ops);
        if identity_ok && !has_build_op {
            let base_guarded = sift_horizon_read_guard(base_rel.cast());
            let (mut mver, mut trows) = (0u64, 0u64);
            let mut plan = sift_host_derived_plan_get(
                base_rel.cast::<sift_abi::HostRel>().as_ref(),
                false,
                true,
                &mut mver,
                &mut trows,
            );
            guarded = sift_horizon_read_guard(index.as_ptr());
            sift_host_derived_read_meta_snap(Some(index), meta_buf.as_mut_ptr().cast(), &mut meta_snap);
            sift_derived_ledger_read(index.as_ptr(), meta_buf.as_ptr().cast(), &mut ledger, true);
            same = false;
            let epochs_ok = derived_epochs_sufficient(Some(index), ops, meta_buf.as_ptr().cast(), &ledger);
            if epochs_ok {
                let mut check = SiftDerivedLedger::default();
                if sift_derived_track_col_delta(ops) {
                    sift_host_derived_plan_hydrate(base_rel.cast::<sift_abi::HostRel>().as_ref(), &mut plan);
                }
                same = checked_epochs_cb(
                    Some(index),
                    &*base_rel.cast::<sift_abi::HostRel>(),
                    ops,
                    plan.cast(),
                    &ledger,
                    meta_snap.derived_links,
                    &mut check,
                );
                check.epochs.free();
            }
            if !same && (epochs_ok || meta_snap.derived_links == 0) {
                sift_derived_previous(Some(index), meta_buf.as_ptr().cast(), &mut ledger);
                same =
                    l1_parts_current_cb(heap, index, base_buf.as_ptr().cast(), ops, &ledger, plan.cast(), false, &[]);
            }
            if let Some(input) = ledger.input {
                input.close();
            }
            sift_horizon_read_unguard(index.as_ptr(), guarded);
            sift_horizon_read_unguard(base_rel.cast(), base_guarded);
            sift_host_derived_bind_cleanup(heap, base_buf.as_mut_ptr().cast());
            return !same;
        }
        if identity_ok && kind == SIFT_AM_SCOPE && ledger.header.derived_state == SIFT_DERIVED_READY {
            let base_guarded = sift_horizon_read_guard(base_rel.cast());
            guarded = sift_horizon_read_guard(index.as_ptr());
            sift_host_derived_read_meta_snap(Some(index), meta_buf.as_mut_ptr().cast(), &mut meta_snap);
            sift_derived_ledger_read(index.as_ptr(), meta_buf.as_ptr().cast(), &mut ledger, false);
            let (mut mver, mut trows) = (0u64, 0u64);
            let plan = sift_host_derived_plan_get(
                base_rel.cast::<sift_abi::HostRel>().as_ref(),
                false,
                false,
                &mut mver,
                &mut trows,
            );
            same = (same
                || sift_host_derived_scope_delta_only(
                    base_rel.cast::<sift_abi::HostRel>().as_ref(),
                    index,
                    &ledger,
                    plan.cast(),
                ))
                && !sift_host_derived_ops_refresh_needed(
                    ops,
                    base_rel.cast::<sift_abi::HostRel>().as_ref(),
                    index,
                    &ledger,
                    false,
                );
            sift_horizon_read_unguard(index.as_ptr(), guarded);
            sift_horizon_read_unguard(base_rel.cast(), base_guarded);
        }
        sift_host_derived_bind_cleanup(heap, base_buf.as_mut_ptr().cast());
        !same && (bound || ledger.header.derived_state == SIFT_DERIVED_READY)
    }
}
pub unsafe extern "C" fn sift_derived_wants_restart(index: *mut sift_abi::HostRel) -> bool {
    unsafe {
        let index = &*index;
        crate::pg_result_val(Some(index), || {
            let oid = sift_host_derived_index_heap_oid(index);
            let mut heap_lock = InputLocks::default();
            if !heap_lock.add(oid)? {
                return Ok(false);
            }
            let Some(heap) = OpenRel::existing(oid, LockMode::NO_LOCK)? else {
                return Ok(false);
            };
            let Some(_inputs) = InputLocks::of_derived(&heap, index)? else {
                return Ok(false);
            };
            Ok(derived_needs_refresh_impl(index, &heap, true))
        })
    }
}
pub(crate) unsafe fn sift_derived_needs_refresh(heap: &sift_abi::HostRel, index: &sift_abi::HostRel) -> bool {
    unsafe { derived_needs_refresh_impl(index, heap, false) }
}
unsafe fn derived_step_impl(indexoid: u32, res: *mut CManifestMaintainResult) -> c_int {
    unsafe {
        let start = sift_host_derived_now_and_io(ptr::null_mut());
        let wal_before = sift_host_derived_wal_bytes();
        let mut open = CStepOpen::default();
        if !sift_host_derived_step_open(indexoid, !res.is_null(), &mut open) {
            return open.status;
        }
        let blocks_before = open.blocks_before;
        if !res.is_null() {
            let res = &mut *res;
            res.blocks_before = i64::from(blocks_before);
            res.blocks_after = i64::from(blocks_before);
        }
        sift_host_derived_step_watch_rel(open.heapoid);
        sift_host_derived_step_watch_rel(indexoid);
        let mut base_buf = [0u8; 64];
        let base_rel = sift_host_derived_bind_open(
            sift_pg_base::pg::held(open.heap),
            sift_pg_base::pg::held(open.index),
            base_buf.as_mut_ptr().cast(),
        );
        if !base_rel.is_null() {
            sift_host_derived_step_watch_rel(sift_host_derived_rel_oid(base_rel.cast::<sift_abi::HostRel>().as_ref()));
        }
        let mut step = SIFT_MSTEP_DONE;
        let (mut have_meta_after, mut fresh_tail) = (false, false);
        let mut meta_after = [0u8; 512];
        if base_rel.is_null() && sift_derived_base_quarantined(&*open.heap, &*open.index) {
            sift_host_derived_skip_dep_quarantined();
            step = SIFT_MSTEP_DEFERRED;
        } else if !sift_host_derived_index_quarantined(&*open.index) {
            let began = sift_host_derived_progress_begin_rollup(&*open.index);
            let is_preagg =
                sift_host_derived_ops_kind(sift_derived_ops(open.index.cast::<sift_abi::HostRel>().as_ref()))
                    == SIFT_AM_PREAGG;
            let pre = if !res.is_null() {
                derived_reclaim_pre(&*open.index, blocks_before, is_preagg)
            } else {
                Reclaim::default()
            };
            let pass_gen_floor = if !res.is_null() && (pre.quarantined_bloat || !is_preagg) {
                sift_host_derived_new_gen(&*open.index)
            } else {
                0
            };
            sift_host_derived_progress_phase(c"prepare".as_ptr(), 0);
            let changed = sift_derived_refresh(
                &*open.heap,
                open.index.cast::<sift_abi::HostRel>().as_ref(),
                base_buf.as_ptr().cast(),
                true,
                ptr::null(),
                &mut step,
            );
            sift_host_derived_progress_end_more(began, step == SIFT_MSTEP_MORE);
            let spent = sift_host_derived_step_budget_spent();
            let unch = LAST_REFRESH_PAYLOAD_UNCHANGED.load(Ordering::Relaxed);
            let post = eval_step_post_refresh(
                !res.is_null(),
                is_preagg,
                changed,
                unch,
                step == SIFT_MSTEP_DONE,
                pre,
                sift_host_derived_rel_nblocks(open.index.cast::<sift_abi::HostRel>().as_ref()) <= blocks_before,
            );
            fresh_tail = post.carry_tail
                || (post.check_fresh_tail
                    && derived_fresh_tail(&*open.index, blocks_before, meta_after.as_mut_ptr().cast()));
            have_meta_after = fresh_tail && !post.carry_tail;
            if have_meta_after {
                sift_fsm_meta_pool_drain(&*open.index);
            }
            let step_more = step == SIFT_MSTEP_MORE;
            let standby_ok =
                !step_more && changed && !spent && !fresh_tail && sift_host_derived_tail_shrink_standby(&*open.index);
            if should_reclaim_after_step(changed, step_more, spent, fresh_tail, standby_ok) {
                sift_fsm_reclaim_maintenance(&*open.index);
            }
            if res.is_null()
                && step == SIFT_MSTEP_DONE
                && derived_reclaim_due(open.index.cast::<sift_abi::HostRel>().as_ref())
            {
                sift_host_derived_request_tail_shrink(&*open.index);
            }
            if !res.is_null()
                && step == SIFT_MSTEP_DONE
                && !spent
                && !fresh_tail
                && reclaim_owed(pre, changed, is_preagg)
            {
                let mut skip = reclaim_floor(pre, changed, pass_gen_floor);
                loop {
                    step = derived_reclaim_after(open.index, ptr::null(), skip);
                    if step == SIFT_MSTEP_MORE && !sift_maint_step_active() {
                        sift_host_derived_check_interrupts();
                    } else if step == SIFT_MSTEP_DONE
                        && skip != 0
                        && pre.quarantined_bloat
                        && sift_f2_derived::orchestrate::should_retry_reclaim_unfiltered(
                            true,
                            skip,
                            true,
                            sift_host_derived_step_budget_spent(),
                            sift_host_derived_rel_nblocks(open.index.cast::<sift_abi::HostRel>().as_ref()),
                            blocks_before,
                            derived_reclaim_due(open.index.cast::<sift_abi::HostRel>().as_ref()),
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
                sift_host_derived_read_meta_snap(
                    open.index.cast::<sift_abi::HostRel>().as_ref(),
                    mbuf.as_mut_ptr().cast(),
                    &mut msnap,
                );
                msnap.failures_consec
            } else {
                0
            };
            if sift_f2_derived::orchestrate::should_note_step_ok(
                changed,
                step == SIFT_MSTEP_BUSY,
                step == SIFT_MSTEP_DEFERRED,
                step == SIFT_MSTEP_MORE,
                spent,
                failures,
            ) {
                sift_host_derived_meta_note_ok(&*open.index, start);
            }
        }
        let mut blocks_after = 0u32;
        sift_host_derived_step_close(
            open,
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
pub extern "C" fn sift_derived_step(indexoid: u32) -> c_int {
    unsafe { derived_step_impl(indexoid, ptr::null_mut()) }
}
pub unsafe extern "C" fn sift_derived_maintain(indexoid: u32, res: *mut CManifestMaintainResult) {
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
        let res_ref = &mut *res;
        res_ref.blocks_before = blocks_before;
        res_ref.busy = res_ref.step == SIFT_MSTEP_BUSY as u32;
        sift_host_derived_maintain_close(heap.cast());
    }
}
