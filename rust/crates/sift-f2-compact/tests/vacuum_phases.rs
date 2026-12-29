//! The sweep, the tail relocation and the end of a VACUUM run over a recording host.

use sift_f2_compact::vac::orch::SIFT_F2_VACUUM_FULL;
use sift_f2_compact::vac::orch::SIFT_F2_VACUUM_MAINTAIN;
use sift_f2_compact::vac::orch::SIFT_F2_VACUUM_MERGE_ALL;
use sift_f2_compact::vac::orch::SIFT_MSTEP_DEFERRED;
use sift_f2_compact::vac::orch::SIFT_MSTEP_DONE;
use sift_f2_compact::vac::orch::SIFT_MSTEP_MORE;
use sift_f2_compact::vac::sweep::SweepInputs;
use sift_f2_compact::vac::sweep::VacSweepHost;
use sift_f2_compact::vac::sweep::plan_index_window;
use sift_f2_compact::vac::sweep::run_sweep;
use sift_f2_compact::vac::tail::RelocInputs;
use sift_f2_compact::vac::tail::RunEnd;
use sift_f2_compact::vac::tail::RunSoFar;
use sift_f2_compact::vac::tail::VacTailHost;
use sift_f2_compact::vac::tail::finish_run;
use sift_f2_compact::vac::tail::run_post_compaction;
use sift_f2_compact::vac::tail::run_tail_reloc;
use sift_host::SiftError;

#[derive(Default)]
struct Host {
    inputs: SweepInputs,
    /// The step of each partition.
    steps: Vec<i32>,
    delta_left: Vec<usize>,
    col_delta: Vec<bool>,
    window: usize,
    window_first: usize,
    reloc: RelocInputs,
    log: Vec<String>,
    finished: Vec<u32>,
}

impl Host {
    fn over(steps: &[i32]) -> Self {
        Self {
            inputs: SweepInputs {
                nentries: steps.len() as i32,
                vac_hold: true,
                ..SweepInputs::default()
            },
            steps: steps.to_vec(),
            ..Self::default()
        }
    }

    fn note(&mut self, what: &str) -> Result<(), SiftError> {
        self.log.push(what.to_owned());
        Ok(())
    }

    fn did(&self, what: &str) -> bool {
        self.log.iter().any(|l| l == what)
    }

    fn sweep(&mut self, mode: i32) -> (i32, bool, u64) {
        let (mut written, mut cd) = (0, 0);
        let out = run_sweep(self, mode, false, false, &mut written, &mut cd).expect("sweep");
        (out.run_step, out.compacted, written)
    }
}

impl VacSweepHost for Host {
    fn sweep_inputs(&mut self) -> Result<SweepInputs, SiftError> {
        Ok(self.inputs)
    }
    fn owe_compactions(&mut self) -> Result<(), SiftError> {
        self.note("owe")
    }
    fn planned_groups(&mut self, _: usize, _: bool, _: i32) -> Result<i32, SiftError> {
        Ok(1)
    }
    fn trace_compactions(&mut self, planned: u64) -> Result<(), SiftError> {
        self.note(&format!("planned {planned}"))
    }
    fn open_window(&mut self, first: usize, _: bool) -> Result<(bool, usize), SiftError> {
        self.note(&format!("window {first}"))?;
        self.window_first = first;
        if self.window < 2 {
            return Ok((false, 1));
        }
        if !self.col_delta.is_empty() {
            return Ok(plan_index_window(&self.col_delta[first..], self.window));
        }
        Ok((true, self.window))
    }
    fn window_step(&mut self, slot: usize) -> Result<(i32, u64), SiftError> {
        Ok((self.steps[self.window_first + slot], 10))
    }
    fn compact_foreground(
        &mut self,
        entry: usize,
        _: bool,
        _: bool,
        written: &mut u64,
        _: &mut u64,
    ) -> Result<i32, SiftError> {
        *written += 1;
        self.note(&format!("compact {entry}"))?;
        Ok(self.steps[entry])
    }
    fn delta_work_remains(&mut self, entry: usize) -> Result<bool, SiftError> {
        Ok(self.delta_left.contains(&entry))
    }
    fn finish_sweep(&mut self, finished: &[u32]) -> Result<(), SiftError> {
        self.finished = finished.to_vec();
        Ok(())
    }
}

