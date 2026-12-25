//! Compaction and grouping of the sorted runs of a BM25 index build (`bm25/build/runs.c`).

use sift_host::SiftError;

use crate::merge_policy::{
    RunLimits, RunMetric, build_block_runs, build_group_end, build_group_runs,
};

/// Level of a run that is never merged again.
pub const SEALED_LEVEL: i32 = i32::MAX;

pub trait RunHost {
    /// Frees the build's buffers for merging; returns the fan-in the memory left allows.
    fn park(&mut self) -> Result<usize, SiftError>;
    /// Merges `count` runs from `first` into one (keeps a single one), of `level`, at `slot`.
    fn place(
        &mut self,
        first: usize,
        count: usize,
        slot: usize,
        level: i32,
    ) -> Result<RunMetric, SiftError>;
    fn unpark(&mut self) -> Result<(), SiftError>;
}

/// Merges the block of the `m` newest runs in groups that fit `lim`.
fn merge_block<H: RunHost>(
    h: &mut H,
    runs: &mut Vec<RunMetric>,
    m: usize,
    fanin: usize,
    lim: RunLimits,
) -> Result<(), SiftError> {
    let first = runs.len() - m;
    let level = runs[first].level + 1;
    let (mut slot, mut i) = (first, first);
    while i < runs.len() {
        let last = build_group_runs(runs, i, fanin, lim).max(i + 1);
        let next = if last - i > 1 { level } else { SEALED_LEVEL };
        runs[slot] = h.place(i, last - i, slot, next)?;
        slot += 1;
        i = last;
    }
    runs.truncate(slot);
    Ok(())
}

/// While `fanin` of the newest runs share a level, merges them; `runs` follows what the host holds.
pub fn compact_runs<H: RunHost>(
    h: &mut H,
    runs: &mut Vec<RunMetric>,
    fanin: usize,
    lim: RunLimits,
) -> Result<(), SiftError> {
    let mut m = build_block_runs(runs, SEALED_LEVEL);
    if m < fanin {
        return Ok(());
    }
    let fanin = h.park()?;
    loop {
        merge_block(h, runs, m, fanin, lim)?;
        m = build_block_runs(runs, SEALED_LEVEL);
        if m < fanin {
            break;
        }
    }
    h.unpark()
}

/// The exclusive end of each segment's group of runs.
#[must_use]
pub fn group_ends(runs: &[RunMetric], lim: RunLimits) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut first = 0;
    while first < runs.len() {
        first = build_group_end(runs, first, lim).max(first + 1);
        ends.push(first);
    }
    ends
}
