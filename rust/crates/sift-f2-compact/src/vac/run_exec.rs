//! Safe Rust orchestration for `src/col/f2/vacuum/run.c`:
//! `sift_f2_vac_fold_high_cd`, `hand_off` and the `sift_f2_vacuum_run_step` phase engine.

use sift_host::SiftError;

use crate::tiered::SIFT_COMPACT_L0_FANOUT;
use crate::vac::orch::SIFT_F2_VACUUM_FULL;
use crate::vac::orch::SIFT_F2_VACUUM_MERGE_ALL;
use crate::vac::orch::SIFT_FSM_PIN_MIN_BLOCKS;
use crate::vac::orch::SIFT_MSTEP_BUSY;
use crate::vac::orch::SIFT_MSTEP_DEFERRED;
use crate::vac::orch::SIFT_MSTEP_DONE;
use crate::vac::orch::SIFT_MSTEP_MORE;
use crate::vac::orch::SIFT_SLAB_ABSENT;
use crate::vac::orch::VacPartInfo;
use crate::vac::sweep::VacSweepHost;
use crate::vac::sweep::run_sweep;
use crate::vac::tail::RunEnd;
use crate::vac::tail::RunSoFar;
use crate::vac::tail::VacTailHost;
use crate::vac::tail::finish_run;
use crate::vac::tail::run_post_compaction;
use crate::vac::tail::run_tail_reloc;

/// Result of `run_fold_high_cd` (`sift_f2_vac_fold_high_cd` in `run.c`).
pub fn run_fold_high_cd<FCompact, FShouldYield, FGc, FStillHigh>(
    ngens: usize,
    budget: u64,
    worker_paced: bool,
    written: &mut u64,
    progress: &mut bool,
    mut should_yield: FShouldYield,
    mut compact_one: FCompact,
    mut run_gc: FGc,
    mut still_high_cd: FStillHigh,
) -> Result<i32, SiftError>
where
    FShouldYield: FnMut() -> Result<bool, SiftError>,
    FCompact: FnMut(usize, &mut bool) -> Result<(bool, u64), SiftError>,
    FGc: FnMut() -> Result<(u64, bool), SiftError>,
    FStillHigh: FnMut() -> Result<bool, SiftError>,
{
    *progress = false;
    if *written >= budget {
        return Ok(SIFT_MSTEP_MORE);
    }
    let mut result = SIFT_MSTEP_DONE;
    for i in 0..ngens {
        if *written >= budget || (worker_paced && *written > 0 && should_yield()?) {
            result = SIFT_MSTEP_MORE;
            break;
        }
        let (ok, bytes_out) = compact_one(i, progress)?;
        if ok {
            *written = written.saturating_add(bytes_out);
        } else if result == SIFT_MSTEP_DONE {
            result = SIFT_MSTEP_DEFERRED;
        }
    }
    if ngens == 0 {
        let (gc_bytes, gone) = run_gc()?;
        *written = written.saturating_add(gc_bytes);
        *progress |= gone;
    }
    if result == SIFT_MSTEP_DONE && still_high_cd()? {
        return Ok(SIFT_MSTEP_DEFERRED);
    }
    Ok(result)
}

/// Evaluates `hand_off` over all manifest partition entries (`run.c`).
pub fn run_hand_off<FPlan, FSlab, FHighCd, FReqSlab, FReqCompact, FGc, FQueueRew>(
    entries: &[VacPartInfo],
    backpressure: bool,
    mut plan_groups: FPlan,
    mut slab_state: FSlab,
    mut has_high_cd: FHighCd,
    mut req_slab: FReqSlab,
    mut req_compact: FReqCompact,
    mut run_gc: FGc,
    mut queue_rewrites: FQueueRew,
) -> Result<bool, SiftError>
where
    FPlan: FnMut(usize, bool) -> Result<(i32, bool), SiftError>,
    FSlab: FnMut(usize) -> Result<i32, SiftError>,
    FHighCd: FnMut(usize) -> Result<bool, SiftError>,
    FReqSlab: FnMut(usize) -> Result<bool, SiftError>,
    FReqCompact: FnMut(usize) -> Result<bool, SiftError>,
    FGc: FnMut(usize) -> Result<(), SiftError>,
    FQueueRew: FnMut() -> Result<bool, SiftError>,
{
    for (i, e) in entries.iter().enumerate() {
        let (ngroups, settle_deltas) = plan_groups(i, false)?;
        if slab_state(i)? != SIFT_SLAB_ABSENT && !req_slab(i)? {
            return Ok(false);
        }
        let need_bg = if has_high_cd(i)? || (ngroups > 0 && e.l0_count >= SIFT_COMPACT_L0_FANOUT) {
            true
        } else if ngroups > 0 || settle_deltas {
            plan_groups(i, true)?.0 > 0
        } else {
            false
        };
        if need_bg {
            if !req_compact(i)? {
                return Ok(false);
            }
        } else if ngroups > 0 {
            return Ok(false);
        } else if settle_deltas && !backpressure {
            run_gc(i)?;
        }
    }
    queue_rewrites()
}

