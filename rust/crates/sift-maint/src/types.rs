//! Core scheduler, pacer, and host types matching `src/core/maint/{sched,pool,pacer}.h`.

use core::fmt;

use sift_shm::{BlockNumber, Oid};

pub const MAINT_SLOTS: usize = 65_536;
pub const COALESCE_OCCUPANCY: usize = (MAINT_SLOTS * 3) / 4; // 49,152
pub const MAINT_HEAT_SLOTS: usize = 1024;
pub const MAX_WORKERS: usize = 256;
pub const FAIR_EVERY: u32 = 16;
pub const STARVED_NAPS: u32 = 2;
pub const MAINT_LEASE_US: i64 = 30 * 1_000_000;
pub const MAINT_BUSY_US: i64 = 500_000;
pub const MAINT_DEFER_US: i64 = 5 * 1_000_000;
pub const MAINT_DEFER_STARVE_US: i64 = 300 * 1_000_000;
pub const MAINT_BACKOFF_MAX_MS: u64 = 3_600_000;
pub const MAINT_L0_BACKOFF_MAX_MS: u64 = 30_000;
pub const MAINT_L0_WATCHDOG_HITS: u8 = 16;
pub const MAINT_AGE_QUANTUM_US: i64 = 60 * 1_000_000;
pub const MAINT_AGE_STEP: u32 = 1000;
pub const MAINT_AGED_MAX: u32 = 9999;
pub const MAINT_YIELD_CHECK_US: i64 = 100_000;
pub const MAINT_REFUSED_CAP: usize = 64;
pub const MAINT_REL_HOLDS_CAP: usize = 64;
pub const MAINT_TAIL_CURSORS_CAP: usize = 64;
pub const MAINT_CLEAN_SLOTS_CAP: usize = 256;
pub const MAINT_DERIVED_INCR_BYTES: u64 = 4 * 1024 * 1024;
pub const MAINT_COMPACT_L2_REL_CAP: usize = 8;

/// `sift_preagg` / `sift_proj` in `state=building` (`SIFT_REFRESH_BUILDING_FAST`).
pub const SIFT_REFRESH_BUILDING_FAST: u8 = 0x01;
/// `sift_scope` in `state=building` (`SIFT_REFRESH_BUILDING_SCOPE`).
pub const SIFT_REFRESH_BUILDING_SCOPE: u8 = 0x02;

/// Derived refresh trigger & rebuild priority policy (`SiftRefreshPolicy` in `core/maint/refresh.h`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct RefreshPolicy {
    pub dirty: u64,
    pub trigger: f64,
    pub delay_ms: i32,
    pub base: Oid,
    /// Bitmask of `SIFT_REFRESH_BUILDING_*`.
    pub flags: u8,
}

impl RefreshPolicy {
    /// Merge two policies for the same derived index (`sift_maint_refresh_merge`).
    /// The earlier finite trigger wins; building flags are unioned.
    pub fn merge(prev: Self, mut next: Self) -> Self {
        next.dirty = next.dirty.saturating_add(prev.dirty);
        next.flags |= prev.flags;
        if next.base == 0 {
            next.base = prev.base;
        }
        if prev.trigger > 0.0 && (next.trigger <= 0.0 || prev.trigger < next.trigger) {
            next.trigger = prev.trigger;
        }
        if prev.delay_ms > 0 && (next.delay_ms == 0 || prev.delay_ms < next.delay_ms) {
            next.delay_ms = prev.delay_ms;
        }
        next
    }