impl VacTailHost for Host {
    fn fsm_reclaim(&mut self) -> Result<u64, SiftError> {
        Ok(1)
    }
    fn quarantine_bp(&mut self) -> Result<bool, SiftError> {
        Ok(false)
    }
    fn step_spent(&mut self) -> Result<bool, SiftError> {
        Ok(false)
    }
    fn merge_neighbours(&mut self) -> Result<(), SiftError> {
        self.note("merge")
    }
    fn say_deferred(&mut self, _: u64) -> Result<(), SiftError> {
        self.note("deferred")
    }
    fn pace(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn scope_state(&mut self) -> Result<(bool, bool), SiftError> {
        Ok((true, true))
    }
    fn refresh_scopes(&mut self, _: bool) -> Result<i32, SiftError> {
        Ok(3)
    }
    fn defer_scopes(&mut self, _: bool) -> Result<(), SiftError> {
        self.note("defer scopes")
    }
    fn pack_tails(&mut self) -> Result<i32, SiftError> {
        self.note("pack")?;
        Ok(1)
    }
    fn reloc_inputs(&mut self) -> Result<RelocInputs, SiftError> {
        Ok(self.reloc)
    }
    fn relocate_tail(&mut self, _: bool, _: bool) -> Result<bool, SiftError> {
        self.note("relocate")?;
        Ok(false)
    }
    fn rehome_due(&mut self) -> Result<bool, SiftError> {
        Ok(true)
    }
    fn drain_meta_pool(&mut self) -> Result<(), SiftError> {
        self.note("drain")
    }
    fn owe_tail(&mut self) -> Result<bool, SiftError> {
        Ok(false)
    }
    fn shrink_tail(&mut self) -> Result<(bool, bool), SiftError> {
        self.note("shrink")?;
        Ok((false, false))
    }
    fn reclaim_maintenance(&mut self) -> Result<(), SiftError> {
        self.note("reclaim")
    }
    fn clear_asked(&mut self) -> Result<(), SiftError> {
        self.note("clear asked")
    }
    fn note_ok(&mut self, _: bool) -> Result<(), SiftError> {
        Ok(())
    }
    fn may_record_clean(&mut self) -> Result<bool, SiftError> {
        Ok(true)
    }
    fn record_clean(&mut self, _: u64) -> Result<(), SiftError> {
        self.note("record clean")
    }
    fn end_run(&mut self, _: bool) -> Result<(), SiftError> {
        self.note("end")
    }
}

#[test]
fn a_sweep_stops_at_the_first_partition_with_more_work() {
    let mut h = Host::over(&[SIFT_MSTEP_DONE, SIFT_MSTEP_MORE, SIFT_MSTEP_DONE]);
    assert_eq!(h.sweep(SIFT_F2_VACUUM_FULL), (SIFT_MSTEP_MORE, false, 2));
    assert!(!h.did("compact 2"));
    assert_eq!(h.finished, [0]);
}

#[test]
fn a_partition_with_delta_work_left_is_not_finished() {
    let mut h = Host::over(&[SIFT_MSTEP_DONE, SIFT_MSTEP_DONE]);
    h.delta_left = vec![0];
    assert_eq!(h.sweep(SIFT_F2_VACUUM_FULL), (SIFT_MSTEP_DONE, false, 2));
    assert_eq!(h.finished, [1]);
}

#[test]
fn a_parallel_window_is_read_to_its_end_before_the_sweep_stops() {
    let mut h = Host::over(&[SIFT_MSTEP_MORE, SIFT_MSTEP_DEFERRED]);
    h.window = 2;
    assert_eq!(
        h.sweep(SIFT_F2_VACUUM_MAINTAIN),
        (SIFT_MSTEP_MORE, false, 20)
    );
    assert!(h.did("window 0") && !h.did("compact 0"));
}

#[test]
fn full_and_merge_all_sweeps_open_parallel_windows_when_multiple_partitions() {
    for mode in [SIFT_F2_VACUUM_FULL, SIFT_F2_VACUUM_MERGE_ALL] {
        let mut h = Host::over(&[SIFT_MSTEP_DONE, SIFT_MSTEP_DONE, SIFT_MSTEP_DONE]);
        h.window = 3;
        assert_eq!(h.sweep(mode), (SIFT_MSTEP_DONE, true, 30));
        assert!(
            h.did("window 0") && !h.did("compact 0"),
            "mode {mode} must invoke open_window for nentries > 1"
        );
        assert_eq!(h.finished, [0, 1, 2]);
    }
}

#[test]
fn col_delta_prefix_runs_serially_then_batches_following_partitions_in_parallel() {
    assert_eq!(plan_index_window(&[], 64), (false, 1));
    assert_eq!(plan_index_window(&[true, false, false], 64), (false, 1));
    assert_eq!(
        plan_index_window(&[true, true, false, false], 64),
        (false, 2)
    );
    assert_eq!(plan_index_window(&[false, true, false], 64), (false, 1));
    assert_eq!(
        plan_index_window(&[false, false, true, false], 64),
        (true, 2)
    );

    let mut h = Host::over(&[SIFT_MSTEP_DONE; 5]);
    h.col_delta = vec![true, true, false, false, false];
    h.window = 64;
    // Partitions 0, 1 run serially (written +1 each = 2); partitions 2, 3, 4 run in one parallel
    // window (written +10 each = 30).
    assert_eq!(h.sweep(SIFT_F2_VACUUM_FULL), (SIFT_MSTEP_DONE, true, 32));
    assert!(h.did("window 0") && h.did("compact 0") && h.did("compact 1"));
    assert!(h.did("window 2") && !h.did("compact 2") && !h.did("compact 3") && !h.did("compact 4"));
    assert_eq!(h.finished, [0, 1, 2, 3, 4]);
}

#[test]
fn an_owing_run_compacts_nothing() {
    let mut h = Host::over(&[SIFT_MSTEP_DONE]);
    (
        h.inputs.has_preagg,
        h.inputs.has_list_lookup,
        h.inputs.snapshot_blocked,
    ) = (true, true, true);
    assert_eq!(h.sweep(SIFT_F2_VACUUM_FULL), (SIFT_MSTEP_DONE, false, 0));
    assert!(h.did("owe") && h.did("planned 0") && !h.did("compact 0"));
}

#[test]
fn upkeep_under_backpressure_defers_the_rewrites() {
    let mut h = Host::default();
    let refreshed =
        run_post_compaction(&mut h, SIFT_F2_VACUUM_FULL, true, true, 5, 1).expect("upkeep");
    assert_eq!(refreshed, 0);
    assert_eq!(h.log, ["deferred", "defer scopes"]);
}

#[test]
fn a_relocation_packs_the_tails_only_in_a_maintain_run() {
    for (mode, packs) in [
        (SIFT_F2_VACUUM_MAINTAIN, true),
        (SIFT_F2_VACUUM_FULL, false),
    ] {
        let mut h = Host {
            reloc: RelocInputs {
                reusable: 1000,
                high_water: 1000,
                ..RelocInputs::default()
            },
            ..Host::default()
        };
        let so_far = RunSoFar {
            quarantine_released: true,
            ..RunSoFar::default()
        };
        let out = run_tail_reloc(&mut h, mode, so_far, &mut false).expect("reloc");
        assert!(h.did("relocate"));
        assert_eq!(out.post_packed, packs);
    }
}

#[test]
fn only_a_complete_run_records_the_relation_clean() {
    for (sweep_completed, run_step, records) in [
        (true, SIFT_MSTEP_DONE, true),
        (false, SIFT_MSTEP_DONE, false),
        (true, SIFT_MSTEP_MORE, false),
    ] {
        let mut h = Host::default();
        let end = RunEnd {
            here: true,
            within: true,
            sweep_completed,
            run_step,
            ..RunEnd::default()
        };
        assert!(!finish_run(&mut h, end).expect("finish"));
        assert_eq!(h.did("record clean"), records);
        assert!(h.did("shrink") && h.did("clear asked") && h.did("end"));
    }
}
