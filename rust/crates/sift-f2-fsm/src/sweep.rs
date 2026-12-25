//! Orphan sweep algorithm and 1 KiB lock-free tagged `OrphanHints` table
//! (`src/core/f2/fsm/sweep.c`).

use std::sync::atomic::{AtomicU64, Ordering};

use sift_host::{BlockNo, ExtentRange, SiftError};

use crate::wire::SiftFsmSlab;

/// Maximum share (%) of index blocks orphans may occupy without explanation + double-walk confirmation.
pub const SIFT_FSM_SWEEP_MAX_PCT: u64 = 50;

/// Number of tagged atomic slots in `OrphanHints` (`126 * 8 + 8 + 8 == 1024 B`).
pub const ORPHAN_HINTS_SLOTS: usize = 126;
const ORPHAN_HINT_PROBES: usize = 16;
const ORPHAN_TAG_MASK: u64 = !0xFFFFu64;
const ORPHAN_CNT_MASK: u64 = 0xFFFFu64;

/// Relation locator key matching PostgreSQL `RelFileLocator`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct RelLocator {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
}

impl RelLocator {
    #[inline]
    pub const fn new(spc_oid: u32, db_oid: u32, rel_number: u32) -> Self {
        Self {
            spc_oid,
            db_oid,
            rel_number,
        }
    }

    pub fn tag_and_slot(self) -> (u64, usize) {
        let mut h1 = 0x811c_9dc5u32;
        for b in self
            .spc_oid
            .to_le_bytes()
            .into_iter()
            .chain(self.db_oid.to_le_bytes())
            .chain(self.rel_number.to_le_bytes())
        {
            h1 ^= u32::from(b);
            h1 = h1.wrapping_mul(0x0100_0193);
        }
        let h2 = self.rel_number.wrapping_mul(0x85eb_ca6b)
            ^ self.db_oid
            ^ self.spc_oid.wrapping_mul(0x9e37_79b1);
        let raw_tag = ((u64::from(h1) << 32) | u64::from(h2)) & ORPHAN_TAG_MASK;
        let tag = if raw_tag != 0 { raw_tag } else { 0x1_0000u64 };
        (tag, (h1 as usize) % ORPHAN_HINTS_SLOTS)
    }
}

/// Snapshot of a hint lookup before sweeping so `clear` only clears unmodified counts.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct OrphanHintSnapshot {
    pub slot_seen: u64,
    pub overflow_seen: u64,
}

impl OrphanHintSnapshot {
    #[inline]
    pub const fn is_pending(self) -> bool {
        self.slot_seen != 0 || self.overflow_seen != 0
    }
}

/// Lock-free 1 KiB tagged orphan hint table mirroring `OrphanHints` in `sweep.c`.
#[repr(C)]
#[derive(Debug)]
pub struct OrphanHints {
    slots: [AtomicU64; ORPHAN_HINTS_SLOTS],
    overflow: AtomicU64,
    life: u64,
}

impl OrphanHints {
    /// Creates a fresh hint table with non-zero shared-memory `life` epoch (`life | 1`).
    pub fn new(life_seed: u32) -> Self {
        Self {
            slots: core::array::from_fn(|_| AtomicU64::new(0)),
            overflow: AtomicU64::new(0),
            life: u64::from(life_seed | 1),
        }
    }

    #[inline]
    pub const fn shm_life(&self) -> u32 {
        self.life as u32
    }

    /// Records that an error path may have left orphan extents in `loc` (`sift_fsm_note_orphans`).
    pub fn note_orphans(&self, loc: RelLocator) {
        let (tag, idx0) = loc.tag_and_slot();

        // First probe for existing slot matching `tag`.
        for k in 0..ORPHAN_HINT_PROBES {
            let slot = &self.slots[(idx0 + k) % ORPHAN_HINTS_SLOTS];
            let mut cur = slot.load(Ordering::Acquire);
            while (cur & ORPHAN_TAG_MASK) == tag {
                let next = if (cur & ORPHAN_CNT_MASK) < ORPHAN_CNT_MASK {
                    cur + 1
                } else {
                    cur
                };
                if next == cur {
                    return;
                }
                match slot.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => return,
                    Err(actual) => cur = actual,
                }
            }
        }

