//! What callers ask of the maintenance queue, what a worker gets back, and the priority of each kind of job.

use crate::maint_shm_types::CMaintStats;
use crate::sched_abi_types::CMaintLive;
use crate::shm_defer::{
    SIFT_MAINT_AGE_QUANTUM_US, SIFT_MAINT_AGE_STEP, SIFT_MAINT_AGED_MAX, SIFT_MAINT_BACKOFF_MAX_MS,
    SIFT_MAINT_L0_BACKOFF_MAX_MS, is_l0_drain,
};
use crate::types::PacerTier;
use core::ffi::CStr;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_host::pg_consts::{SIFT_MAINT_TIER_DEFAULT, SIFT_MK_DERIVED_REFRESH, SIFT_MK_N};

pub const TIER_P0: u32 = PacerTier::P0 as u32;
pub const TIER_P1: u32 = PacerTier::P1 as u32;
pub const TIER_P2: u32 = PacerTier::P2 as u32;
pub const TIER_P3: u32 = PacerTier::P3 as u32;
pub const REFRESH_BUILDING_FAST: u8 = 0x01;
pub const REFRESH_BUILDING_SCOPE: u8 = 0x02;
/// Outcomes of a step, and the reaping of a worker that died.
pub const OUTCOMES: usize = 7;
pub const OUTCOME_REAPED: u32 = 6;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRefreshPolicy {
    pub dirty: u64,
    pub trigger: f64,
    pub delay_ms: i32,
    pub base: u32,
    pub flags: u8,
    pub _pad: [u8; 7],
}

impl CRefreshPolicy {
    #[must_use]
    pub fn merge(self, mut next: Self) -> Self {
        next.dirty = next.dirty.wrapping_add(self.dirty);
        next.flags |= self.flags;
        if next.base == 0 {
            next.base = self.base;
        }
        if self.trigger > 0.0 && self.trigger < next.trigger {
            next.trigger = self.trigger;
        }
        if next.delay_ms == 0 && next.trigger == 0.0 && self.delay_ms > 0 {
            next.delay_ms = self.delay_ms;
        }
        next
    }

    pub fn is_ready(self) -> bool {
        (self.dirty as f64) >= self.trigger
    }

    /// When a refresh that is not ready may run, 0 for at once.
    pub fn debounce(self, now: i64) -> i64 {
        if self.is_ready() || self.delay_ms == 0 { 0 } else { now.wrapping_add(i64::from(self.delay_ms) * 1000) }
    }
}

/// The key of the partition a job works on, or the policy of a refresh in the same bytes.
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CMaintPartKey8 {
    pub raw: [u8; SIFT_BOUND_BYTES],
}

impl Default for CMaintPartKey8 {
    fn default() -> Self {
        Self { raw: [0; SIFT_BOUND_BYTES] }
    }
}

impl CMaintPartKey8 {
    fn part<const N: usize>(&self, at: usize) -> [u8; N] {
        core::array::from_fn(|i| self.raw[at + i])
    }

    #[inline]
    pub fn refresh(&self) -> CRefreshPolicy {
        CRefreshPolicy {
            dirty: u64::from_ne_bytes(self.part(0)),
            trigger: f64::from_ne_bytes(self.part(8)),
            delay_ms: i32::from_ne_bytes(self.part(16)),
            base: u32::from_ne_bytes(self.part(20)),
            flags: self.raw[24],
            _pad: [0; 7],
        }
    }

    #[inline]
    pub fn set_refresh(&mut self, r: CRefreshPolicy) {
        self.raw[0..8].copy_from_slice(&r.dirty.to_ne_bytes());
        self.raw[8..16].copy_from_slice(&r.trigger.to_ne_bytes());
        self.raw[16..20].copy_from_slice(&r.delay_ms.to_ne_bytes());
        self.raw[20..24].copy_from_slice(&r.base.to_ne_bytes());
        self.raw[24] = r.flags;
        self.raw[25..32].fill(0);
    }
}

/// Where a job that works in steps goes on.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintCursor {
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub retry: u32,
    pub active: bool,
    pub rewind: bool,
    pub compact: u8,
    pub _pad: u8,
    pub compact_part: u64,
}

