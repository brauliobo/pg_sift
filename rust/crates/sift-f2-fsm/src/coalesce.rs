//! Extent coalescing, power-of-two class decomposition, merge-and-split runs,
//! release-guard double-free validation, and bulk-run extent tracking
//! (`src/core/f2/fsm/{coalesce.c,merge.h,release_guard.c}` + `src/core/f2/bulk_*.c`).

use sift_f2_wire::page::{SIFT_F2_LOCK_FLOOR, SIFT_FSM_BLKNO};
use sift_host::{BlockNo, ExtentRange, SiftError};

use crate::wire::{
    SIFT_FSM_META_SLAB, SIFT_FSM_NCLASSES, class_blocks, class_floor, high_water_check,
};

/// Sorts extents by start block, rejects any overlap with `Err(CorruptIndex)`,
/// and coalesces contiguous runs (`coalesce` in `coalesce.c`).
pub fn coalesce_extents(mut extents: Vec<ExtentRange>) -> Result<Vec<ExtentRange>, SiftError> {
    extents.sort_by_key(|e| e.start.as_u32());
    let mut runs: Vec<ExtentRange> = Vec::with_capacity(extents.len());
    for ext in extents {
        if let Some(last) = runs.last_mut() {
            let last_end = u64::from(last.start.as_u32()) + u64::from(last.nblocks);
            let next_start = u64::from(ext.start.as_u32());
            if next_start < last_end {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Free extents overlap at block {}.", ext.start.as_u32()),
                    detail: format!(
                        "previous [{}, +{}) overlaps [{}, +{})",
                        last.start.as_u32(),
                        last.nblocks,
                        ext.start.as_u32(),
                        ext.nblocks
                    ),
                });
            }
            if next_start == last_end {
                let merged = last_end
                    .checked_add(u64::from(ext.nblocks))
                    .and_then(|e| u32::try_from(e - u64::from(last.start.as_u32())).ok())
                    .ok_or_else(|| SiftError::CorruptIndex {
                        msg: "Coalesced free extent overflows u32".to_owned(),
                        detail: String::new(),
                    })?;
                last.nblocks = merged;
                continue;
            }
        }
        runs.push(ext);
    }
    Ok(runs)
}

/// Cuts a contiguous run into largest-fitting power-of-two size classes (`cut_into_classes`).
pub fn cut_into_classes(run: ExtentRange) -> Vec<(usize, ExtentRange)> {
    let mut out = Vec::new();
    let mut start = run.start.as_u32();
    let mut left = u64::from(run.nblocks);
    while left > 0 {
        let cls = class_floor(left);
        let len = class_blocks(cls);
        out.push((
            cls,
            ExtentRange {
                start: BlockNo::new(start),
                nblocks: len,
            },
        ));
        start += len;
        left -= u64::from(len);
    }
    out
}

/// Result of merging listed + newly matured extents (`FsmMerge` + `split_runs` in `merge.h`).
#[derive(Clone, Debug)]
pub struct MergeSplitPlan {
    /// Coalesced maximal contiguous runs in ascending `start` order.
    pub runs: Vec<ExtentRange>,
    /// Largest single run capped at `SIFT_FSM_META_SLAB` (256).
    pub largest: u32,
    /// `first[n]` = lowest start block of a run with `>= n` blocks (`1..=largest`).
    pub first: Vec<BlockNo>,
    /// Power-of-two extents per class (`0..SIFT_FSM_NCLASSES`) after carving `home` and `cut`.
    pub by_class: [Vec<BlockNo>; SIFT_FSM_NCLASSES],
    /// Count of output extents in class `k` that already existed identically in `listed`.
    pub matched: [usize; SIFT_FSM_NCLASSES],
}

