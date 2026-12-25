#![allow(clippy::unwrap_used, clippy::expect_used)]

//! The drivers of a compaction over an in-memory host: a row is its epoch, a part is its row count.

use std::collections::VecDeque;

use sift_f2_compact::sink::{
    FlushAt, GranuleHost, InputSpan, OutStat, RowsStat, SettledRows, SinkHost, SinkParams,
};
use sift_f2_compact::write_outputs::{
    CommitFail, Deletes, OnlineHost, OnlinePlan, ParOutcome, WriteHost, WriteInputs, WriteMode,
    compact_online, write_outputs,
};
use sift_host::SiftError;

#[derive(Default)]
struct Host {
    inputs: WriteInputs,
    join: bool,
    hybrid: bool,
    split: bool,
    plan: OnlinePlan,
    /// The granules of each input, each the epochs of its rows.
    granules: Vec<Vec<Vec<i64>>>,
    opened: Vec<bool>,
    queue: VecDeque<usize>,
    buffers: Vec<Vec<i64>>,
    pending: u64,
    outputs: Vec<u64>,
    read: Vec<i64>,
    busy_partition: bool,
    replaced_input: Option<usize>,
    lost_row: Option<Deletes>,
    log: Vec<String>,
    /// The settled bits of the first granule as each collection saw them.
    collected: Vec<u64>,
}

impl Host {
    fn new(granules: Vec<Vec<Vec<i64>>>) -> Self {
        Self {
            queue: (0..granules.len()).collect(),
            opened: vec![false; granules.len()],
            plan: OnlinePlan {
                unsettled: vec![false; granules.len()],
                ..OnlinePlan::default()
            },
            granules,
            ..Self::default()
        }
    }

    fn note(&mut self, what: &str) {
        self.log.push(what.to_owned());
    }

    fn did(&self, what: &str) -> bool {
        self.log.iter().any(|l| l == what)
    }
}

impl SinkHost for Host {
    type Rows = usize;

    fn new_rows(&mut self) -> Result<usize, SiftError> {
        self.buffers.push(Vec::new());
        Ok(self.buffers.len() - 1)
    }
    fn free_rows(&mut self, rows: usize) -> Result<(), SiftError> {
        self.buffers[rows].clear();
        Ok(())
    }
    fn rows_stat(&self, rows: usize) -> RowsStat {
        let n = self.buffers[rows].len();
        RowsStat {
            n: n as i32,
            mem_bytes: n * 8,
        }
    }
    fn at_cap(&mut self, _: usize, _: i32) -> Result<bool, SiftError> {
        Ok(false)
    }
    fn epoch_of_row(&mut self, rows: usize, row: i32) -> Result<i64, SiftError> {
        Ok(self.buffers[rows][row as usize])
    }
    fn copy_run(
        &mut self,
        dst: usize,
        src: usize,
        from: i32,
        epoch: i64,
        max_rows: i32,
    ) -> Result<i32, SiftError> {
        let mut r = from as usize;
        while r < self.buffers[src].len()
            && self.buffers[dst].len() < max_rows as usize
            && (!self.split || self.buffers[src][r] == epoch)
        {
            let row = self.buffers[src][r];
            self.buffers[dst].push(row);
            r += 1;
        }
        Ok(r as i32)
    }
    fn mem_used(&mut self) -> Result<usize, SiftError> {
        Ok(0)
    }
    fn merge_under(&mut self, _: usize) -> Result<bool, SiftError> {
        Ok(false)
    }
    fn write_part(&mut self, rows: usize, _: FlushAt) -> Result<OutStat, SiftError> {
        self.pending = self.buffers[rows].len() as u64;
        self.buffers[rows].clear();
        Ok(OutStat {
            nrows: self.pending,
            nbytes: self.pending * 8,
        })
    }
    fn push_output(&mut self, _: bool) -> Result<(), SiftError> {
        self.outputs.push(self.pending);
        Ok(())
    }
    fn output_rows(&self, i: usize) -> u64 {
        self.outputs[i]
    }
    fn join_outputs(&mut self, slots: &[usize]) -> Result<(), SiftError> {
        let total = slots.iter().map(|&s| self.outputs[s]).sum();
        for &s in slots {
            self.outputs[s] = 0;
        }
        self.outputs[slots[0]] = total;
        Ok(())
    }
    fn drop_empty_outputs(&mut self, from: usize) -> Result<(), SiftError> {
        let tail = self.outputs.split_off(from);
        self.outputs.extend(tail.into_iter().filter(|&n| n > 0));
        Ok(())
    }
}