#[derive(Debug)]
pub struct EvalLookupCompactOwedArgs {
    pub has_preagg: bool,
    pub has_list_lookup: bool,
    pub snapshot_blocked: bool,
    pub is_autovac: bool,
    pub is_par_worker: bool,
    pub mode_is_cleanup: bool,
    pub vac_par_workers: i32,
    pub in_par_mode: bool,
    pub uses_local_bufs: bool,
    pub max_par_workers: i32,
    pub max_par_maint_workers: i32,
}
/// Evaluates `lookup_compact_owed` (`run.c`).
pub const fn eval_lookup_compact_owed(
    EvalLookupCompactOwedArgs {
        has_preagg,
        has_list_lookup,
        snapshot_blocked,
        is_autovac,
        is_par_worker,
        mode_is_cleanup,
        vac_par_workers,
        in_par_mode,
        uses_local_bufs,
        max_par_workers,
        max_par_maint_workers,
    }: EvalLookupCompactOwedArgs,
) -> bool {
    if has_preagg && has_list_lookup && snapshot_blocked {
        return true;
    }
    !is_autovac
        && !is_par_worker
        && mode_is_cleanup
        && vac_par_workers >= 2
        && in_par_mode
        && !uses_local_bufs
        && max_par_workers >= 1
        && max_par_maint_workers >= 1
}

/// Evaluates `clean_maint_record` entry scan (`run.c`).
/// Returns `Some(has_hot_parts)` if all partitions are clean, or `None` if any is dirty.
pub fn scan_clean_maint_entries(
    entries: &[VacPartInfo],
    invalid_blk: u32,
    hot_flags_mask: u16,
) -> Option<bool> {
    let mut has_hot = false;
    for e in entries {
        if e.l0_slab_blk != invalid_blk
            || e.pend_del_blk != invalid_blk
            || e.l0_count != 0
            || e.total_dead != 0
        {
            return None;
        }
        if (e.flags & hot_flags_mask) != 0 {
            has_hot = true;
        }
    }
    Some(has_hot)
}

/// Accumulates `run_step` across partition iterations in `sift_f2_vacuum_run_step`.
#[inline]
pub const fn merge_vac_run_step(cur: i32, step: i32) -> i32 {
    if step == SIFT_MSTEP_MORE {
        SIFT_MSTEP_MORE
    } else if step == SIFT_MSTEP_BUSY && cur != SIFT_MSTEP_MORE {
        SIFT_MSTEP_BUSY
    } else if step == SIFT_MSTEP_DEFERRED && cur == SIFT_MSTEP_DONE {
        SIFT_MSTEP_DEFERRED
    } else {
        cur
    }
}

/// The phases of `sift_f2_vacuum_run_step` that only the host can run whole.
pub trait VacRunMainHost: VacSweepHost + VacTailHost {
    fn fast_path_clean(&mut self, changed: bool) -> Result<bool, SiftError>;
    fn settle_phase(&mut self, full: bool, settle_bp: bool) -> Result<bool, SiftError>;
    fn seal_tier_and_handoff(
        &mut self,
        full: bool,
        backpressure: bool,
    ) -> Result<(u64, i32, bool), SiftError>;
}

/// Executes the full phase pipeline of `sift_f2_vacuum_run_step` (`run.c`).
/// Returns `(run_step, vac_done, vac_owed)`.
pub fn run_vacuum_step_body<H: VacRunMainHost>(
    host: &mut H,
    mode: i32,
    mut changed: bool,
    budget: u64,
) -> Result<(i32, bool, bool), SiftError> {
    let full = mode == SIFT_F2_VACUUM_FULL || mode == SIFT_F2_VACUUM_MERGE_ALL;
    if host.fast_path_clean(changed)? {
        return Ok((SIFT_MSTEP_DONE, true, false));
    }
    let reclaimed_before = host.fsm_reclaim()?;
    let quarantine_released = !full && reclaimed_before >= SIFT_FSM_PIN_MIN_BLOCKS;
    if reclaimed_before > 0 {
        changed = true;
    }
    let settle_bp = !full && host.quarantine_bp()?;
    if host.settle_phase(full, settle_bp)? {
        changed = true;
    }
    if host.fsm_reclaim()? > 0 {
        changed = true;
    }
    let backpressure = !full && host.quarantine_bp()?;
    let (settled_version, _, here) = host.seal_tier_and_handoff(full, backpressure)?;

    let mut so_far = RunSoFar {
        quarantine_released,
        reclaimed_before,
        ..RunSoFar::default()
    };
    let mut end = RunEnd {
        here,
        run_step: SIFT_MSTEP_DONE,
        settled_version,
        ..RunEnd::default()
    };
    if here {
        let sweep = run_sweep(
            host,
            mode,
            full,
            backpressure,
            &mut so_far.written,
            &mut so_far.cd_written,
        )?;
        let written = so_far.written;
        end.run_step = sweep.run_step;
        end.within = written < budget && sweep.compacted && !host.step_spent()?;
        end.sweep_completed = end.within && !backpressure;
        if end.run_step == SIFT_MSTEP_DONE && (written >= budget || backpressure) {
            end.run_step = SIFT_MSTEP_MORE;
        }
        so_far.scopes_refreshed =
            run_post_compaction(host, mode, end.within, backpressure, written, budget)?;
    }

    end.within &= !host.step_spent()?;
    if here && end.within {
        end.reloc = run_tail_reloc(host, mode, so_far, &mut changed)?;
    }
    end.changed = changed;
    let vac_owed = finish_run(host, end)?;
    Ok((end.run_step, end.sweep_completed, vac_owed))
}