impl MergeSplitPlan {
    /// Merges `listed` and `added` extents, rejects overlaps, and records `first[1..=256]`.
    pub fn merge(listed: &[ExtentRange], added: &[ExtentRange]) -> Result<Self, SiftError> {
        let mut combined = Vec::with_capacity(listed.len() + added.len());
        combined.extend_from_slice(listed);
        combined.extend_from_slice(added);
        let runs = coalesce_extents(combined)?;

        let mut largest = 0u32;
        let mut first = vec![BlockNo::INVALID; (SIFT_FSM_META_SLAB as usize) + 1];
        for run in &runs {
            let cap = run.nblocks.min(SIFT_FSM_META_SLAB);
            while largest < cap {
                largest += 1;
                first[largest as usize] = run.start;
            }
        }

        Ok(Self {
            runs,
            largest,
            first,
            by_class: core::array::from_fn(|_| Vec::new()),
            matched: [0; SIFT_FSM_NCLASSES],
        })
    }

    /// Computes the start of the contiguous free tail ending at `end` (`tail_start` in `merge.h`).
    pub fn tail_start(&self, end: BlockNo, home: Option<ExtentRange>) -> BlockNo {
        let end_raw = end.as_u32();
        let candidate = self.runs.iter().rev().find(|r| r.start.as_u32() < end_raw);
        let Some(run) = candidate else {
            return end;
        };
        if u64::from(run.start.as_u32()) + u64::from(run.nblocks) != u64::from(end_raw) {
            return end;
        }
        let skip = match home {
            Some(h) if h.start == run.start => h.nblocks,
            _ => 0,
        };
        BlockNo::new(run.start.as_u32() + skip)
    }

    /// Splits merged runs into power-of-two size classes excluding `home` (new slab) and `cut` (truncated tail).
    pub fn split_into_classes(
        &mut self,
        listed: &[ExtentRange],
        home: Option<ExtentRange>,
        cut: Option<BlockNo>,
    ) {
        let mut sorted_listed = listed.to_vec();
        sorted_listed.sort_by_key(|e| e.start.as_u32());
        let mut old_idx = 0usize;

        for slot in &mut self.by_class {
            slot.clear();
        }
        self.matched = [0; SIFT_FSM_NCLASSES];

        for &(mut run) in &self.runs {
            if let Some(h) = home
                && run.start == h.start
            {
                let next_start = run.start.as_u32() + h.nblocks;
                run.nblocks = run.nblocks.saturating_sub(h.nblocks);
                run.start = BlockNo::new(next_start);
            }
            if run.nblocks == 0 {
                continue;
            }
            if let Some(c) = cut
                && run.start == c
            {
                continue;
            }
            let mut start = run.start.as_u32();
            let mut left = u64::from(run.nblocks);
            while left > 0 {
                let cls = class_floor(left);
                let n = class_blocks(cls);
                while old_idx < sorted_listed.len() && sorted_listed[old_idx].start.as_u32() < start
                {
                    old_idx += 1;
                }
                if old_idx < sorted_listed.len()
                    && sorted_listed[old_idx].start.as_u32() == start
                    && sorted_listed[old_idx].nblocks == n
                {
                    self.matched[cls] += 1;
                }
                self.by_class[cls].push(BlockNo::new(start));
                start += n;
                left -= u64::from(n);
            }
        }
    }
}

/// Validates a batch of extents before release/quarantine (`check_batch` in `release_guard.c`):
/// rejects zero length, block 0/1, ranges reaching `SIFT_F2_LOCK_FLOOR`, and duplicates/overlaps.
pub fn release_guard_check_batch(extents: &[ExtentRange]) -> Result<(), SiftError> {
    for &e in extents {
        let end = u64::from(e.start.as_u32()) + u64::from(e.nblocks);
        if e.nblocks == 0
            || e.start.as_u32() <= SIFT_FSM_BLKNO
            || end > u64::from(SIFT_F2_LOCK_FLOOR)
        {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "A release of {} blocks at block {} is not a range of blocks that can be freed.",
                    e.nblocks,
                    e.start.as_u32()
                ),
                detail: String::new(),
            });
        }
    }
    if extents.len() > 1 {
        let mut sorted = extents.to_vec();
        sorted.sort_by_key(|e| e.start.as_u32());
        for w in sorted.windows(2) {
            let prev_end = u64::from(w[0].start.as_u32()) + u64::from(w[0].nblocks);
            if prev_end > u64::from(w[1].start.as_u32()) {
                return Err(SiftError::CorruptIndex {
                    msg: format!("A release names block {} twice.", w[1].start.as_u32()),
                    detail: String::new(),
                });
            }
        }
    }
    Ok(())
}