        // Second probe to claim an empty slot (or matching tag inserted concurrently).
        for k in 0..ORPHAN_HINT_PROBES {
            let slot = &self.slots[(idx0 + k) % ORPHAN_HINTS_SLOTS];
            let mut cur = slot.load(Ordering::Acquire);
            while cur == 0 || (cur & ORPHAN_TAG_MASK) == tag {
                let next = if cur == 0 {
                    tag | 1
                } else if (cur & ORPHAN_CNT_MASK) < ORPHAN_CNT_MASK {
                    cur + 1
                } else {
                    cur
                };
                if next == cur {
                    return;
                }
                match slot.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => return,
                    Err(actual) => cur = actual,
                }
            }
        }

        self.overflow.fetch_add(1, Ordering::AcqRel);
    }

    pub fn read(&self, loc: RelLocator) -> OrphanHintSnapshot {
        let (tag, idx0) = loc.tag_and_slot();
        let mut slot_seen = 0u64;
        for k in 0..ORPHAN_HINT_PROBES {
            let cur = self.slots[(idx0 + k) % ORPHAN_HINTS_SLOTS].load(Ordering::Acquire);
            if (cur & ORPHAN_TAG_MASK) == tag {
                slot_seen = cur;
                break;
            }
        }
        OrphanHintSnapshot {
            slot_seen,
            overflow_seen: self.overflow.load(Ordering::Acquire),
        }
    }

    pub fn pending(&self, loc: RelLocator) -> bool {
        self.read(loc).is_pending()
    }

    /// Clears the hint only if no concurrent writer incremented it during the sweep.
    pub fn clear(&self, loc: RelLocator, snap: OrphanHintSnapshot) {
        if snap.overflow_seen != 0 {
            let _ = self.overflow.compare_exchange(
                snap.overflow_seen,
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
        if snap.slot_seen != 0 {
            let (tag, idx0) = loc.tag_and_slot();
            for k in 0..ORPHAN_HINT_PROBES {
                let slot = &self.slots[(idx0 + k) % ORPHAN_HINTS_SLOTS];
                let cur = slot.load(Ordering::Acquire);
                if (cur & ORPHAN_TAG_MASK) == tag {
                    let _ = slot.compare_exchange(
                        snap.slot_seen,
                        0,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                    break;
                }
            }
        }
    }

    /// True if a sweep is due (`sift_fsm_sweep_due`).
    pub fn sweep_due(&self, loc: RelLocator, root_swept_start: u32) -> bool {
        self.pending(loc) || self.life == 0 || root_swept_start != self.shm_life()
    }
}

/// Reason an orphan sweep conservatively declined to free anything (`sweep.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SweepAbortReason {
    OverlappingNames,
    PastHighWater,
    UnexplainedMajorityOrphans,
    SecondWalkDisagreed,
}

impl SweepAbortReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OverlappingNames => "two names, or a name and a free list, overlap",
            Self::PastHighWater => "a name lies past the high-water mark",
            Self::UnexplainedMajorityOrphans => {
                "the orphans are over half of the index and no restart or failed writer explains them"
            }
            Self::SecondWalkDisagreed => "a second walk named other extents or orphans",
        }
    }
}

/// Planned result of computing orphan gaps below `high_water`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SweepPlan {
    Complete {
        orphans: Vec<ExtentRange>,
        total_blocks: u64,
    },
    Aborted(SweepAbortReason),
}

/// Computes orphan runs below `high_water`, splitting every gap at metadata slab
/// boundaries so a single orphan extent never spans both a slab and the data zone
/// (`orphan_runs` + `add_orphans` in `sweep.c`).
///
/// `slabs` MUST be sorted in ascending `start` order.
pub fn compute_orphan_runs(
    high_water: u32,
    named_and_free: &[ExtentRange],
    slabs: &[SiftFsmSlab],
) -> Result<SweepPlan, SiftError> {
    let mut held = named_and_free.to_vec();
    held.sort_by_key(|e| e.start.as_u32());

    let mut cur = 0u64;
    let mut slab_idx = 0usize;
    let mut orphans = Vec::new();
    let mut total_blocks = 0u64;

    for e in held {
        let start = u64::from(e.start.as_u32());
        if e.nblocks == 0 || start < cur {
            return Ok(SweepPlan::Aborted(SweepAbortReason::OverlappingNames));
        }
        add_slab_split_orphans(
            cur,
            start,
            slabs,
            &mut slab_idx,
            &mut orphans,
            &mut total_blocks,
        )?;
        cur = start + u64::from(e.nblocks);
    }
    let hw = u64::from(high_water);
    if cur > hw {
        return Ok(SweepPlan::Aborted(SweepAbortReason::PastHighWater));
    }
    add_slab_split_orphans(
        cur,
        hw,
        slabs,
        &mut slab_idx,
        &mut orphans,
        &mut total_blocks,
    )?;
    Ok(SweepPlan::Complete {
        orphans,
        total_blocks,
    })
}

/// Splits a single orphan gap `[start, end)` at sorted metadata slab boundaries so
/// no returned extent spans both a slab and the data zone (`add_orphans` in `sweep.c`).
pub fn split_orphan_gap(
    start: u64,
    end: u64,
    slabs: &[SiftFsmSlab],
    slab_idx: &mut usize,
) -> Result<Vec<ExtentRange>, SiftError> {
    let mut out = Vec::new();
    let mut total = 0u64;
    add_slab_split_orphans(start, end, slabs, slab_idx, &mut out, &mut total)?;
    Ok(out)
}

