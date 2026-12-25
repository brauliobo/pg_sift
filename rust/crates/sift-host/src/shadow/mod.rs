//! Memory-simulated shadow disk (`ShadowDisk`) and read-only standby replay
//! view (`StandbyView`) for deterministic pure-Rust storage testing, crash
//! recovery verification, and O(1) disk-safety invariant checking.
//!
//! Enforces in O(1):
//! - Per-block lifecycle state machine:
//!   `Unallocated -> AllocatedUncommitted -> Live { owner_kind, generation } -> Leased { slot } -> Quarantined { safe_xid } -> Free`
//! - No reading `Free` or `Unallocated` blocks (immediate on-disk UAF panic).
//! - No `Free -> Free`, `Quarantined -> Quarantined`, or `Free -> Quarantined`
//!   transitions (immediate on-disk double-free panic).
//! - No writing outside an active `XlogTx` / `XlogGuard` (immediate WAL
//!   violation panic).
//! - 100% block conservation (`Live ∪ Leased ∪ Quarantined ∪ Free == 0..nblocks`
//!   at every quiescent state, and total state counts `== nblocks` at all times).
//! - Crash-at-every-WAL-commit snapshots (`simulate_crash_at(lsn)`,
//!   `clone_at_lsn(lsn)`) and standby replay views (`standby_view(replay_lsn)`).

mod disk;
mod standby;

use std::collections::{BTreeMap, HashMap};

use sift_abi::SIFT_RS_BLCKSZ;

use crate::SiftError;
use crate::page_guard::{BlockNo, ExtentRange, XlogImageMode};

pub use disk::ShadowDisk;
pub use standby::StandbyView;

/// High-level owner classification for a `Live` on-disk block.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum BlockOwnerKind {
    Meta,
    FsmMeta,
    FsmPage,
    FsmSlab,
    Manifest,
    PartHeader,
    PartData,
    DelVec,
    L0Slab,
    ScopeDir,
    Derived,
    Custom(u16),
}

/// Per-block shadow lifecycle state tracked in O(1) per block.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BlockState {
    Unallocated,
    AllocatedUncommitted,
    Live {
        owner_kind: BlockOwnerKind,
        generation: u64,
    },
    Leased {
        slot: u32,
    },
    Quarantined {
        safe_xid: u64,
    },
    Free,
}

/// O(1) population counts across all block states for block-conservation checks.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BlockStateCounts {
    pub unallocated: usize,
    pub allocated_uncommitted: usize,
    pub live: usize,
    pub leased: usize,
    pub quarantined: usize,
    pub free: usize,
}

impl BlockStateCounts {
    #[inline]
    pub const fn total(self) -> usize {
        self.unallocated
            + self.allocated_uncommitted
            + self.live
            + self.leased
            + self.quarantined
            + self.free
    }

    /// Count of blocks in the four committed/quiescent lifecycle partitions:
    /// `Live ∪ Leased ∪ Quarantined ∪ Free`.
    #[inline]
    pub const fn managed_total(self) -> usize {
        self.live + self.leased + self.quarantined + self.free
    }

    pub(super) fn inc(&mut self, state: BlockState) {
        match state {
            BlockState::Unallocated => self.unallocated += 1,
            BlockState::AllocatedUncommitted => self.allocated_uncommitted += 1,
            BlockState::Live { .. } => self.live += 1,
            BlockState::Leased { .. } => self.leased += 1,
            BlockState::Quarantined { .. } => self.quarantined += 1,
            BlockState::Free => self.free += 1,
        }
    }