/// Double-free guard checking that none of `extents` overlaps any block already
/// present in free lists, MVCC quarantine, or structural queue (`check_unheld`).
pub fn release_guard_check_unheld(
    extents: &[ExtentRange],
    existing_held: &[ExtentRange],
) -> Result<(), SiftError> {
    release_guard_check_batch(extents)?;
    if existing_held.is_empty() || extents.is_empty() {
        return Ok(());
    }
    let mut held = existing_held.to_vec();
    held.sort_by_key(|e| e.start.as_u32());

    for &e in extents {
        let e_start = u64::from(e.start.as_u32());
        let e_end = e_start + u64::from(e.nblocks);
        let idx =
            held.partition_point(|h| u64::from(h.start.as_u32()) + u64::from(h.nblocks) <= e_start);
        if idx < held.len() && u64::from(held[idx].start.as_u32()) < e_end {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "A release of block {} frees a block that is free or queued already (duplicate release of block {}).",
                    e.start.as_u32(),
                    held[idx].start.as_u32()
                ),
                detail: String::new(),
            });
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Bulk run fresh-extent tracker (`src/core/f2/bulk_run.c` & `bulk_io.c`)
// ---------------------------------------------------------------------------

/// Tracks freshly zero-extended extents in a bulk build run (`SiftBulkRun`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BulkRunTracker {
    fresh: Vec<ExtentRange>,
    written: usize,
}

impl BulkRunTracker {
    /// Plans fresh extension ranges for `extents` against physical `eof` (`extend_run_extents`),
    /// checking high-water limits before extending.
    pub fn plan_fresh(extents: &[ExtentRange], mut eof: u32) -> Result<(Self, u32), SiftError> {
        let mut sorted = extents.to_vec();
        sorted.sort_by_key(|e| e.start.as_u32());
        let mut fresh = Vec::new();
        for e in sorted {
            high_water_check(e.start, e.nblocks)?;
            let start = e.start.as_u32();
            let end = start + e.nblocks;
            if eof < start {
                // Gap before `start` is zero-extended but NOT marked fresh.
                eof = start;
            }
            if eof < end {
                fresh.push(ExtentRange::new(BlockNo::new(eof), end - eof)?);
                eof = end;
            }
        }
        Ok((Self { fresh, written: 0 }, eof))
    }

    /// Creates a tracker where all `extents` are already known fresh (`sift_bulk_run_start_fresh`).
    pub fn from_fresh(extents: Vec<ExtentRange>) -> Self {
        Self {
            fresh: extents,
            written: 0,
        }
    }

    /// Returns true if `blk` lies in a freshly extended range (`sift_bulk_run_fresh`).
    pub fn is_fresh(&self, blk: BlockNo) -> bool {
        self.fresh.iter().any(|r| r.contains(blk))
    }

    pub fn fresh_extents(&self) -> &[ExtentRange] {
        &self.fresh
    }

    pub fn note_written(&mut self, count: usize) {
        self.written += count;
    }

    pub fn written_pages(&self) -> usize {
        self.written
    }
}

/// Sorts extents by ascending `start`, checks `end <= max_block_number`, and
/// returns the maximum `end` across all extents (`bulk_run.c:extend_run_extents`).
pub fn sort_extents_and_max_end(
    extents: &mut [(u32, u32)],
    max_block_number: u32,
) -> Result<u32, SiftError> {
    extents.sort_by_key(|e| e.0);
    let mut max_end = 0u32;
    for &(start, nblocks) in extents.iter() {
        let end64 = u64::from(start) + u64::from(nblocks);
        if end64 > u64::from(max_block_number) {
            return Err(SiftError::limit(
                format!("cannot grow past {max_block_number} blocks"),
                "Split the table, or partition it, so that each index is smaller.",
            ));
        }
        max_end = max_end.max(end64 as u32);
    }
    Ok(max_end)
}

/// Returns `true` if `blk` falls within any `(start, nblocks)` extent (`sift_bulk_run_fresh`).
pub fn extents_contain_block(extents: &[(u32, u32)], blk: u32) -> bool {
    extents
        .iter()
        .any(|&(start, nblocks)| blk >= start && blk - start < nblocks)
}
