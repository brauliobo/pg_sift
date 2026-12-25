//! The drivers of one compaction: how its outputs are written (join, hybrid, parallel or row merge) and how an
//! online compaction of a partition is committed.

use sift_host::SiftError;

use crate::compact_exec::compute_final_flush_levels;
use crate::sink::{GranuleHost, InputSpan, SettledRows, Sink, SinkParams};
use crate::tiered::SIFT_MAX_PART_LEVEL;

/// What the inputs of a compaction are.
#[derive(Copy, Clone, Debug, Default)]
pub struct WriteInputs {
    pub mapped: bool,
    pub drop_dead: bool,
    pub folding: bool,
    pub carry_lookup: bool,
    pub any_unsettled: bool,
    pub out_level: u16,
}

/// What the caller allows.
#[derive(Copy, Clone, Debug, Default)]
pub struct WriteMode {
    pub slice: bool,
    pub keep_dead: bool,
    pub lossless: bool,
    pub join_only: bool,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ParOutcome {
    Off,
    Done,
    Unsettled,
}

/// `written`: outputs hold every row of the inputs that stays.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WriteReport {
    pub written: bool,
    pub did_join: bool,
    pub granules_preserved: bool,
}

pub trait WriteHost: GranuleHost {
    fn inputs(&mut self) -> Result<WriteInputs, SiftError>;
    fn try_join(&mut self) -> Result<bool, SiftError>;
    fn try_hybrid(&mut self) -> Result<bool, SiftError>;
    /// Whether the key ranges let each participant of a parallel compaction write its own parts.
    fn parallel_suits(&mut self) -> Result<bool, SiftError>;
    fn try_parallel(&mut self) -> Result<ParOutcome, SiftError>;
    fn begin_sink(&mut self) -> Result<SinkParams, SiftError>;
    fn open_input(&mut self, input: usize) -> Result<InputSpan, SiftError>;
    fn close_input(&mut self, input: usize) -> Result<(), SiftError>;
    fn end_sink(&mut self) -> Result<(), SiftError>;
    /// Whether the one output kept the granules of the inputs.
    fn granules_preserved(&self) -> bool;
}

pub fn write_outputs<H: WriteHost>(
    h: &mut H,
    mode: WriteMode,
    settled: &mut SettledRows,
) -> Result<WriteReport, SiftError> {
    let done = |written| {
        Ok(WriteReport {
            written,
            ..WriteReport::default()
        })
    };
    let i = h.inputs()?;
    let plain = !mode.slice && !i.mapped;
    if !i.carry_lookup && plain && !i.folding && !i.drop_dead && h.try_join()? {
        return Ok(WriteReport {
            written: true,
            did_join: true,
            granules_preserved: true,
        });
    }
    if i.any_unsettled && !mode.lossless {
        return done(false);
    }
    let rewrite_last = !i.any_unsettled
        && !mode.keep_dead
        && plain
        && i.out_level >= u16::from(SIFT_MAX_PART_LEVEL);
    if rewrite_last && h.try_hybrid()? {
        return done(true);
    }
    if mode.join_only {
        return done(false);
    }
    if rewrite_last && !i.carry_lookup && !i.folding && h.parallel_suits()? {
        match h.try_parallel()? {
            ParOutcome::Off => {}
            outcome => return done(outcome == ParOutcome::Done),
        }
    }
    merge_rows(h, settled)
}

fn merge_rows<H: WriteHost>(
    h: &mut H,
    settled: &mut SettledRows,
) -> Result<WriteReport, SiftError> {
    let params = h.begin_sink()?;
    let mut sink = Sink::new(h, params)?;
    while let Some(i) = h.merge_next()? {
        let span = h.open_input(i)?;
        if sink.walk_input(h, i, span, settled)? {
            h.close_input(i)?;
        }
    }
    let (rows, epochs) = sink.bucket_fill(h);
    let (single_out, levels) = compute_final_flush_levels(
        &rows,
        &epochs,
        params.split,
        params.epoch_none,
        sink.outputs() as i32,
        params.out_level,
        params.bounds_hold,
    );
    sink.drain(h, single_out, &levels)?;
    h.end_sink()?;
    sink.settle_outputs(h)?;
    Ok(WriteReport {
        written: true,
        did_join: false,
        granules_preserved: h.granules_preserved() && sink.outputs() == 1,
    })
}

/// Why a compaction declined to commit (`SiftCompactFailReason`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CommitFail {
    LockBusy = 1,
    UnsettledDv = 2,
    StaleInput = 3,
    DeleteRace = 4,
    FoldConflict = 5,
}

