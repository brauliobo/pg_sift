//! The compaction sweep a VACUUM runs itself over the partitions, and the upkeep that follows it
//! (`src/col/f2/vacuum/run.c`).

use sift_host::SiftError;

use crate::vac::orch::SIFT_COMPACT_AUTOVACUUM;
use crate::vac::orch::SIFT_COMPACT_FOREGROUND;
use crate::vac::orch::SIFT_F2_VACUUM_MAINTAIN;
use crate::vac::orch::SIFT_MSTEP_DEFERRED;
use crate::vac::orch::SIFT_MSTEP_DONE;
use crate::vac::orch::SIFT_MSTEP_MORE;
use crate::vac::run_exec::merge_vac_run_step;
use crate::vac::run_exec::{EvalLookupCompactOwedArgs, eval_lookup_compact_owed};

/// What the backend and the relation allow a sweep.
#[derive(Copy, Clone, Debug, Default)]
pub struct SweepInputs {
    pub has_preagg: bool,
    pub has_list_lookup: bool,
    pub snapshot_blocked: bool,
    pub is_autovac: bool,
    pub is_par_worker: bool,
    pub mode_is_cleanup: bool,
    pub in_par_mode: bool,
    pub uses_local_bufs: bool,
    /// Whether the run tells maintenance which partitions it finished.
    pub vac_hold: bool,
    pub vac_par_workers: i32,
    pub max_par_workers: i32,
    pub max_par_maint_workers: i32,
    pub nentries: i32,
}

impl SweepInputs {
    #[must_use]
    pub(crate) const fn owes_compactions(&self) -> bool {
        eval_lookup_compact_owed(EvalLookupCompactOwedArgs {
            has_preagg: self.has_preagg,
            has_list_lookup: self.has_list_lookup,
            snapshot_blocked: self.snapshot_blocked,
            is_autovac: self.is_autovac,
            is_par_worker: self.is_par_worker,
            mode_is_cleanup: self.mode_is_cleanup,
            vac_par_workers: self.vac_par_workers,
            in_par_mode: self.in_par_mode,
            uses_local_bufs: self.uses_local_bufs,
            max_par_workers: self.max_par_workers,
            max_par_maint_workers: self.max_par_maint_workers,
        })
    }
}

pub trait VacSweepHost {
    fn sweep_inputs(&mut self) -> Result<SweepInputs, SiftError>;
    /// Leaves the compactions to the end of the transaction.
    fn owe_compactions(&mut self) -> Result<(), SiftError>;
    fn planned_groups(
        &mut self,
        entry: usize,
        backpressure: bool,
        mode: i32,
    ) -> Result<i32, SiftError>;
    fn trace_compactions(&mut self, planned: u64) -> Result<(), SiftError>;
    /// Compacts the partitions from `first` on in parallel when it can; the second value is how
    /// many of them the window covers either way.
    fn open_window(&mut self, first: usize, backpressure: bool)
    -> Result<(bool, usize), SiftError>;
    /// The step and the bytes written of one partition of the parallel window.
    fn window_step(&mut self, slot: usize) -> Result<(i32, u64), SiftError>;
    fn compact_foreground(
        &mut self,
        entry: usize,
        backpressure: bool,
        fold_high_cd: bool,
        written: &mut u64,
        cd_written: &mut u64,
    ) -> Result<i32, SiftError>;
    fn delta_work_remains(&mut self, entry: usize) -> Result<bool, SiftError>;
    fn finish_sweep(&mut self, finished: &[u32]) -> Result<(), SiftError>;
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SweepOutcome {
    pub run_step: i32,
    /// Every partition visited is done.
    pub compacted: bool,
}

pub fn run_sweep<H: VacSweepHost>(
    h: &mut H,
    mode: i32,
    full: bool,
    backpressure: bool,
    written: &mut u64,
    cd_written: &mut u64,
) -> Result<SweepOutcome, SiftError> {
    let i = h.sweep_inputs()?;
    let n = i.nentries.max(0) as usize;
    let owed = i.owes_compactions();
    let mut planned = 0u64;
    if owed {
        h.owe_compactions()?;
    } else {
        let cmode = if i.is_autovac {
            SIFT_COMPACT_AUTOVACUUM
        } else {
            SIFT_COMPACT_FOREGROUND
        };
        for e in 0..n {
            planned += h.planned_groups(e, backpressure, cmode)?.max(0) as u64;
        }
    }
    h.trace_compactions(planned)?;

    let windowed = mode == SIFT_F2_VACUUM_MAINTAIN && n > 1;
    let (mut first, mut width, mut parallel) = (0, 0, false);
    let mut out = SweepOutcome {
        run_step: SIFT_MSTEP_DONE,
        compacted: !owed,
    };
    let mut finished = Vec::new();
    let mut more = false;
    for e in 0..if owed { 0 } else { n } {
        if windowed && e == first + width {
            first = e;
            (parallel, width) = h.open_window(e, backpressure)?;
        }
        let mut step = if parallel {
            let (step, bytes) = h.window_step(e - first)?;
            *written = written.saturating_add(bytes);
            step
        } else {
            h.compact_foreground(e, backpressure, !full, written, cd_written)?
        };
        out.run_step = merge_vac_run_step(out.run_step, step);
        if step == SIFT_MSTEP_DONE && !backpressure && h.delta_work_remains(e)? {
            step = SIFT_MSTEP_DEFERRED;
        }
        out.compacted &= step == SIFT_MSTEP_DONE;
        if i.vac_hold && step == SIFT_MSTEP_DONE && !backpressure {
            finished.push(e as u32);
        }
        more |= step == SIFT_MSTEP_MORE;
        // A parallel window has already run all of its partitions.
        if more && (!parallel || e + 1 == first + width) {
            break;
        }
    }
    h.finish_sweep(&finished)?;
    Ok(out)
}