    #[inline]
    pub fn is_ready(self) -> bool {
        self.trigger > 0.0 && (self.dirty as f64) >= self.trigger
    }
}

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

    #[inline]
    pub const fn is_cold(self) -> bool {
        matches!(self, Self::P2 | Self::P3)
    }

    #[inline]
    pub const fn from_index(i: usize) -> Option<Self> {
        match i {
            0 => Some(Self::P0),
            1 => Some(Self::P1),
            2 => Some(Self::P2),
            3 => Some(Self::P3),
            _ => None,
        }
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

/// Reserved fast-pool slots when `>= 2` total maintenance workers are configured.
#[inline]
pub const fn fast_reserve(limit: usize) -> usize {
    if limit >= 2 {
        let third = limit / 3;
        if third > 1 { third } else { 1 }
    } else {
        0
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
    pub const fn is_l0_drain(self) -> bool {
        matches!(self, Self::SlabFlush | Self::PendDelFold | Self::L0Settle)
    }

    /// Canonical SQL display name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::QuarantineMark => "quarantine_mark",
            Self::SlabFlush => "slab_flush",
            Self::PendDelFold => "pend_del_fold",
            Self::CompactPart => "compact_part",
            Self::ScopeRefresh => "scope_refresh",
            Self::Bm25Merge => "bm25_merge",
            Self::SplitPart => "split_part",
            Self::MergePart => "merge_part",
            Self::TailShrink => "tail_shrink",
            Self::TrackSeal => "track_seal",
            Self::DerivedRefresh => "derived_refresh",
            Self::CompactL2 => "compact_l2",
            Self::TrackProbe => "track_probe",
            Self::L0Settle => "l0_settle",
        }
    }
}

/// Default priority tier for each [`MaintKind`].
#[inline]
pub const fn kind_default_tier(kind: MaintKind) -> PacerTier {
    match kind {
        MaintKind::QuarantineMark
        | MaintKind::SlabFlush
        | MaintKind::PendDelFold
        | MaintKind::L0Settle => PacerTier::P0,
        MaintKind::Bm25Merge
        | MaintKind::ScopeRefresh
        | MaintKind::TrackSeal
        | MaintKind::DerivedRefresh => PacerTier::P1,
        MaintKind::CompactPart
        | MaintKind::SplitPart
        | MaintKind::MergePart
        | MaintKind::CompactL2 => PacerTier::P2,
        MaintKind::TailShrink | MaintKind::TrackProbe => PacerTier::P3,
    }
}

/// Base score range for `(tier, urgency)` matching `sift_maint_score`:
/// - P0: `10000..=29999` (quarantine mark `20000+`)
/// - P1: `1000..=9999`
/// - P2: `200..=999`
/// - P3: `50..=199`
#[inline]
pub const fn score_for_tier(tier: PacerTier, urgency: u32) -> u32 {
    let (lo, hi): (u32, u32) = match tier {
        PacerTier::P0 => (10_000, 29_999),
        PacerTier::P1 => (1_000, 9_999),
        PacerTier::P2 => (200, 999),
        PacerTier::P3 => (50, 199),
    };
    let s = lo.saturating_add(urgency);
    if s > hi { hi } else { s }
}

/// Score for a request accounting for `QuarantineMark`'s 20000+ priority floor.
#[inline]
pub const fn request_score(kind: MaintKind, tier: PacerTier, urgency: u32, heat: u32) -> u32 {
    let capped_heat = if heat > 5_000 { 5_000 } else { heat };
    let extra = if matches!(kind, MaintKind::QuarantineMark) {
        10_000u32.saturating_add(urgency)
    } else if matches!(tier, PacerTier::P1) {
        urgency.saturating_add(capped_heat)
    } else {
        urgency
    };
    score_for_tier(tier, extra)
}