impl GranuleHost for Host {
    fn merge_next(&mut self) -> Result<Option<usize>, SiftError> {
        Ok(self.queue.front().copied())
    }
    fn add_source(&mut self, input: usize) -> Result<(), SiftError> {
        self.note(&format!("source {input}"));
        Ok(())
    }
    fn begin_granule(&mut self, input: usize, g: u32) -> Result<u16, SiftError> {
        Ok(self.granules[input][g as usize].len() as u16)
    }
    fn settled_seed(&self, _: usize, _: u32, _: u16) -> Vec<u64> {
        vec![0b100]
    }
    fn read_granule(&mut self, input: usize, g: u32) -> Result<i32, SiftError> {
        self.read = self.granules[input][g as usize].clone();
        Ok(self.read.len() as i32)
    }
    fn probe_row_bytes(&mut self, _: usize) -> Result<usize, SiftError> {
        Ok(8)
    }
    fn row_counts(&self) -> (u64, u64) {
        (0, 0)
    }
    fn take_slice(
        &mut self,
        _: usize,
        _: u32,
        r0: i32,
        r1: i32,
    ) -> Result<(usize, usize), SiftError> {
        let rows = self.new_rows()?;
        self.buffers[rows] = self.read[r0 as usize..r1 as usize].to_vec();
        Ok((rows, 8))
    }
    fn filter_slice(
        &mut self,
        _: usize,
        _: u32,
        _: i32,
        _: usize,
        settled: Option<&mut [u64]>,
    ) -> Result<(), SiftError> {
        if let Some(words) = settled {
            words[0] |= 0b1;
        }
        Ok(())
    }
    fn end_granule(&mut self, _: usize, _: u32, _: bool) -> Result<(), SiftError> {
        Ok(())
    }
    fn finish_input(&mut self, input: usize, done: bool) -> Result<(), SiftError> {
        assert!(done && self.queue.pop_front() == Some(input));
        Ok(())
    }
}

