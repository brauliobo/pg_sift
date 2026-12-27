//! Core scheduler, pacer, and host types matching `src/core/maint/{sched,pool,pacer}.h`.

use sift_shm::{BlockNumber, Oid};

pub const MAINT_SLOTS: usize = 65_536;
pub const MAX_WORKERS: usize = 256;
pub const STARVED_NAPS: u32 = 2;
pub const MAINT_DEFER_STARVE_US: i64 = 300 * 1_000_000;
pub(crate) const MAINT_BACKOFF_MAX_MS: u64 = 3_600_000;
pub(crate) const MAINT_L0_BACKOFF_MAX_MS: u64 = 30_000;
pub const MAINT_TAIL_CURSORS_CAP: usize = 64;
pub const MAINT_CLEAN_SLOTS_CAP: usize = 256;
pub const MAINT_DERIVED_INCR_BYTES: u64 = 4 * 1024 * 1024;

/// 4-tier maintenance priority matching `SiftPacerTier`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum PacerTier {
    /// Latency-critical: L0 slab flush, pend_del fold, quarantine mark.
    P0 = 0,
    /// Hot analytics: merges, rollup/scope/derived refresh.
    #[default]
    P1 = 1,
    /// Structural and cold: dead-row compaction, split/merge part, L2 compaction.
    P2 = 2,
    /// Space reclamation: tail shrink, orphan sweep, track probe.
    P3 = 3,
}

impl PacerTier {
    pub const COUNT: usize = 4;

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Maintenance worker pool partition (`SiftMaintPool`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum MaintPool {
    /// P0 latency-critical pool.
    Fast = 0,
    /// P1..P3 heavy background pool.
    #[default]
    Heavy = 1,
}

#[inline]
pub const fn pool_of_tier(tier: PacerTier) -> MaintPool {
    match tier {
        PacerTier::P0 => MaintPool::Fast,
        PacerTier::P1 | PacerTier::P2 | PacerTier::P3 => MaintPool::Heavy,
    }
}

/// Kind of maintenance request matching `SiftMaintKind`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum MaintKind {
    QuarantineMark = 0,
    #[default]
    SlabFlush = 1,
    PendDelFold = 2,
    CompactPart = 3,
    ScopeRefresh = 4,
    Bm25Merge = 5,
    SplitPart = 6,
    MergePart = 7,
    TailShrink = 8,
    TrackSeal = 9,
    DerivedRefresh = 10,
    CompactL2 = 11,
    TrackProbe = 12,
    L0Settle = 13,
}

impl MaintKind {
    /// True if requests of this kind can run per-partition in parallel when `part_id != 0`.
    #[inline]
    pub const fn is_part_parallel(self, part_id: u64) -> bool {
        part_id != 0
            && matches!(
                self,
                Self::SlabFlush | Self::PendDelFold | Self::CompactPart | Self::CompactL2
            )
    }

    /// True if this kind is an L0 drain kind (uses 30s backoff cap + watchdog hits).
    #[inline]
    pub(crate) const fn is_l0_drain(self) -> bool {
        matches!(self, Self::SlabFlush | Self::PendDelFold | Self::L0Settle)
    }
}

/// Execution phase of a claimed slot (`SiftMaintPhase`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum MaintPhase {
    #[default]
    Queued = 0,
    Scan = 1,
    Write = 2,
    Relocate = 3,
    Truncate = 4,
    WaitingPace = 5,
    Lookup = 6,
    Preagg = 7,
    MergeNeighbours = 8,
    ProjRefresh = 9,
    PackTails = 10,
    ScopeRefresh = 11,
    TrackSeal = 12,
    Plan = 13,
    Finish = 14,
    Publish = 15,
}

/// Slot lifecycle state (`SiftMaintState`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum SlotState {
    #[default]
    Free = 0,
    Queued = 1,
    Claimed = 2,
}

/// Outcome of executing one maintenance step (`SiftMaintStep`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StepOutcome {
    Done = 0,
    More = 1,
    Busy = 2,
    Deferred = 3,
    Failed = 4,
    Gone = 5,
}

/// Reason a step skipped or a queued slot is blocked (`SiftMaintSkip`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum SkipReason {
    #[default]
    None = 0,
    LockBusy = 1,
    PacerOltp = 2,
    UnsettledDv = 3,
    Error = 4,
    DbConnectBackoff = 5,
    Quarantined = 6,
    PreparedXact = 7,
    StandbyStream = 8,
    StandbyLag = 9,
    StorageBackpressure = 10,
    InsufficientRelocSpace = 11,
    SnapshotHeld = 12,
    DepQuarantined = 13,
    UnsupportedCap = 14,
    CapReached = 15,
    Paused = 16,
    BudgetExhausted = 17,
    AlreadyClean = 18,
    Debounce = 19,
    Peer = 20,
}

impl SkipReason {}

/// Maintenance activation mode (`SiftMaintMode`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub enum MaintMode {
    Off,
    #[default]
    Local,
    Dynamic,
    Launcher,
}

/// Why a worker exited before connecting to its database (`SiftMaintUnconnected`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum UnconnectedReason {
    Terminated,
    Failed,
    DbGone,
}

/// Clean-relation stamp skipping redundant rescans (`SiftMaintCleanStamp`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CleanStamp {
    pub db: Oid,
    pub spc: Oid,
    pub relnum: Oid,
    pub high_water: BlockNumber,
    pub manifest_version: u64,
    pub next_gen: u64,
    pub scope_dir_gen: u64,
    pub tier_dir_gen: u64,
    pub reusable_blocks: u64,
    pub hot_cut: i64,
    pub state_flags: u32,
    pub npartitions: u32,
    pub meta_free: u32,
    pub has_hot_parts: bool,
}
