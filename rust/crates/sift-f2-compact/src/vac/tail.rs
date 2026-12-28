//! What a VACUUM does after its sweep: the upkeep of the partitions, the relocation of the tail and the
//! end of the run (`src/col/f2/vacuum/run.c`).

use sift_host::SiftError;

use crate::vac::orch::SIFT_F2_VACUUM_MAINTAIN;
use crate::vac::orch::SIFT_F2_VACUUM_MERGE_ALL;
use crate::vac::orch::SIFT_MSTEP_DONE;
use crate::vac::orch::{VacTailRelocDecisionArgs, vac_tail_reloc_decision};

/// The metapage and the run counters the relocation is decided on.
#[derive(Copy, Clone, Debug, Default)]
pub struct RelocInputs {
    pub reusable: u64,
    pub meta_before_dead: u64,
    pub total_l0: u64,
    pub tuples_removed: f64,
    pub high_water: u32,
    pub has_l0_count: bool,
}

pub trait VacTailHost {
    fn fsm_reclaim(&mut self) -> Result<u64, SiftError>;
    fn quarantine_bp(&mut self) -> Result<bool, SiftError>;
    fn step_spent(&mut self) -> Result<bool, SiftError>;
    fn merge_neighbours(&mut self) -> Result<(), SiftError>;
    fn say_deferred(&mut self, written: u64) -> Result<(), SiftError>;
    fn pace(&mut self) -> Result<(), SiftError>;
    /// Whether scopes may be maintained now, and whether the relation has any.
    fn scope_state(&mut self) -> Result<(bool, bool), SiftError>;
    fn refresh_scopes(&mut self, merged: bool) -> Result<i32, SiftError>;
    /// Asks maintenance for the refresh of the scopes and prunes their bridges.
    fn defer_scopes(&mut self, scoped: bool) -> Result<(), SiftError>;
    fn pack_tails(&mut self) -> Result<i32, SiftError>;
    fn reloc_inputs(&mut self) -> Result<RelocInputs, SiftError>;
    /// True when a lock was not to be had.
    fn relocate_tail(&mut self, merged: bool, skip_current: bool) -> Result<bool, SiftError>;
    fn rehome_due(&mut self) -> Result<bool, SiftError>;
    fn drain_meta_pool(&mut self) -> Result<(), SiftError>;
    /// Leaves the shrink of the tail to the end of the transaction.
    fn owe_tail(&mut self) -> Result<bool, SiftError>;
    /// `(lock_skipped, standby_skipped)`.
    fn shrink_tail(&mut self) -> Result<(bool, bool), SiftError>;
    fn reclaim_maintenance(&mut self) -> Result<(), SiftError>;
    fn clear_asked(&mut self) -> Result<(), SiftError>;
    fn note_ok(&mut self, changed: bool) -> Result<(), SiftError>;
    /// Whether the backend may record the relation as clean.
    fn may_record_clean(&mut self) -> Result<bool, SiftError>;
    fn record_clean(&mut self, settled_version: u64) -> Result<(), SiftError>;
    fn end_run(&mut self, lock_skipped: bool) -> Result<(), SiftError>;
}

/// Upkeep after the sweep; returns how many scopes were refreshed.
pub fn run_post_compaction<H: VacTailHost>(
    h: &mut H,
    mode: i32,
    within: bool,
    backpressure: bool,
    written: u64,
    budget: u64,
) -> Result<i32, SiftError> {
    let sweeps = within && !backpressure;
    if sweeps {
        h.merge_neighbours()?;
    } else if written >= budget {
        h.say_deferred(written)?;
    }
    h.pace()?;
    let mut refreshed = 0;
    let (allowed, scoped) = h.scope_state()?;
    if allowed {
        if scoped && !backpressure {
            refreshed = h.refresh_scopes(mode == SIFT_F2_VACUUM_MERGE_ALL)?;
        } else {
            h.defer_scopes(scoped)?;
        }
    }
    if sweeps {
        h.pack_tails()?;
    }
    Ok(refreshed)
}

/// What the earlier phases of a run did.
#[derive(Copy, Clone, Debug, Default)]
pub struct RunSoFar {
    pub quarantine_released: bool,
    pub reclaimed_before: u64,
    pub written: u64,
    pub cd_written: u64,
    pub scopes_refreshed: i32,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RelocOutcome {
    pub post_packed: bool,
    pub lock_skipped: bool,
}

pub fn run_tail_reloc<H: VacTailHost>(
    h: &mut H,
    mode: i32,
    so_far: RunSoFar,
    changed: &mut bool,
) -> Result<RelocOutcome, SiftError> {
    let mut out = RelocOutcome::default();
    if so_far.written > 0 && h.fsm_reclaim()? > 0 {
        *changed = true;
    }
    let i = h.reloc_inputs()?;
    let (run_reloc, skip_current) = vac_tail_reloc_decision(VacTailRelocDecisionArgs {
        mode,
        quarantine_released: so_far.quarantine_released,
        reclaimed_before: so_far.reclaimed_before,
        reusable: i.reusable,
        high_water: i.high_water,
        tuples_removed: i.tuples_removed,
        meta_before_dead: i.meta_before_dead,
        cd_written: so_far.cd_written,
        written: so_far.written,
        has_l0_count_flag: i.has_l0_count,
        total_l0: i.total_l0,
    });
    if !run_reloc {
        return Ok(out);
    }
    let merged = mode != SIFT_F2_VACUUM_MERGE_ALL && so_far.scopes_refreshed > 0;
    out.lock_skipped = h.relocate_tail(merged, skip_current)?;
    if mode == SIFT_F2_VACUUM_MAINTAIN
        && !h.step_spent()?
        && !h.quarantine_bp()?
        && h.rehome_due()?
    {
        h.fsm_reclaim()?;
        if h.pack_tails()? > 0 {
            h.drain_meta_pool()?;
            h.fsm_reclaim()?;
            out.post_packed = true;
        }
    }
    Ok(out)
}

/// The phases a run went through, as its end needs them.
#[derive(Copy, Clone, Debug, Default)]
pub struct RunEnd {
    pub here: bool,
    pub within: bool,
    pub sweep_completed: bool,
    pub run_step: i32,
    pub settled_version: u64,
    pub reloc: RelocOutcome,
    pub changed: bool,
}

/// Shrinks the tail, records the run and returns whether the shrink is owed.
pub fn finish_run<H: VacTailHost>(h: &mut H, end: RunEnd) -> Result<bool, SiftError> {
    let owed = end.here && h.owe_tail()?;
    let (mut lock_skipped, mut standby_skipped) = (false, false);
    if end.here && !owed {
        (lock_skipped, standby_skipped) = h.shrink_tail()?;
        if standby_skipped || end.reloc.post_packed {
            h.reclaim_maintenance()?;
        }
    }
    if end.here && end.within {
        h.clear_asked()?;
    }
    h.note_ok(end.changed)?;
    let settled = end.here
        && end.sweep_completed
        && end.run_step == SIFT_MSTEP_DONE
        && !owed
        && !lock_skipped
        && !standby_skipped
        && !end.reloc.lock_skipped;
    if settled && h.may_record_clean()? {
        h.record_clean(end.settled_version)?;
    }
    h.end_run(lock_skipped)?;
    Ok(owed)
}
