//! C-ABI exports backing `src/col/f2/derived/refresh.c` (`sift-f2-derived::orchestrate`).

use core::ffi::c_int;

use sift_f2_derived::dir_codec::compute_refresh_resume;
use sift_f2_derived::ledger::SIFT_DERIVED_DIAG_HAS_DIRTY;
use sift_f2_derived::orchestrate::{
    LedgerFacts, PublishDiff, Reclaim, SiftDerivedRun, derived_needs_refresh_step,
    effective_refresh_trigger, eval_payload_unchanged, eval_step_post_refresh,
    needs_refresh_by_state, parallel_admission, publish_needed, reclaim_floor, reclaim_owed,
    refresh_trigger, schedule_due, should_certify_lookup, should_note_step_ok,
    should_retry_reclaim_unfiltered, should_run_ops_finish,
};
use sift_f2_wire::epoch_wire::SiftDerivedResumeCursor as WireResume;

use super::derived_abi::{SiftDerivedLedger, SiftDerivedResumeCursor, SiftDerivedSourcePart};
use crate::guard::opt_slice;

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

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_refresh_trigger(current: c_int, rebuild_reasons: u16) -> c_int {
    refresh_trigger(current as u32, rebuild_reasons) as c_int
}

/// # Safety
/// `parts` covers `n` source parts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_parallel_admission(
    parts: *const SiftDerivedSourcePart,
    n: c_int,
    full: bool,
    cap: u64,
    workers: c_int,
) -> c_int {
    // SAFETY: `parts` covers `n` entries per the caller contract.
    let parts = unsafe { opt_slice(parts, n.max(0) as usize) };
    parallel_admission(parts.iter().map(|p| p.part.nbytes), full, cap, workers)
}

/// # Safety
/// `run` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_run_carried(
    run: *mut SiftDerivedRun,
    disp: u8,
    outside_window: bool,
) {
    // SAFETY: `run` is writable per the caller contract.
    unsafe { &mut *run }.carried(disp, outside_window);
}

/// Stores where the next step resumes and the dirtiness status reports meanwhile.
///
/// # Safety
/// `run`, `cursor`, `next` are readable and `ledger` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_run_resume(
    run: *const SiftDerivedRun,
    budget_deferred: bool,
    last_planned_gen: u64,
    target_gen: u64,
    cursor: *const SiftDerivedResumeCursor,
    next: *const SiftDerivedResumeCursor,
    candidate_granules: u64,
    granules_read: u64,
    ledger: *mut SiftDerivedLedger,
) {
    // SAFETY: all pointers are valid per the caller contract.
    let (run, cursor, next, ledger) = unsafe { (&*run, *cursor, *next, &mut *ledger) };
    let found = compute_refresh_resume(
        run.more,
        run.did_work,
        budget_deferred,
        last_planned_gen,
        target_gen,
        to_wire(cursor),
        to_wire(next),
        run.remaining_after,
        candidate_granules,
        granules_read,
    );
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

/// # Safety
/// `ledger` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_epochs_checkable(
    ledger: *const SiftDerivedLedger,
    links: u32,
) -> bool {
    // SAFETY: `ledger` is readable per the caller contract.
    facts(unsafe { &*ledger }).epochs_checkable(links)
}

/// # Safety
/// `ledger` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_epochs_at(
    ledger: *const SiftDerivedLedger,
    manifest_version: u64,
) -> bool {
    // SAFETY: `ledger` is readable per the caller contract.
    facts(unsafe { &*ledger }).epochs_at(manifest_version)
}

/// # Safety
/// `ledger` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_can_skip_unchanged(ledger: *const SiftDerivedLedger) -> bool {
    // SAFETY: `ledger` is readable per the caller contract.
    facts(unsafe { &*ledger }).can_skip_unchanged()
}

/// # Safety
/// `ledger` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_defers_to_backpressure(
    ledger: *const SiftDerivedLedger,
) -> bool {
    // SAFETY: `ledger` is readable per the caller contract.
    facts(unsafe { &*ledger }).defers_to_backpressure()
}

/// Whether the published watermark no longer matches the freshly captured epochs.
///
/// # Safety
/// Both ledgers are readable and their `epochs` cover `validated.count` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_watermark_stale(
    previous: *const SiftDerivedLedger,
    fresh: *const SiftDerivedLedger,
) -> bool {
    // SAFETY: both ledgers are readable per the caller contract.
    let (previous, fresh) = unsafe { (&*previous, &*fresh) };
    let n = previous.validated.count as usize;
    let same = fresh.validated.count == previous.validated.count && {
        // SAFETY: both epoch arrays cover the shared validated count.
        let (a, b) = unsafe { (opt_slice(previous.epochs, n), opt_slice(fresh.epochs, n)) };
        a.len() == b.len()
            && a.iter().zip(b).all(|(a, b)| {
                (a.src_gen, a.dv_gen, a.ndead, a.part_id, a.settled)
                    == (b.src_gen, b.dv_gen, b.ndead, b.part_id, b.settled)
            })
    };
    facts(previous).watermark_stale(fresh.validated.count, same)
}