    pub(super) fn dec(&mut self, state: BlockState) {
        match state {
            BlockState::Unallocated => self.unallocated -= 1,
            BlockState::AllocatedUncommitted => self.allocated_uncommitted -= 1,
            BlockState::Live { .. } => self.live -= 1,
            BlockState::Leased { .. } => self.leased -= 1,
            BlockState::Quarantined { .. } => self.quarantined -= 1,
            BlockState::Free => self.free -= 1,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct DiskSnapshot {
    pub(super) lsn: u64,
    pub(super) pages: Vec<[u8; SIFT_RS_BLCKSZ]>,
    pub(super) states: Vec<BlockState>,
    pub(super) counts: BlockStateCounts,
}

#[derive(Debug)]
pub(super) struct StagedPage {
    pub(super) mode: XlogImageMode,
    pub(super) page: [u8; SIFT_RS_BLCKSZ],
}

#[derive(Debug)]
pub(super) struct ShadowInner {
    pub(super) pages: Vec<[u8; SIFT_RS_BLCKSZ]>,
    pub(super) states: Vec<BlockState>,
    pub(super) counts: BlockStateCounts,
    pub(super) current_lsn: u64,
    pub(super) next_xlog_id: u64,
    pub(super) active_xlogs: HashMap<u64, Vec<(BlockNo, StagedPage)>>,
    pub(super) snapshots: BTreeMap<u64, DiskSnapshot>,
    pub(super) aborted_xlogs: u64,
    pub(super) replay_zero_hole: bool,
}

impl ShadowInner {
    pub(super) fn new_with_state(nblocks: u32, initial: BlockState) -> Self {
        let n = nblocks as usize;
        let pages = vec![[0u8; SIFT_RS_BLCKSZ]; n];
        let states = vec![initial; n];
        let mut counts = BlockStateCounts::default();
        match initial {
            BlockState::Unallocated => counts.unallocated = n,
            BlockState::AllocatedUncommitted => counts.allocated_uncommitted = n,
            BlockState::Live { .. } => counts.live = n,
            BlockState::Leased { .. } => counts.leased = n,
            BlockState::Quarantined { .. } => counts.quarantined = n,
            BlockState::Free => counts.free = n,
        }
        let mut inner = Self {
            pages,
            states,
            counts,
            current_lsn: 0,
            next_xlog_id: 1,
            active_xlogs: HashMap::new(),
            snapshots: BTreeMap::new(),
            aborted_xlogs: 0,
            replay_zero_hole: false,
        };
        inner.record_snapshot();
        inner
    }

    #[inline]
    pub(super) fn nblocks(&self) -> u32 {
        self.states.len() as u32
    }

    pub(super) fn set_state(&mut self, blkno: BlockNo, next: BlockState) {
        let idx = blkno.as_usize();
        let prev = self.states[idx];
        self.counts.dec(prev);
        self.states[idx] = next;
        self.counts.inc(next);
        debug_assert_eq!(self.counts.total(), self.states.len());
    }

    pub(super) fn extend_unallocated(&mut self, count: u32) -> ExtentRange {
        let start = BlockNo::new(self.nblocks());
        let add = count as usize;
        self.pages
            .resize(self.pages.len() + add, [0u8; SIFT_RS_BLCKSZ]);
        self.states
            .resize(self.states.len() + add, BlockState::Unallocated);
        self.counts.unallocated += add;
        ExtentRange {
            start,
            nblocks: count,
        }
    }

    pub(super) fn record_snapshot(&mut self) {
        let snap = DiskSnapshot {
            lsn: self.current_lsn,
            pages: self.pages.clone(),
            states: self.states.clone(),
            counts: self.counts,
        };
        self.snapshots.insert(self.current_lsn, snap);
    }

    pub(super) fn snapshot_at(
        &self,
        lsn: u64,
        err_prefix: &str,
    ) -> Result<DiskSnapshot, SiftError> {
        if lsn > self.current_lsn {
            return Err(SiftError::InvalidParam {
                msg: format!("{err_prefix} {lsn} beyond current LSN {}", self.current_lsn),
            });
        }
        self.snapshots
            .range(..=lsn)
            .next_back()
            .map(|(_, s)| s.clone())
            .ok_or_else(|| SiftError::Invariant {
                msg: format!("no snapshot available at or before LSN {lsn}"),
            })
    }

    pub(super) fn check_readable(&self, blkno: BlockNo) {
        let idx = blkno.as_usize();
        if idx >= self.states.len() {
            panic!(
                "on-disk UAF: attempted to read Unallocated block {} (nblocks={})",
                blkno.as_u32(),
                self.states.len()
            );
        }
        match self.states[idx] {
            BlockState::Unallocated => {
                panic!(
                    "on-disk UAF: attempted to read Unallocated block {}",
                    blkno.as_u32()
                );
            }
            BlockState::Free => {
                panic!(
                    "on-disk UAF: attempted to read Free block {}",
                    blkno.as_u32()
                );
            }
            BlockState::AllocatedUncommitted
            | BlockState::Live { .. }
            | BlockState::Leased { .. }
            | BlockState::Quarantined { .. } => {}
        }
    }

    pub(super) fn assert_conservation(&self) {
        assert_eq!(
            self.pages.len(),
            self.states.len(),
            "block conservation violated: pages.len() != states.len()"
        );
        assert_eq!(
            self.counts.total(),
            self.states.len(),
            "block conservation violated: sum of state counts ({}) != nblocks ({})",
            self.counts.total(),
            self.states.len()
        );
    }
}
