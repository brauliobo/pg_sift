//! The compaction sweep a VACUUM runs itself over the partitions, and the upkeep that follows it
//! (`src/col/f2/vacuum/run.c`).

use sift_host::SiftError;

use crate::vac::orch::SIFT_COMPACT_AUTOVACUUM;
use crate::vac::orch::SIFT_COMPACT_FOREGROUND;
use crate::vac::orch::SIFT_F2_VACUUM_FULL;
use crate::vac::orch::SIFT_F2_VACUUM_MAINTAIN;
use crate::vac::orch::SIFT_F2_VACUUM_MERGE_ALL;
use crate::vac::orch::SIFT_MSTEP_DEFERRED;
use crate::vac::orch::SIFT_MSTEP_DONE;
use crate::vac::orch::SIFT_MSTEP_MORE;
use crate::vac::run_exec::eval_lookup_compact_owed;
use crate::vac::run_exec::merge_vac_run_step;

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
        eval_lookup_compact_owed(
            self.has_preagg,
            self.has_list_lookup,
            self.snapshot_blocked,
            self.is_autovac,
            self.is_par_worker,
            self.mode_is_cleanup,
            self.vac_par_workers,
            self.in_par_mode,
            self.uses_local_bufs,
            self.max_par_workers,
            self.max_par_maint_workers,
        )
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

    let windowed = matches!(
        mode,
        SIFT_F2_VACUUM_MAINTAIN | SIFT_F2_VACUUM_FULL | SIFT_F2_VACUUM_MERGE_ALL
    ) && n > 1;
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

/// Plans the next compaction window over `has_col_delta` starting at index 0, capped at
/// `max_window`.
///
/// Returns `(try_parallel, width)`:
/// - If `has_col_delta[0]` is true, returns `(false, k)` covering all `k` consecutive leading
///   `COL_DELTA` entries so the sweep compacts them serially and immediately opens a parallel
///   window at the first non-`COL_DELTA` partition.
/// - Otherwise counts the `n` consecutive non-`COL_DELTA` entries and returns `(n >= 2, n)`.
#[must_use]
pub fn plan_index_window(has_col_delta: &[bool], max_window: usize) -> (bool, usize) {
    let lim = has_col_delta.len().min(max_window);
    if lim == 0 {
        return (false, 1);
    }
    if has_col_delta[0] {
        let mut n_cd = 1usize;
        while n_cd < lim && has_col_delta[n_cd] {
            n_cd += 1;
        }
        return (false, n_cd);
    }
    let mut n = 1usize;
    while n < lim && !has_col_delta[n] {
        n += 1;
    }
    (n >= 2, n)
}