/// Age-boosted score preventing indefinite deferral of non-P0 work.
#[inline]
pub const fn aged_score(score: u32, tier: PacerTier, enqueued_at: i64, now_us: i64) -> u32 {
    if matches!(tier, PacerTier::P0) || now_us <= enqueued_at {
        return score;
    }
    let quanta = ((now_us - enqueued_at) / MAINT_AGE_QUANTUM_US) as u32;
    let boosted = score.saturating_add(quanta.saturating_mul(MAINT_AGE_STEP));
    if boosted > MAINT_AGED_MAX {
        MAINT_AGED_MAX
    } else {
        boosted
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

/// Result of enqueuing a request (`SiftMaintEnq`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum EnqResult {
    Queued,
    Coalesced,
    Upgraded,
    Evicted,
    Full,
    Unavailable,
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

impl SkipReason {
    /// True for transient skips that defer rather than incrementing permanent failure backoff.
    #[inline]
    pub const fn is_transient(self) -> bool {
        matches!(
            self,
            Self::LockBusy
                | Self::PacerOltp
                | Self::UnsettledDv
                | Self::PreparedXact
                | Self::StandbyStream
                | Self::StandbyLag
                | Self::StorageBackpressure
                | Self::InsufficientRelocSpace
                | Self::SnapshotHeld
                | Self::DepQuarantined
                | Self::UnsupportedCap
                | Self::CapReached
                | Self::Paused
                | Self::BudgetExhausted
        )
    }
}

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

/// Result of kicking/activating background workers (`SiftMaintKick`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum KickResult {
    None,
    Woke,
    Spawned,
    NoSlot,
    Deferred,
}

/// Incoming maintenance request (`SiftMaintReq`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MaintReq {
    pub db: Oid,
    pub rel: Oid,
    pub kind: MaintKind,
    /// `None` uses `kind_default_tier(kind)`.
    pub tier: Option<PacerTier>,
    pub urgency: u32,
    pub part_id: u64,
    pub wake_backoff: bool,
    pub not_before: i64,
    pub prepared_xid: u32,
    pub horizon: u64,
    /// Optional base relation OID for `DerivedRefresh` settling dependency.
    pub base_rel: Oid,
    /// Optional `SIFT_REFRESH_BUILDING_*` flags for `DerivedRefresh` scheduling priority.
    pub refresh_flags: u8,
}

impl MaintReq {
    pub fn new(db: Oid, rel: Oid, kind: MaintKind) -> Self {
        Self {
            db,
            rel,
            kind,
            ..Self::default()
        }
    }

    /// Build a `DerivedRefresh` wake request matching `sift_f2_queue_refresh_wake`.
    pub fn derived_refresh_wake(db: Oid, rel: Oid, base_rel: Oid, refresh_flags: u8) -> Self {
        Self {
            db,
            rel,
            kind: MaintKind::DerivedRefresh,
            urgency: 1_000,
            wake_backoff: true,
            base_rel,
            refresh_flags,
            ..Self::default()
        }
    }

    #[inline]
    pub fn with_refresh_flags(mut self, flags: u8) -> Self {
        self.refresh_flags = flags;
        self
    }

    #[inline]
    pub fn effective_tier(&self) -> PacerTier {
        self.tier.unwrap_or_else(|| kind_default_tier(self.kind))
    }

    #[inline]
    pub fn effective_part_id(&self) -> u64 {
        if self.kind.is_part_parallel(self.part_id) {
            self.part_id
        } else {
            0
        }
    }
}

/// Continuation cursor carried across multi-step quanta (`SiftMaintCursor`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MaintCursor {
    pub key_lo: [u8; 32],
    pub active: bool,
    pub rewind: bool,
    pub compact: u8,
    pub compact_part: u64,
}

impl MaintCursor {
    /// Preserve `rewind` when a rerun request coalesces into an active compact/tail-shrink cycle.
    pub fn coalesce(&mut self, kind: MaintKind, part_id: u64) {
        if self.compact != 0 || (kind == MaintKind::TailShrink && self.active) {
            self.rewind |= part_id == 0;
        } else {
            *self = Self::default();
        }
    }

    /// True if another tail-shrink cycle must run after the current one ends.
    pub fn tail_cycle_more(&mut self) -> bool {
        let more = self.active || self.rewind;
        if !self.active {
            self.rewind = false;
        }
        more
    }
}

/// Resumption cursor for interrupted tail shrink (`SiftTailCursor`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TailCursor {
    pub key: [u8; 32],
    pub cycle_hw: BlockNumber,
    pub stalls: u16,
    pub progress: bool,
}

impl TailCursor {
    #[inline]
    pub const fn is_running(&self) -> bool {
        self.key[0] != 0 || self.progress || self.stalls > 0
    }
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

/// Live progress telemetry reported by a running step (`SiftMaintLive`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MaintLive {
    pub wal_bytes: u64,
    pub object_bytes: u64,
    pub done: u64,
    pub total: u64,
    pub bytes_written: u64,
    pub pool: MaintPool,
    pub aux_workers: u32,
}