impl Default for CMaintCursor {
    fn default() -> Self {
        Self {
            key_lo: [0; SIFT_BOUND_BYTES],
            retry: 0,
            active: false,
            rewind: false,
            compact: 0,
            _pad: 0,
            compact_part: 0,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintReq {
    pub db: u32,
    pub rel: u32,
    pub kind: u32,
    pub tier: i32,
    pub urgency: u32,
    pub _pad0: u32,
    pub part_id: u64,
    pub wake_backoff: bool,
    pub _pad1: [u8; 7],
    pub not_before: i64,
    pub prepared_xid: u32,
    pub _pad2: u32,
    pub horizon: u64,
    pub part_key: CMaintPartKey8,
}
const _: () = assert!(size_of::<CMaintReq>() == 104);

impl CMaintReq {
    pub fn tier(&self) -> u32 {
        if self.tier == SIFT_MAINT_TIER_DEFAULT { kind_tier(self.kind) } else { self.tier as u32 }
    }

    /// The same request for the whole relation.
    #[must_use]
    pub fn whole(&self) -> Self {
        Self { db: self.db, rel: self.rel, kind: self.kind, prepared_xid: self.prepared_xid, ..Self::default() }
    }

    /// The priority of the request, `heat` being how often its relation was read.
    pub fn score(&self, tier: u32, heat: u32) -> u32 {
        let mut urgency = self.urgency.wrapping_add(job(self.kind).map_or(0, |k| k.urgency));
        if self.kind == SIFT_MK_DERIVED_REFRESH {
            urgency = if self.part_key.refresh().is_ready() { 1000 } else { urgency.max(1) };
        }
        if tier == TIER_P1 {
            let doublings = 31u32.wrapping_sub(heat.wrapping_add(1).leading_zeros());
            urgency = urgency.wrapping_add(1).wrapping_mul(2u32.wrapping_add(doublings)).wrapping_sub(1);
        }
        score(tier, urgency)
    }

    /// Adds what `other` asks for the same work.
    pub fn merge(&mut self, other: &Self) {
        let tier = self.tier().min(other.tier());
        self.wake_backoff |= other.wake_backoff;
        if other.kind == SIFT_MK_DERIVED_REFRESH {
            self.part_key.set_refresh(self.part_key.refresh().merge(other.part_key.refresh()));
        }
        self.urgency = self.urgency.max(other.urgency);
        self.horizon = self.horizon.max(other.horizon);
        self.tier = tier as i32;
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintClaim {
    pub slot: i32,
    pub generation: u32,
    pub db: u32,
    pub rel: u32,
    pub kind: u32,
    pub tier: u32,
    pub part_id: u64,
    pub score: u32,
    pub failures: u32,
    pub enqueued_at: i64,
    pub prepared_xid: u32,
    pub _pad0: u32,
    pub cursor: CMaintCursor,
    pub part_key: CMaintPartKey8,
    pub prior_done: u64,
    pub prior_total: u64,
    pub prior_bytes_written: u64,
    pub quanta: u8,
    pub _pad1: [u8; 7],
    pub first_due: i64,
}
const _: () = assert!(size_of::<CMaintClaim>() == 192);

#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintTally {
    pub wal_bytes: u64,
    pub claims: u32,
    pub outcome: [u32; OUTCOMES],
    pub coalesced: u32,
    pub reruns: u32,
    pub last: u8,
}

/// One line of the queue as the views show it.
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintRow {
    pub pid: i32,
    pub db: u32,
    pub rel: u32,
    pub part_id: u64,
    pub kind: u32,
    pub tier: u32,
    pub priority: u32,
    pub phase: u32,
    pub done: u64,
    pub total: u64,
    pub bytes_written: u64,
    pub live: CMaintLive,
    pub started_at: i64,
    pub not_before: i64,
    pub queued: bool,
    pub last_skip: u32,
    pub last_sqlstate: u32,
    pub blocker: u32,
    pub blocked_until: i64,
    pub first_due: i64,
    pub tally: CMaintTally,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintStatus {
    pub workers_active: u32,
    pub workers_max: u32,
    pub queued: [u32; PacerTier::COUNT],
    pub claimed: u32,
    pub _pad: u32,
    pub stats: CMaintStats,
}
const _: () = assert!(size_of::<CMaintStatus>() == 120);

struct JobKind {
    name: &'static CStr,
    tier: u32,
    urgency: u32,
}

const fn kind(name: &'static CStr, tier: u32) -> JobKind {
    JobKind { name, tier, urgency: 0 }
}

const JOB_KINDS: [JobKind; SIFT_MK_N as usize] = [
    JobKind { name: c"quarantine", tier: TIER_P0, urgency: 19_999 },
    kind(c"slab_flush", TIER_P0),
    kind(c"pend_del", TIER_P0),
    kind(c"compact_l1", TIER_P1),
    kind(c"scope_refresh", TIER_P2),
    kind(c"bm25_merge", TIER_P1),
    kind(c"split", TIER_P2),
    kind(c"merge", TIER_P2),
    kind(c"tail_shrink", TIER_P3),
    kind(c"track_seal", TIER_P0),
    kind(c"derived_refresh", TIER_P2),
    kind(c"compact_l2", TIER_P2),
    kind(c"track_probe", TIER_P2),
    kind(c"l0_settle", TIER_P2),
];

const PHASE_NAMES: [&CStr; 16] = [
    c"queued",
    c"scan",
    c"compact_write",
    c"relocate",
    c"truncate",
    c"waiting_pace",
    c"lookup",
    c"preagg",
    c"merge_neighbours",
    c"proj_refresh",
    c"pack_tails",
    c"scope_refresh",
    c"track_seal",
    c"plan",
    c"finish",
    c"publish",
];

fn job(kind: u32) -> Option<&'static JobKind> {
    JOB_KINDS.get(kind as usize)
}

fn kind_tier(kind: u32) -> u32 {
    job(kind).map_or(TIER_P2, |k| k.tier)
}

/// The lowest score of each tier, and how much urgency can add.
const TIER_RANGE: [(u32, u32); PacerTier::COUNT] = [(10_000, 20_000), (1000, 9000), (200, 800), (50, 150)];

pub fn score(tier: u32, urgency: u32) -> u32 {
    let (floor, width) = TIER_RANGE[(tier as usize).min(PacerTier::COUNT - 1)];
    floor + urgency.min(width - 1)
}

pub fn job_name(kind: u32) -> &'static CStr {
    job(kind).map_or(c"unknown", |k| k.name)
}

pub fn phase_name(phase: u32) -> &'static CStr {
    PHASE_NAMES.get(phase as usize).copied().unwrap_or(c"unknown")
}

/// The kind with this name, or `SIFT_MK_N`.
pub fn kind_of_name(name: &CStr) -> u32 {
    JOB_KINDS.iter().position(|k| k.name == name).map_or(SIFT_MK_N, |i| i as u32)
}

/// The score a request has after waiting since `enqueued_at`.
pub fn aged_score(score: u32, tier: u32, enqueued_at: i64, now: i64) -> u32 {
    if tier == TIER_P0 || now <= enqueued_at {
        return score;
    }
    let quanta = (now.wrapping_sub(enqueued_at) as u64) / SIFT_MAINT_AGE_QUANTUM_US;
    let boosted = u64::from(score).saturating_add(quanta.saturating_mul(SIFT_MAINT_AGE_STEP)).min(SIFT_MAINT_AGED_MAX);
    score.max(boosted as u32)
}

/// How long a job waits after its `failures`-th failure in a row.
pub fn retry_backoff_us(kind: u32, failures: u32, naptime_ms: u32) -> i64 {
    let cap = if is_l0_drain(kind) { SIFT_MAINT_L0_BACKOFF_MAX_MS } else { SIFT_MAINT_BACKOFF_MAX_MS };
    let ms = (u64::from(naptime_ms.max(1)) << failures.min(24)).min(cap);
    (ms as i64) * 1000
}
