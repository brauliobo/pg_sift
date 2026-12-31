//! Extent coalescing, power-of-two class decomposition, merge-and-split runs,
//! release-guard double-free validation, and bulk-run extent tracking
//! (`src/core/f2/fsm/{coalesce.c,merge.h,release_guard.c}` + `src/core/f2/bulk_*.c`).

use sift_f2_wire::page::{SIFT_F2_LOCK_FLOOR, SIFT_FSM_BLKNO};
use sift_host::{BlockNo, ExtentRange, SiftError};

use crate::wire::{SiftFsmExtent, class_blocks, class_floor};

/// Sorts extents by start block, rejects any overlap with `Err(CorruptIndex)`,
/// and coalesces contiguous runs (`coalesce` in `coalesce.c`).
pub fn coalesce_extents(mut extents: Vec<ExtentRange>) -> Result<Vec<ExtentRange>, SiftError> {
    sift_host::sort::sort_by_key(&mut extents[..], |e| e.start.as_u32());
    let mut runs: Vec<ExtentRange> = Vec::with_capacity(extents.len());
    for ext in extents {
        if let Some(last) = runs.last_mut() {
            let last_end = u64::from(last.start.as_u32()) + u64::from(last.nblocks);
            let next_start = u64::from(ext.start.as_u32());
            if next_start < last_end {
                return Err(SiftError::corrupt_index(format!("Free extents overlap at block {}.", ext.start.as_u32()))
                    .with_detail(format!(
                        "previous [{}, +{}) overlaps [{}, +{})",
                        last.start.as_u32(),
                        last.nblocks,
                        ext.start.as_u32(),
                        ext.nblocks
                    )));
            }
            if next_start == last_end {
                let merged = last_end
                    .checked_add(u64::from(ext.nblocks))
                    .and_then(|e| u32::try_from(e - u64::from(last.start.as_u32())).ok())
                    .ok_or_else(|| SiftError::corrupt_index("Coalesced free extent overflows u32"))?;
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
        out.push((cls, ExtentRange { start: BlockNo::new(start), nblocks: len }));
        start += len;
        left -= u64::from(len);
    }
    out
}

/// Validates a batch of extents before release/quarantine (`check_batch` in `release_guard.c`):
/// rejects zero length, block 0/1, ranges reaching `SIFT_F2_LOCK_FLOOR`, and duplicates/overlaps.
pub fn release_guard_check_batch(extents: &[ExtentRange]) -> Result<(), SiftError> {
    for &e in extents {
        let end = u64::from(e.start.as_u32()) + u64::from(e.nblocks);
        if e.nblocks == 0 || e.start.as_u32() <= SIFT_FSM_BLKNO || end > u64::from(SIFT_F2_LOCK_FLOOR) {
            return Err(SiftError::corrupt_index(format!(
                "A release of {} blocks at block {} is not a range of blocks that can be freed.",
                e.nblocks,
                e.start.as_u32()
            )));
        }
    }
    if extents.len() > 1 {
        let mut sorted = extents.to_vec();
        sift_host::sort::sort_by_key(&mut sorted[..], |e| e.start.as_u32());
        for w in sorted.windows(2) {
            let prev_end = u64::from(w[0].start.as_u32()) + u64::from(w[0].nblocks);
            if prev_end > u64::from(w[1].start.as_u32()) {
                return Err(SiftError::corrupt_index(format!("A release names block {} twice.", w[1].start.as_u32())));
            }
        }
    }
    Ok(())
}

/// The blocks of one release in block order, compared with the lists of the allocator page by page.
#[derive(Debug)]
pub struct ReleaseCheck(Vec<ExtentRange>);

impl ReleaseCheck {
    pub fn new(mut extents: Vec<ExtentRange>) -> Result<Self, SiftError> {
        release_guard_check_batch(&extents)?;
        sift_host::sort::sort_by_key(&mut extents[..], |e| e.start.as_u32());
        Ok(Self(extents))
    }

    /// Refuses a release of blocks that `held` names as free, in quarantine or queued already.
    pub fn check_unheld(&self, held: &[SiftFsmExtent]) -> Result<(), SiftError> {
        for h in held.iter().filter(|h| h.nblocks > 0) {
            let (start, end) = (u64::from(h.start), u64::from(h.start) + u64::from(h.nblocks));
            let at = self.0.partition_point(|e| u64::from(e.start.as_u32()) + u64::from(e.nblocks) <= start);
            if let Some(e) = self.0.get(at).filter(|e| u64::from(e.start.as_u32()) < end) {
                return Err(SiftError::corrupt_index(format!(
                    "A release of block {} frees a block that is free or queued already (duplicate release of block {}).",
                    e.start.as_u32(),
                    h.start
                )));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Bulk run fresh-extent tracker (`src/core/f2/bulk_run.c` & `bulk_io.c`)
// ---------------------------------------------------------------------------

/// Sorts extents by ascending `start`, checks `end <= max_block_number`, and
/// returns the maximum `end` across all extents (`bulk_run.c:extend_run_extents`).
pub fn sort_extents_and_max_end(extents: &mut [(u32, u32)], max_block_number: u32) -> Result<u32, SiftError> {
    sift_host::sort::sort_by_key(&mut extents[..], |e| e.0);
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
    extents.iter().any(|&(start, nblocks)| blk >= start && blk - start < nblocks)
}