/// Claim handle returned to a worker by [`crate::MaintScheduler::claim`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MaintClaim {
    pub slot: usize,
    pub claim_gen: u32,
    pub db: Oid,
    pub rel: Oid,
    pub kind: MaintKind,
    pub tier: PacerTier,
    pub part_id: u64,
    pub score: u32,
    pub failures: u32,
    pub crashes: u32,
    pub enqueued_at: i64,
    pub prepared_xid: u32,
    pub cursor: MaintCursor,
    pub prior_done: u64,
    pub prior_total: u64,
    pub prior_bytes_written: u64,
    pub quanta: u8,
    pub first_due: i64,
    pub refresh_flags: u8,
}

/// Per-key lifecycle tally (`SiftMaintTally`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MaintTally {
    pub wal_bytes: u64,
    pub claims: u32,
    /// Indexed by `StepOutcome as usize` (`0..6`), plus index `6` for reaped claims.
    pub outcomes: [u32; 7],
    pub coalesced: u32,
    pub reruns: u32,
    pub last_outcome: Option<u8>,
}

impl MaintTally {
    pub const REAPED_IDX: usize = 6;

    pub fn record_outcome(&mut self, idx: usize, wal_bytes: u64) {
        self.wal_bytes = self.wal_bytes.saturating_add(wal_bytes);
        if let Some(c) = self.outcomes.get_mut(idx) {
            *c = c.saturating_add(1);
        }
        self.last_outcome = Some(idx as u8);
    }
}

/// Global scheduler statistics (`SiftMaintStats`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MaintStats {
    pub enqueued: u64,
    pub coalesced: u64,
    pub upgraded: u64,
    pub evicted: u64,
    pub overflowed: u64,
    pub claimed: u64,
    pub completed: u64,
    pub reclaimed: u64,
    pub spawned: u64,
    pub spawn_failed: u64,
    pub lease_lapsed: u64,
}

/// Worker reservation state (`SiftMaintWorkerSlot`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WorkerSlot {
    /// 0 = free, 1 = starting (lease active), 2 = running.
    pub state: u8,
    pub pool: MaintPool,
    pub worker_gen: u16,
    pub pid: i32,
    pub procno: i32,
    pub db: Oid,
    pub lease_until: i64,
}

/// Reservation ticket passed to a newly spawned background worker (`SiftMaintTicket`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WorkerTicket {
    pub worker: usize,
    pub worker_gen: u16,
    pub pool: MaintPool,
}

/// Per-database backoff / hold / rescan state (`SiftMaintDbState`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DbState {
    pub db: Oid,
    pub backoff_us: u32,
    pub until: i64,
    pub holds: u32,
    pub rescan_needed: bool,
    pub tail_deferred: bool,
}

impl DbState {
    #[inline]
    pub const fn blocks(&self, now_us: i64) -> bool {
        self.holds > 0 || self.until > now_us
    }
}

/// Foreground VACUUM pause hold on one relation (`SiftMaintRelHold`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RelHold {
    pub db: Oid,
    pub rel: Oid,
    pub pid: i32,
    pub procno: i32,
    pub count: u32,
}

/// Host callbacks required by [`crate::MaintScheduler`] (abstracting PG BGW/latches/pacer).
pub trait MaintHost: fmt::Debug {
    fn now_us(&self) -> i64;
    fn self_pid(&self) -> i32;
    fn pid_alive(&self, pid: i32) -> bool;
    fn spawn_worker(&self, db: Oid, ticket: WorkerTicket) -> bool;
    fn wake(&self, _procno: i32) {}
    fn defer_cold(&self, _db: Oid) -> bool {
        false
    }
    fn note_starved(&self, _tier: PacerTier, _db: Oid, _now_us: i64) {}
    fn clear_starved(&self, _tier: PacerTier, _db: Oid, _now_us: i64) {}
    fn should_yield(&self, _tier: PacerTier, _now_us: i64) -> bool {
        false
    }
    fn pace(&self, _tier: PacerTier) {}
    fn effective_max(&self, configured_max: usize) -> usize {
        configured_max
    }
    fn other_workers(&self) -> usize {
        0
    }
}