fn add_slab_split_orphans(
    mut start: u64,
    end: u64,
    slabs: &[SiftFsmSlab],
    slab_idx: &mut usize,
    out: &mut Vec<ExtentRange>,
    total_blocks: &mut u64,
) -> Result<(), SiftError> {
    if start >= end {
        return Ok(());
    }
    *total_blocks += end - start;
    while start < end {
        let mut stop = end;
        while *slab_idx < slabs.len() {
            let slab = &slabs[*slab_idx];
            let hi = u64::from(slab.start) + u64::from(slab.nblocks);
            if start < hi {
                let slab_start = u64::from(slab.start);
                stop = end.min(if start < slab_start { slab_start } else { hi });
                break;
            }
            *slab_idx += 1;
        }
        let len = u32::try_from(stop - start).map_err(|_| SiftError::Range {
            msg: "orphan extent length overflows u32".to_owned(),
        })?;
        out.push(ExtentRange::new(BlockNo::new(start as u32), len)?);
        start = stop;
    }
    Ok(())
}

/// Evaluates the 50% safety gate (`orphans_safe` + `orphans_explained` in `sweep.c`).
pub fn check_orphans_safe(
    high_water: u32,
    orphan_blocks: u64,
    root_swept_start: u32,
    shm_life: u32,
    hinted: bool,
    second_walk_matches: impl FnOnce() -> bool,
) -> Result<(), SweepAbortReason> {
    if orphan_blocks * 100 <= u64::from(high_water) * SIFT_FSM_SWEEP_MAX_PCT {
        return Ok(());
    }
    let explained =
        hinted || (root_swept_start != 0 && shm_life != 0 && root_swept_start != shm_life);
    if !explained {
        return Err(SweepAbortReason::UnexplainedMajorityOrphans);
    }
    if second_walk_matches() {
        Ok(())
    } else {
        Err(SweepAbortReason::SecondWalkDisagreed)
    }
}

/// Per-backend transaction/subtransaction tracker of relations that allocated blocks
/// (`FsmAllocTouched` + `alloc_{xact,subxact,exit}_cb` in `sweep.c`).
#[derive(Clone, Debug, Default)]
pub struct AllocTouchTracker {
    entries: Vec<(RelLocator, u32)>,
}

impl AllocTouchTracker {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn track(&mut self, loc: RelLocator, subid: u32) {
        if self
            .entries
            .iter()
            .rev()
            .any(|&(l, s)| l == loc && s == subid)
        {
            return;
        }
        self.entries.push((loc, subid));
    }

    /// On transaction abort or process exit, returns every tracked locator and clears the list.
    pub fn drain_all(&mut self) -> Vec<RelLocator> {
        self.entries.drain(..).map(|(l, _)| l).collect()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// On subtransaction abort, returns all locators owned by `subid` and removes them.
    pub fn abort_subxact(&mut self, subid: u32) -> Vec<RelLocator> {
        let mut aborted = Vec::new();
        self.entries.retain(|&(loc, s)| {
            if s == subid {
                aborted.push(loc);
                false
            } else {
                true
            }
        });
        aborted
    }

    /// On subtransaction commit, promotes entries of `subid` to `parent_subid` with dedup.
    pub fn commit_subxact(&mut self, subid: u32, parent_subid: u32) {
        let mut kept: Vec<(RelLocator, u32)> = Vec::with_capacity(self.entries.len());
        for (loc, s) in self.entries.drain(..) {
            if s == subid {
                if !kept.iter().any(|&(l, ps)| l == loc && ps == parent_subid) {
                    kept.push((loc, parent_subid));
                }
            } else {
                kept.push((loc, s));
            }
        }
        self.entries = kept;
    }
}

/// Complete snapshot of one orphan-sweep walk for double-walk confirmation (`Sweep` in `sweep.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SweepWalkSnapshot {
    pub locator: RelLocator,
    pub nblocks: u32,
    pub high_water: u32,
    pub root_swept_start: u32,
    pub root_pool_mask: u32,
    pub meta_bytes: Vec<u8>,
    pub root_page: Vec<u8>,
    pub named_counts: Vec<u32>,
    pub nheld: usize,
    pub orphans: Vec<ExtentRange>,
    pub orphan_blocks: u64,
}

/// In-memory accumulator replacing `Tuplesortstate` + `SiftSpool` during one sweep walk.
#[derive(Clone, Debug, Default)]
pub struct SweepAccumulator {
    held: Vec<ExtentRange>,
    last: Option<ExtentRange>,
    pub nheld: usize,
    pub named_counts: [u32; 32],
}

impl SweepAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, kind: usize, start: u32, nblocks: u32) {
        if kind < self.named_counts.len() {
            self.named_counts[kind] = self.named_counts[kind].saturating_add(nblocks);
        }
        if let Some(ref mut last) = self.last
            && u64::from(last.start.as_u32()) + u64::from(last.nblocks) == u64::from(start)
            && u64::from(last.nblocks) + u64::from(nblocks) <= u64::from(u32::MAX)
        {
            last.nblocks += nblocks;
            return;
        }
        if let Some(prev) = self.last.take() {
            self.held.push(prev);
        }
        if let Ok(ext) = ExtentRange::new(BlockNo::new(start), nblocks) {
            self.last = Some(ext);
        }
        self.nheld += 1;
    }

    pub fn finish(
        mut self,
        high_water: u32,
        slabs: &[SiftFsmSlab],
    ) -> Result<SweepPlan, SiftError> {
        if let Some(last) = self.last.take() {
            self.held.push(last);
        }
        compute_orphan_runs(high_water, &self.held, slabs)
    }
}