impl WriteHost for Host {
    fn inputs(&mut self) -> Result<WriteInputs, SiftError> {
        Ok(self.inputs)
    }
    fn try_join(&mut self) -> Result<bool, SiftError> {
        Ok(self.join)
    }
    fn try_hybrid(&mut self) -> Result<bool, SiftError> {
        Ok(self.hybrid)
    }
    fn parallel_suits(&mut self) -> Result<bool, SiftError> {
        Ok(false)
    }
    fn try_parallel(&mut self) -> Result<ParOutcome, SiftError> {
        Ok(ParOutcome::Off)
    }
    fn begin_sink(&mut self) -> Result<SinkParams, SiftError> {
        self.note("sink");
        Ok(SinkParams {
            split: self.split,
            out_level: self.inputs.out_level,
            row_cap: 1024,
            granule_rows: 1024,
            budget: 1 << 30,
            ..SinkParams::default()
        })
    }
    fn open_input(&mut self, input: usize) -> Result<InputSpan, SiftError> {
        self.opened[input] = true;
        Ok(InputSpan {
            g_lo: 0,
            g_hi: self.granules[input].len() as u32,
            marks_settled: self.plan.keep_dead,
        })
    }
    fn close_input(&mut self, input: usize) -> Result<(), SiftError> {
        self.note(&format!("close {input}"));
        Ok(())
    }
    fn end_sink(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn granules_preserved(&self) -> bool {
        true
    }
}

impl OnlineHost for Host {
    fn prepare_online(&mut self) -> Result<OnlinePlan, SiftError> {
        Ok(self.plan.clone())
    }
    fn outputs(&self) -> usize {
        self.outputs.len()
    }
    fn prepare_fold(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn collect_unsettled(&mut self, _: usize, settled: &SettledRows) -> Result<(), SiftError> {
        self.collected
            .extend(settled.granules(0).map(|(_, w)| w[0]));
        Ok(())
    }
    fn collect_settled(&mut self, input: usize, settled: &SettledRows) -> Result<(), SiftError> {
        self.collected
            .extend(settled.granules(input).map(|(_, w)| w[0]));
        Ok(())
    }
    fn adopt(&mut self, deletes: Deletes) -> Result<bool, SiftError> {
        Ok(self.lost_row != Some(deletes))
    }
    fn test_gates(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn wants_lineage(&mut self, _: bool, _: bool) -> Result<bool, SiftError> {
        Ok(true)
    }
    fn lock_split(&mut self) -> Result<bool, SiftError> {
        Ok(true)
    }
    fn lock_lineage(&mut self) -> Result<bool, SiftError> {
        Ok(true)
    }
    fn lock_partition(&mut self) -> Result<bool, SiftError> {
        Ok(!self.busy_partition)
    }
    fn begin_commit(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn reread_parts(&mut self) -> Result<bool, SiftError> {
        Ok(true)
    }
    fn recheck_input(&mut self, input: usize) -> Result<bool, SiftError> {
        Ok(self.replaced_input != Some(input))
    }
    fn promote_and_release(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn commit_fold(&mut self) -> Result<bool, SiftError> {
        Ok(true)
    }
    fn publish(&mut self, _: bool, _: bool) -> Result<(), SiftError> {
        self.note("publish");
        Ok(())
    }
    fn abandon(&mut self) -> Result<(), SiftError> {
        self.note("abandon");
        Ok(())
    }
}

fn two_inputs() -> Host {
    Host::new(vec![vec![vec![0, 0]], vec![vec![0, 0, 0]]])
}

fn write(h: &mut Host) -> bool {
    write_outputs(h, WriteMode::default(), &mut SettledRows::default())
        .expect("write")
        .written
}

#[test]
fn a_join_or_a_hybrid_write_needs_no_sink() {
    for (join, hybrid) in [(true, false), (false, true)] {
        let mut h = two_inputs();
        (h.join, h.hybrid, h.inputs.out_level) = (join, hybrid, 2);
        assert!(write(&mut h));
        assert!(!h.did("sink"));
    }
}

#[test]
fn unsettled_inputs_are_not_written_by_a_lossy_caller() {
    let mut h = two_inputs();
    h.inputs.any_unsettled = true;
    assert!(!write(&mut h));
    assert!(h.outputs.is_empty() && !h.did("sink"));
}

#[test]
fn a_row_merge_reads_every_input_into_one_part() {
    let mut h = two_inputs();
    assert!(write(&mut h));
    assert_eq!(h.outputs, [5]);
    assert!(h.did("close 0") && h.did("close 1"));
}

#[test]
fn an_epoch_split_writes_a_part_per_epoch_and_joins_the_small_ones_of_an_epoch() {
    let mut h = Host::new(vec![vec![vec![1, 1, 2, 2, 1]]]);
    h.split = true;
    assert!(write(&mut h));
    assert_eq!(h.outputs, [3, 2]);
}

#[test]
fn an_online_compaction_publishes_or_abandons() {
    type FailCase = (fn(&mut Host), Option<CommitFail>);
    let cases: [FailCase; 4] = [
        (|_| {}, None),
        (|h| h.busy_partition = true, Some(CommitFail::LockBusy)),
        (|h| h.replaced_input = Some(1), Some(CommitFail::StaleInput)),
        (
            |h| h.lost_row = Some(Deletes::Meanwhile),
            Some(CommitFail::DeleteRace),
        ),
    ];
    for (arrange, want) in cases {
        let mut h = two_inputs();
        arrange(&mut h);
        assert_eq!(compact_online(&mut h).expect("online"), want);
        assert_eq!(h.did("publish"), want.is_none());
        assert_eq!(h.did("abandon"), want.is_some());
    }
}

#[test]
fn settled_bits_marked_in_the_walk_outlive_it_for_the_collections() {
    let mut h = two_inputs();
    h.plan.keep_dead = true;
    h.plan.unsettled = vec![true, false];
    assert_eq!(compact_online(&mut h).expect("online"), None);
    // The seeded bit and the one the walk marked: input 0 once unsettled, then once per input.
    assert_eq!(h.collected, [0b101; 3]);
}
