use crate::guard::opt_slice;
use crate::preagg::derived::abi::{
    SiftDerivedLedger, SiftDerivedResumeCursor, SiftDerivedSourcePart,
};
use core::ffi::c_int;
use sift_f2_derived::dir_codec::{ComputeRefreshResumeArgs, compute_refresh_resume};
use sift_f2_derived::ledger::SIFT_DERIVED_DIAG_HAS_DIRTY;
use sift_f2_derived::orchestrate::{
    LedgerFacts, PublishDiff, Reclaim, SiftDerivedRun, effective_refresh_trigger,
    eval_step_post_refresh, needs_refresh_by_state, parallel_admission, publish_needed,
    reclaim_floor, reclaim_owed, refresh_trigger, schedule_due,
};
use sift_f2_wire::epoch_wire::SiftDerivedResumeCursor as WireResume;
/// C-ABI mirror of `SiftDerivedPreReclaim` in `src/col/f2/derived/derived.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedPreReclaim {
    pub clean: bool,
    pub bloated: bool,
    pub quarantined_bloat: bool,
}
const fn reclaim(p: SiftDerivedPreReclaim) -> Reclaim {
    Reclaim {
        clean: p.clean,
        bloated: p.bloated,
        quarantined_bloat: p.quarantined_bloat,
    }
}
const fn facts(l: &SiftDerivedLedger) -> LedgerFacts {
    LedgerFacts {
        v3: l.v3,
        state: l.header.derived_state,
        link_mode: l.header.link_mode,
        resume_gen: l.resume.src_gen,
        synced_version: l.header.synced_base_manifest_version,
        validated_version: l.validated.part_gen,
        validated_count: l.validated.count,
        records: l.n,
        has_dv: l.has_dv,
        keyed: l.keyed,
    }
}
const fn to_wire(c: SiftDerivedResumeCursor) -> WireResume {
    WireResume {
        src_gen: c.src_gen,
        granule: c.granule,
        flags: c.flags,
    }
}
pub(crate) fn sift_derived_refresh_trigger(current: c_int, rebuild_reasons: u16) -> c_int {
    refresh_trigger(current as u32, rebuild_reasons) as i32
}
pub(crate) unsafe fn sift_derived_parallel_admission(
    parts: *const SiftDerivedSourcePart,
    n: c_int,
    full: bool,
    cap: u64,
    workers: c_int,
) -> c_int {
    let parts = unsafe { opt_slice(parts, n.max(0) as usize) };
    parallel_admission(parts.iter().map(|p| p.part.nbytes), full, cap, workers)
}
pub(crate) fn sift_derived_run_carried(run: &mut SiftDerivedRun, disp: u8, outside_window: bool) {
    run.carried(disp, outside_window);
}
pub(crate) struct SiftDerivedRunResumeArgs<'a0, 'a1, 'a2> {
    pub(crate) run: &'a0 SiftDerivedRun,
    pub(crate) budget_deferred: bool,
    pub(crate) last_planned_gen: u64,
    pub(crate) target_gen: u64,
    pub(crate) cursor: &'a1 SiftDerivedResumeCursor,
    pub(crate) next: &'a2 SiftDerivedResumeCursor,
    pub(crate) candidate_granules: u64,
    pub(crate) granules_read: u64,
    pub(crate) ledger: *mut SiftDerivedLedger,
}
pub(crate) unsafe fn sift_derived_run_resume(
    SiftDerivedRunResumeArgs {
        run,
        budget_deferred,
        last_planned_gen,
        target_gen,
        cursor,
        next,
        candidate_granules,
        granules_read,
        ledger,
    }: SiftDerivedRunResumeArgs<'_, '_, '_>,
) {
    let (run, cursor, next, ledger) = unsafe { (&*run, *cursor, *next, &mut *ledger) };
    let found = compute_refresh_resume(ComputeRefreshResumeArgs {
        more: run.more,
        did_work: run.did_work,
        plan_budget_deferred: budget_deferred,
        last_planned_gen,
        target_gen,
        prev_cursor: to_wire(cursor),
        next_cursor: to_wire(next),
        remaining_after: run.remaining_after,
        candidate_granules,
        granules_read,
    });
    ledger.resume = SiftDerivedResumeCursor {
        src_gen: found.resume.src_gen,
        granule: found.resume.granule,
        flags: found.resume.flags,
    };
    ledger.diag_dirty_granules = found.diag_dirty_granules;
    ledger.diag_flags &= !SIFT_DERIVED_DIAG_HAS_DIRTY;
    if found.diag_has_dirty {
        ledger.diag_flags |= SIFT_DERIVED_DIAG_HAS_DIRTY;
    }
}
pub(crate) fn sift_derived_epochs_checkable(ledger: &SiftDerivedLedger, links: u32) -> bool {
    facts(ledger).epochs_checkable(links)
}
pub(crate) fn sift_derived_epochs_at(ledger: &SiftDerivedLedger, manifest_version: u64) -> bool {
    facts(ledger).epochs_at(manifest_version)
}
pub(crate) fn sift_derived_can_skip_unchanged(ledger: &SiftDerivedLedger) -> bool {
    facts(ledger).can_skip_unchanged()
}
pub(crate) fn sift_derived_defers_to_backpressure(ledger: &SiftDerivedLedger) -> bool {
    facts(ledger).defers_to_backpressure()
}
pub(crate) unsafe fn sift_derived_watermark_stale(
    previous: *const SiftDerivedLedger,
    fresh: &SiftDerivedLedger,
) -> bool {
    unsafe {
        let (previous, fresh) = (&*previous, &*fresh);
        let n = previous.validated.count as usize;
        let same = fresh.validated.count == previous.validated.count && {
            let (a, b) = (opt_slice(previous.epochs, n), opt_slice(fresh.epochs, n));
            a.len() == b.len()
                && a.iter().zip(b).all(|(a, b)| {
                    (a.src_gen, a.dv_gen, a.ndead, a.part_id, a.settled)
                        == (b.src_gen, b.dv_gen, b.ndead, b.part_id, b.settled)
                })
        };
        facts(previous).watermark_stale(fresh.validated.count, same)
    }
}
pub(crate) unsafe fn sift_derived_schedule_due(
    populate: bool,
    current: bool,
    creating: bool,
    link_mode: u8,
    previous: *const SiftDerivedLedger,
) -> bool {
    let previous = facts(unsafe { &*previous });
    let granule = LedgerFacts {
        link_mode,
        ..LedgerFacts::default()
    }
    .granule_links();
    schedule_due(populate, current, creating, granule, &previous)
}
pub(crate) fn sift_derived_needs_by_state(
    state: u8,
    async_build: bool,
    async_mode: bool,
    check_mode: bool,
) -> c_int {
    needs_refresh_by_state(state, async_build, async_mode, check_mode).map_or(-1, c_int::from)
}
pub(crate) unsafe fn sift_derived_publish_needed(
    next: &SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    records_same: bool,
    cert_changed: bool,
    full_rebuild: bool,
) -> bool {
    let (next, previous) = unsafe { (&*next, &*previous) };
    let totals_changed = next.links_base_rows != previous.links_base_rows
        || next.scope_absorbed != previous.scope_absorbed
        || next.header.total_linked_rows != previous.header.total_linked_rows
        || next.corr_ack_seq != previous.corr_ack_seq
        || next.resume != previous.resume;
    let diff = PublishDiff {
        records_same,
        cert_changed,
        totals_changed,
        synced_changed: next.header.synced_base_manifest_version
            != previous.header.synced_base_manifest_version,
        full_rebuild,
    };
    publish_needed(diff, &facts(previous))
}
pub(crate) unsafe fn sift_derived_reclaim_owed(
    pre: *const SiftDerivedPreReclaim,
    changed: bool,
    preagg: bool,
) -> bool {
    reclaim_owed(reclaim(unsafe { *pre }), changed, preagg)
}
pub(crate) unsafe fn sift_derived_reclaim_floor(
    pre: *const SiftDerivedPreReclaim,
    changed: bool,
    pass_floor: u64,
) -> u64 {
    reclaim_floor(reclaim(unsafe { *pre }), changed, pass_floor)
}
pub(crate) fn sift_derived_effective_trigger(step_active: bool, trigger: c_int) -> c_int {
    effective_refresh_trigger(step_active, trigger as u32) as i32
}
pub(crate) struct SiftDerivedStepPostRefreshArgs<'a0, 'a1> {
    pub(crate) has_res: bool,
    pub(crate) is_preagg: bool,
    pub(crate) changed: bool,
    pub(crate) payload_unchanged: bool,
    pub(crate) step_done: bool,
    pub(crate) pre: *const SiftDerivedPreReclaim,
    pub(crate) blocks_not_grown: bool,
    pub(crate) carry_tail_out: &'a0 mut bool,
    pub(crate) check_fresh_out: &'a1 mut bool,
}
pub(crate) unsafe fn sift_derived_step_post_refresh(
    SiftDerivedStepPostRefreshArgs {
        has_res,
        is_preagg,
        changed,
        payload_unchanged,
        step_done,
        pre,
        blocks_not_grown,
        carry_tail_out,
        check_fresh_out,
    }: SiftDerivedStepPostRefreshArgs<'_, '_>,
) {
    let res = eval_step_post_refresh(
        has_res,
        is_preagg,
        changed,
        payload_unchanged,
        step_done,
        reclaim(unsafe { *pre }),
        blocks_not_grown,
    );
    *carry_tail_out = res.carry_tail;
    *check_fresh_out = res.check_fresh_tail;
}