/// One online compaction of a partition as its caller asked for it.
#[derive(Clone, Debug, Default)]
pub struct OnlinePlan {
    pub unsettled: Vec<bool>,
    pub join_only: bool,
    pub drop_dead_only: bool,
    pub keep_dead: bool,
    pub packed: bool,
}

/// Which collected deletes are adopted by the outputs.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Deletes {
    Unsettled,
    Meanwhile,
}

pub trait OnlineHost: WriteHost {
    fn prepare_online(&mut self) -> Result<OnlinePlan, SiftError>;
    fn outputs(&self) -> usize;
    /// Ends the derived view and hands the outputs to the column-delta fold.
    fn prepare_fold(&mut self) -> Result<(), SiftError>;
    fn collect_unsettled(&mut self, input: usize, settled: &SettledRows) -> Result<(), SiftError>;
    fn collect_settled(&mut self, input: usize, settled: &SettledRows) -> Result<(), SiftError>;
    /// False when an output no longer holds the row of a delete.
    fn adopt(&mut self, deletes: Deletes) -> Result<bool, SiftError>;
    fn test_gates(&mut self) -> Result<(), SiftError>;
    fn wants_lineage(&mut self, did_join: bool, any_unsettled: bool) -> Result<bool, SiftError>;
    fn lock_split(&mut self) -> Result<bool, SiftError>;
    fn lock_lineage(&mut self) -> Result<bool, SiftError>;
    fn lock_partition(&mut self) -> Result<bool, SiftError>;
    fn begin_commit(&mut self) -> Result<(), SiftError>;
    /// False when the manifest no longer holds the partition.
    fn reread_parts(&mut self) -> Result<bool, SiftError>;
    /// Takes the deletes that reached an input; false when the input was replaced.
    fn recheck_input(&mut self, input: usize) -> Result<bool, SiftError>;
    fn promote_and_release(&mut self) -> Result<(), SiftError>;
    fn commit_fold(&mut self) -> Result<bool, SiftError>;
    fn publish(&mut self, lineage: bool, granules_preserved: bool) -> Result<(), SiftError>;
    fn abandon(&mut self) -> Result<(), SiftError>;
}

/// Writes and commits an online compaction; the reason when it gave up with nothing changed.
pub fn compact_online<H: OnlineHost>(h: &mut H) -> Result<Option<CommitFail>, SiftError> {
    let plan = h.prepare_online()?;
    let mode = WriteMode {
        slice: false,
        keep_dead: plan.keep_dead,
        lossless: !plan.drop_dead_only && !plan.join_only && plan.unsettled.len() >= 2,
        join_only: plan.join_only,
    };
    let mut settled = SettledRows::default();
    let report = write_outputs(h, mode, &mut settled)?;
    if !report.written {
        return Ok(Some(CommitFail::UnsettledDv));
    }
    if plan.join_only && h.outputs() == 0 {
        return Ok(None);
    }
    let fail = commit(h, &plan, report, &settled)?;
    if fail.is_some() {
        h.abandon()?;
    }
    Ok(fail)
}

fn commit<H: OnlineHost>(
    h: &mut H,
    plan: &OnlinePlan,
    report: WriteReport,
    settled: &SettledRows,
) -> Result<Option<CommitFail>, SiftError> {
    h.prepare_fold()?;
    let ninputs = plan.unsettled.len();
    let any_unsettled = plan.unsettled.contains(&true);
    if any_unsettled && !report.did_join && h.outputs() > 0 {
        for i in (0..ninputs).filter(|&i| plan.unsettled[i]) {
            h.collect_unsettled(i, settled)?;
        }
        if !h.adopt(Deletes::Unsettled)? {
            return Ok(Some(CommitFail::DeleteRace));
        }
    }
    h.test_gates()?;
    let lineage = h.wants_lineage(report.did_join, any_unsettled)?;
    if (plan.packed && !h.lock_split()?)
        || (lineage && !h.lock_lineage()?)
        || !h.lock_partition()?
    {
        return Ok(Some(CommitFail::LockBusy));
    }
    h.begin_commit()?;
    let mut current = h.reread_parts()?;
    for i in 0..ninputs {
        current = current && h.recheck_input(i)?;
    }
    if !current {
        return Ok(Some(CommitFail::StaleInput));
    }
    if plan.keep_dead && !report.did_join && h.outputs() > 0 {
        for i in 0..ninputs {
            h.collect_settled(i, settled)?;
        }
    }
    if !h.adopt(Deletes::Meanwhile)? {
        return Ok(Some(CommitFail::DeleteRace));
    }
    h.promote_and_release()?;
    if !h.commit_fold()? {
        return Ok(Some(CommitFail::FoldConflict));
    }
    h.publish(lineage, report.granules_preserved)?;
    Ok(None)
}