/// # Safety
/// `previous` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_schedule_due(
    populate: bool,
    current: bool,
    creating: bool,
    link_mode: u8,
    previous: *const SiftDerivedLedger,
) -> bool {
    // SAFETY: `previous` is readable per the caller contract.
    let previous = facts(unsafe { &*previous });
    let granule = LedgerFacts {
        link_mode,
        ..LedgerFacts::default()
    }
    .granule_links();
    schedule_due(populate, current, creating, granule, &previous)
}

/// -1 when the base must be looked at, else whether a refresh is owed.
#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_needs_by_state(
    state: u8,
    async_build: bool,
    async_mode: bool,
    check_mode: bool,
) -> c_int {
    needs_refresh_by_state(state, async_build, async_mode, check_mode).map_or(-1, c_int::from)
}

/// Whether the built ledger differs from the published one in a way worth writing.
///
/// # Safety
/// Both ledgers are readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_publish_needed(
    next: *const SiftDerivedLedger,
    previous: *const SiftDerivedLedger,
    records_same: bool,
    cert_changed: bool,
    full_rebuild: bool,
) -> bool {
    // SAFETY: both ledgers are readable per the caller contract.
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

/// # Safety
/// `pre` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_reclaim_owed(
    pre: *const SiftDerivedPreReclaim,
    changed: bool,
    preagg: bool,
) -> bool {
    // SAFETY: `pre` is readable per the caller contract.
    reclaim_owed(reclaim(unsafe { *pre }), changed, preagg)
}

/// # Safety
/// `pre` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_reclaim_floor(
    pre: *const SiftDerivedPreReclaim,
    changed: bool,
    pass_floor: u64,
) -> u64 {
    // SAFETY: `pre` is readable per the caller contract.
    reclaim_floor(reclaim(unsafe { *pre }), changed, pass_floor)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_should_run_finish(
    has_finish: bool,
    more: bool,
    building: bool,
    is_global_preagg: bool,
) -> bool {
    should_run_ops_finish(has_finish, more, building, is_global_preagg)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_should_certify_lookup(
    has_lookup_view: bool,
    more: bool,
    prev_certified: bool,
) -> bool {
    should_certify_lookup(has_lookup_view, more, prev_certified)
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_derived_needs_refresh_step(
    has_output: bool,
    scope_snapshot: bool,
    same_base: bool,
    same_mode: bool,
    has_plan: bool,
    has_ops_build: bool,
    state_changed: bool,
    synced_changed: bool,
    scope_delta_only: bool,
    ops_refresh_needed: bool,
) -> bool {
    derived_needs_refresh_step(
        has_output,
        scope_snapshot,
        same_base,
        same_mode,
        has_plan,
        has_ops_build,
        state_changed,
        synced_changed,
        scope_delta_only,
        ops_refresh_needed,
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_payload_unchanged(
    changed: bool,
    written_bytes: u64,
    rebuilt_batches: u64,
    prev_n: c_int,
    next_n: c_int,
    prev_bytes: u64,
    next_bytes: u64,
) -> bool {
    eval_payload_unchanged(
        changed,
        written_bytes,
        rebuilt_batches,
        prev_n,
        next_n,
        prev_bytes,
        next_bytes,
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_effective_trigger(step_active: bool, trigger: c_int) -> c_int {
    effective_refresh_trigger(step_active, trigger as u32) as c_int
}

/// Evaluates `derived_step` post-refresh tail/floor decisions (`refresh.c`).
///
/// # Safety
/// `pre` is readable; output bool pointers are writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_derived_step_post_refresh(
    has_res: bool,
    is_preagg: bool,
    changed: bool,
    payload_unchanged: bool,
    step_done: bool,
    pre: *const SiftDerivedPreReclaim,
    blocks_not_grown: bool,
    carry_tail_out: *mut bool,
    check_fresh_out: *mut bool,
) {
    // SAFETY: `pre` is readable and outputs are writable.
    let res = eval_step_post_refresh(
        has_res,
        is_preagg,
        changed,
        payload_unchanged,
        step_done,
        reclaim(unsafe { *pre }),
        blocks_not_grown,
    );
    // SAFETY: outputs are writable.
    unsafe {
        *carry_tail_out = res.carry_tail;
        *check_fresh_out = res.check_fresh_tail;
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_derived_reclaim_retry_unfiltered(
    step_done: bool,
    skip: u64,
    quarantined_bloat: bool,
    step_spent: bool,
    blocks_after: u32,
    blocks_before: u32,
    reclaim_due: bool,
) -> bool {
    should_retry_reclaim_unfiltered(
        step_done,
        skip,
        quarantined_bloat,
        step_spent,
        blocks_after,
        blocks_before,
        reclaim_due,
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_should_note_ok(
    changed: bool,
    step_busy: bool,
    step_deferred: bool,
    step_more: bool,
    spent: bool,
    failures_consec: u32,
) -> bool {
    should_note_step_ok(
        changed,
        step_busy,
        step_deferred,
        step_more,
        spent,
        failures_consec,
    )
}
