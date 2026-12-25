//! C-ABI mirrors and full-view descriptor for `SiftMaintShmem` (`src/core/maint/sched.h`).

pub(crate) use crate::core_runtime::maint_pick::sift_maint_runnable;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

pub(crate) use crate::core_runtime::maint_sched::{
    CMaintDbDir, CMaintDbState, CMaintLive, CMaintRelHold, CMaintSlot, CMaintWorkerSlot,
    SIFT_BOUND_BYTES, SIFT_MAINT_DB_DIR_CAP, SIFT_MAINT_DB_DIR_HASH, SIFT_MAINT_DB_DIR_WORDS,
    SIFT_MAINT_DBSTATE, SIFT_MAINT_DBSTATE_HASH, SIFT_MAINT_REL_BUCKETS, SIFT_MAINT_REL_HOLDS,
    SIFT_REFRESH_BUILDING_FAST, SIFT_REFRESH_BUILDING_SCOPE,
};
use sift_maint::types::{MAINT_SLOTS, MAX_WORKERS, PacerTier};

pub const SIFT_MAINT_DEFER_DBS_MAX: usize = 64;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintDeferDbs {
    pub db: [u32; SIFT_MAINT_DEFER_DBS_MAX],
    pub n: i32,
    pub overflow: bool,
    pub cold_exhausted: bool,
    pub _pad0: [u8; 2],
    pub overflow_probes: u32,
    pub overflow_bloom: [u64; 8],
    pub skip: u32,
    pub _pad1: u32,
    pub ready_by: i64,
}

impl Default for CMaintDeferDbs {
    fn default() -> Self {
        Self {
            db: [0; SIFT_MAINT_DEFER_DBS_MAX],
            n: 0,
            overflow: false,
            cold_exhausted: false,
            _pad0: [0; 2],
            overflow_probes: 0,
            overflow_bloom: [0; 8],
            skip: 0,
            _pad1: 0,
            ready_by: 0,
        }
    }
}

pub const SIFT_MAINT_HASH_SIZE: usize = 2 * MAINT_SLOTS;
pub const SIFT_MAINT_FREE_WORDS: usize = MAINT_SLOTS / 64;
pub const SIFT_MAINT_COALESCE_OCCUPANCY: u32 = (MAINT_SLOTS as u32 * 3) / 4;
pub const SIFT_MAINT_COALESCED_SHARDS: usize = 8;
pub const SIFT_MAINT_REFUSED: usize = 64;
pub const SIFT_MAINT_RECENT: usize = 4096;
pub const SIFT_MAINT_JOB_ERRS: usize = 128;
pub const SIFT_MAINT_ERR_DETAIL_LEN: usize = 152;
pub const SIFT_MAINT_OUTCOMES: usize = 7;
pub const SIFT_MAINT_FAIR_EVERY: u32 = 16;
pub const SIFT_MAINT_LEASE_US: i64 = 30 * 1_000_000;
pub const SIFT_MAINT_BUSY_US: i64 = 500_000;
pub const SIFT_MAINT_DEFER_US: i64 = 5 * 1_000_000;
pub const SIFT_MAINT_DEFER_STARVE_US: i64 = 300 * 1_000_000;
pub const SIFT_MAINT_CONNECT_BACKOFF_US: u32 = 2 * 1_000_000;
pub const SIFT_MAINT_CONNECT_BACKOFF_MAX_US: u32 = 60 * 1_000_000;
pub const SIFT_MAINT_L0_WATCHDOG_HITS: u8 = 16;
pub const SIFT_MAINT_COMPACT_L2_REL_CAP: u32 = 8;
pub const SIFT_MAINT_DERIVED_INCR_BYTES: u64 = 4 * 1024 * 1024;
pub const SIFT_MAINT_SNAP_TRIES: usize = 8;
pub const SIFT_MAINT_TIER_DEFAULT: i32 = -1;
pub const SIFT_MAINT_AGE_QUANTUM_US: u64 = 60 * 1_000_000;
pub const SIFT_MAINT_AGE_STEP: u64 = 1000;
pub const SIFT_MAINT_AGED_MAX: u64 = 9999;
pub const SIFT_MAINT_BACKOFF_MAX_MS: u64 = 3_600_000;
pub const SIFT_MAINT_L0_BACKOFF_MAX_MS: u64 = 30_000;

pub const SIFT_MK_QUARANTINE_MARK: u32 = 0;
pub const SIFT_MK_SLAB_FLUSH: u32 = 1;
pub const SIFT_MK_PEND_DEL_FOLD: u32 = 2;
pub const SIFT_MK_COMPACT_PART: u32 = 3;
pub const SIFT_MK_SCOPE_REFRESH: u32 = 4;
pub const SIFT_MK_BM25_MERGE: u32 = 5;
pub const SIFT_MK_SPLIT_PART: u32 = 6;
pub const SIFT_MK_MERGE_PART: u32 = 7;
pub const SIFT_MK_TAIL_SHRINK: u32 = 8;
pub const SIFT_MK_TRACK_SEAL: u32 = 9;
pub const SIFT_MK_DERIVED_REFRESH: u32 = 10;
pub const SIFT_MK_COMPACT_L2: u32 = 11;
pub const SIFT_MK_TRACK_PROBE: u32 = 12;
pub const SIFT_MK_L0_SETTLE: u32 = 13;
pub const SIFT_MK_N: u32 = 14;

pub const SIFT_SLOT_FREE: u8 = 0;
pub const SIFT_SLOT_QUEUED: u8 = 1;
pub const SIFT_SLOT_CLAIMED: u8 = 2;

pub const SIFT_TIER_P0: u32 = 0;
pub const SIFT_TIER_P1: u32 = 1;
pub const SIFT_TIER_P2: u32 = 2;
pub const SIFT_TIER_P3: u32 = 3;

pub const SIFT_PHASE_QUEUED: u8 = 0;
pub const SIFT_PHASE_SCAN: u8 = 1;
pub const SIFT_PHASE_TRUNCATE: u8 = 4;
pub const SIFT_PHASE_SCOPE_REFRESH: u8 = 11;

pub const SIFT_ENQ_QUEUED: u32 = 0;
pub const SIFT_ENQ_COALESCED: u32 = 1;
pub const SIFT_ENQ_UPGRADED: u32 = 2;
pub const SIFT_ENQ_EVICTED: u32 = 3;
pub const SIFT_ENQ_FULL: u32 = 4;
pub const SIFT_ENQ_UNAVAILABLE: u32 = 5;

pub const SIFT_MSTEP_DONE: u32 = 0;
pub const SIFT_MSTEP_MORE: u32 = 1;
pub const SIFT_MSTEP_BUSY: u32 = 2;
pub const SIFT_MSTEP_DEFERRED: u32 = 3;
pub const SIFT_MSTEP_FAILED: u32 = 4;
pub const SIFT_MSTEP_GONE: u32 = 5;

pub const SIFT_SKIP_NONE: u32 = 0;
pub const SIFT_SKIP_LOCK_BUSY: u32 = 1;
pub const SIFT_SKIP_PACER_OLTP: u32 = 2;
pub const SIFT_SKIP_UNSETTLED_DV: u32 = 3;
pub const SIFT_SKIP_ERROR: u32 = 4;
pub const SIFT_SKIP_DB_CONNECT_BACKOFF: u32 = 5;
pub const SIFT_SKIP_QUARANTINED: u32 = 6;
pub const SIFT_SKIP_PREPARED_XACT: u32 = 7;
pub const SIFT_SKIP_STANDBY_STREAM: u32 = 8;
pub const SIFT_SKIP_STANDBY_LAG: u32 = 9;
pub const SIFT_SKIP_STORAGE_BACKPRESSURE: u32 = 10;
pub const SIFT_SKIP_INSUFFICIENT_RELOC_SPACE: u32 = 11;
pub const SIFT_SKIP_SNAPSHOT_HELD: u32 = 12;
pub const SIFT_SKIP_DEP_QUARANTINED: u32 = 13;
pub const SIFT_SKIP_UNSUPPORTED_CAP: u32 = 14;
pub const SIFT_SKIP_CAP_REACHED: u32 = 15;
pub const SIFT_SKIP_PAUSED: u32 = 16;
pub const SIFT_SKIP_BUDGET_EXHAUSTED: u32 = 17;
pub const SIFT_SKIP_ALREADY_CLEAN: u32 = 18;
pub const SIFT_SKIP_DEBOUNCE: u32 = 19;
pub const SIFT_SKIP_PEER: u32 = 20;
pub const SIFT_SKIP_N: u32 = 21;

pub const SIFT_MAINT_MODE_OFF: u32 = 0;
pub const SIFT_MAINT_MODE_LOCAL: u32 = 1;
pub const SIFT_MAINT_MODE_DYNAMIC: u32 = 2;
pub const SIFT_MAINT_MODE_LAUNCHER: u32 = 3;

pub const SIFT_KICK_NONE: u32 = 0;
pub const SIFT_KICK_WOKE: u32 = 1;
pub const SIFT_KICK_SPAWNED: u32 = 2;
pub const SIFT_KICK_NOSLOT: u32 = 3;
pub const SIFT_KICK_DEFERRED: u32 = 4;

pub const SIFT_MPOOL_FAST: u8 = 0;
pub const SIFT_MPOOL_HEAVY: u8 = 1;

pub const PICK_BEST: u32 = 0;
pub const PICK_FAIR: u32 = 1;
pub const PICK_UNSERVED: u32 = 2;
pub const PICK_STARVED: u32 = 3;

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

const _: () = assert!(size_of::<CRefreshPolicy>() == 32);

#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CMaintPartKey8 {
    pub raw: [u8; SIFT_BOUND_BYTES],
}

impl Default for CMaintPartKey8 {
    fn default() -> Self {
        Self {
            raw: [0; SIFT_BOUND_BYTES],
        }
    }
}

impl CMaintPartKey8 {
    #[inline]
    pub fn refresh(&self) -> CRefreshPolicy {
        // SAFETY: `CMaintPartKey8` is 8-byte aligned and 40 >= 32 bytes; `CRefreshPolicy` is POD.
        unsafe { core::ptr::read(self.raw.as_ptr().cast::<CRefreshPolicy>()) }
    }

    #[inline]
    pub fn set_refresh(&mut self, r: CRefreshPolicy) {
        // SAFETY: `CMaintPartKey8` is 8-byte aligned and 40 >= 32 bytes.
        unsafe { core::ptr::write(self.raw.as_mut_ptr().cast::<CRefreshPolicy>(), r) }
    }
}

const _: () = assert!(size_of::<CMaintPartKey8>() == 40);

#[inline]
pub fn refresh_merge(prev: CRefreshPolicy, mut next: CRefreshPolicy) -> CRefreshPolicy {
    next.dirty = next.dirty.wrapping_add(prev.dirty);
    next.flags |= prev.flags;
    if next.base == 0 {
        next.base = prev.base;
    }
    if prev.trigger > 0.0 && prev.trigger < next.trigger {
        next.trigger = prev.trigger;
    }
    if next.delay_ms == 0 && next.trigger == 0.0 && prev.delay_ms > 0 {
        next.delay_ms = prev.delay_ms;
    }
    next
}

#[inline]
pub fn refresh_claimed(mut p: CRefreshPolicy) -> CRefreshPolicy {
    p.dirty = 0;
    p.trigger = f64::MAX;
    p
}

#[inline]
pub fn refresh_ready(p: CRefreshPolicy) -> bool {
    (p.dirty as f64) >= p.trigger
}

#[inline]
pub fn refresh_debounce(p: CRefreshPolicy, now: i64) -> i64 {
    if refresh_ready(p) || p.delay_ms == 0 {
        0
    } else {
        now.wrapping_add(i64::from(p.delay_ms) * 1000)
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
const _: () = assert!(offset_of!(CMaintReq, part_key) == 64);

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

const _: () = assert!(size_of::<CMaintCursor>() == 56);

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
const _: () = assert!(offset_of!(CMaintClaim, cursor) == 56);
const _: () = assert!(offset_of!(CMaintClaim, first_due) == 184);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintTally {
    pub wal_bytes: u64,
    pub claims: u32,
    pub outcome: [u32; SIFT_MAINT_OUTCOMES],
    pub coalesced: u32,
    pub reruns: u32,
    pub last: u8,
    pub _pad: [u8; 7],
}

const _: () = assert!(size_of::<CMaintTally>() == 56);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintRecent {
    pub db: u32,
    pub rel: u32,
    pub at: i64,
    pub kind: u32,
    pub skip: u32,
}

const _: () = assert!(size_of::<CMaintRecent>() == 24);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintTicket {
    pub worker: i32,
    pub generation: u16,
    pub pool: u8,
    pub session_launched: u8,
}

const _: () = assert!(size_of::<CMaintTicket>() == 8);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintRefused {
    pub db: u32,
    pub rel: u32,
    pub kind: u8,
    pub tier: u8,
    pub pad: u16,
    pub score: u32,
    pub part_id: u64,
    pub refused_at: i64,
    pub req_seq: u64,
    pub prepared_xid: u32,
    pub _pad0: u32,
    pub part_key: CMaintPartKey8,
}

const _: () = assert!(size_of::<CMaintRefused>() == 88);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintStats {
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

const _: () = assert!(size_of::<CMaintStats>() == 88);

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

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintJobErr {
    pub db: u32,
    pub rel: u32,
    pub kind: u8,
    pub pad: [u8; 3],
    pub sqlstate: u32,
    pub detail: [u8; SIFT_MAINT_ERR_DETAIL_LEN],
}

const _: () = assert!(size_of::<CMaintJobErr>() == 168);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintRelState {
    pub running: bool,
    pub _pad: [u8; 7],
    pub next_retry: i64,
    pub last_skip: u32,
    pub last_sqlstate: u32,
    pub err_detail: [u8; SIFT_MAINT_ERR_DETAIL_LEN],
}

impl Default for CMaintRelState {
    fn default() -> Self {
        Self {
            running: false,
            _pad: [0; 7],
            next_retry: 0,
            last_skip: 0,
            last_sqlstate: 0,
            err_detail: [0; SIFT_MAINT_ERR_DETAIL_LEN],
        }
    }
}

const _: () = assert!(size_of::<CMaintRelState>() == 176);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintRow {
    pub pid: i32,
    pub db: u32,
    pub rel: u32,
    pub _pad0: u32,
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
    pub _pad1: [u8; 3],
    pub last_skip: u32,
    pub last_sqlstate: u32,
    pub blocker: u32,
    pub blocked_until: i64,
    pub first_due: i64,
    pub tally: CMaintTally,
}

const _: () = assert!(size_of::<CMaintRow>() == 216);
const _: () = assert!(offset_of!(CMaintRow, live) == 64);
const _: () = assert!(offset_of!(CMaintRow, tally) == 160);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintAdmission {
    pub claims: [u32; 4 * MAX_WORKERS],
    pub mask: u32,
    pub derived_avail: i32,
    pub now: i64,
}

/// Exact C-ABI mirror of `SiftMaintHost`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintHost {
    pub now: Option<unsafe extern "C" fn() -> i64>,
    pub self_pid: Option<unsafe extern "C" fn() -> i32>,
    pub pid_alive: Option<unsafe extern "C" fn(i32) -> bool>,
    pub spawn: Option<unsafe extern "C" fn(u32, CMaintTicket) -> bool>,
    pub wake: Option<unsafe extern "C" fn(i32)>,
    pub defer_cold: Option<unsafe extern "C" fn(u32) -> bool>,
    pub note_starved: Option<unsafe extern "C" fn(u32, u32, i64)>,
    pub clear_starved: Option<unsafe extern "C" fn(u32, u32, i64)>,
    pub should_yield: Option<unsafe extern "C" fn(u32, i64) -> bool>,
    pub pace: Option<unsafe extern "C" fn(u32)>,
    pub bgworkers_in_use: Option<unsafe extern "C" fn() -> i32>,
    pub effective_max: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
    pub other_workers: Option<unsafe extern "C" fn() -> i32>,
}

/// Complete zero-copy pointer view of `SiftMaintShmem`, filled by `sift_maint_host_view`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintFullView {
    pub raw: *mut c_void,
    pub incompatible: *mut AtomicU32,
    pub seq: *mut AtomicU32,
    pub active_workers: *mut AtomicU32,
    pub max_workers: *mut AtomicU32,
    pub launcher: *mut AtomicU32,
    pub naptime_ms: *mut u32,
    pub nqueued: *mut u32,
    pub nclaimed: *mut u32,
    pub claim_seq: *mut u32,
    pub spawn_seq: *mut u32,
    pub next_gen: *mut u32,
    pub req_seq: *mut u64,
    pub stats: *mut CMaintStats,
    pub coalesced_shards: [*mut AtomicU64; SIFT_MAINT_COALESCED_SHARDS],
    pub worker: *mut CMaintWorkerSlot,
    pub khash: *mut u32,
    pub slot: *mut CMaintSlot,
    pub slot_seq: *mut u64,
    pub prepared_xid: *mut u32,
    pub cursor: *mut CMaintCursor,
    pub part_key: *mut CMaintPartKey8,
    pub unsettled_horizon: *mut u64,
    pub first_due: *mut i64,
    pub tally: *mut CMaintTally,
    pub hash_idx: *mut AtomicI32,
    pub free_bits: *mut u64,
    pub queued: *mut u16,
    pub claimed: *mut u16,
    pub live: *mut CMaintLive,
    pub recent: *mut CMaintRecent,
    pub queued_tier: *mut u32,
    pub npart_queued: *mut u32,
    pub nqueued_building_fast: *mut u32,
    pub rescan_needed: *mut bool,
    pub tail_deferred: *mut bool,
    pub dbstate: *mut CMaintDbState,
    pub nrefused: *mut u32,
    pub refused: *mut CMaintRefused,
    pub ndelay: *mut u32,
    pub db_dir_overflow: *mut u32,
    pub dbstate_active: *mut u32,
    pub rel_head: *mut i32,
    pub db_dir: *mut CMaintDbDir,
    pub db_dir_hash: *mut i16,
    pub db_dir_free: *mut u64,
    pub dbstate_hash: *mut i16,
    pub rel_holds: *mut CMaintRelHold,
    pub rel_holds_active: *mut u32,
    pub job_errs: *mut CMaintJobErr,
    pub job_errs_next: *mut AtomicU32,
}

#[inline]
pub fn fmix32(mut h: u32) -> u32 {
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    h
}

#[inline]
pub const fn part_parallel(kind: u32, part_id: u64) -> bool {
    part_id != 0
        && matches!(
            kind,
            SIFT_MK_SLAB_FLUSH
                | SIFT_MK_PEND_DEL_FOLD
                | SIFT_MK_COMPACT_PART
                | SIFT_MK_COMPACT_L2
                | SIFT_MK_L0_SETTLE
        )
}

#[inline]
pub const fn is_l0_drain(kind: u32) -> bool {
    kind == SIFT_MK_SLAB_FLUSH || kind == SIFT_MK_PEND_DEL_FOLD
}

#[inline]
pub const fn skip_is_transient(why: u32) -> bool {
    matches!(
        why,
        SIFT_SKIP_LOCK_BUSY
            | SIFT_SKIP_PACER_OLTP
            | SIFT_SKIP_UNSETTLED_DV
            | SIFT_SKIP_PREPARED_XACT
            | SIFT_SKIP_STANDBY_STREAM
            | SIFT_SKIP_STANDBY_LAG
            | SIFT_SKIP_STORAGE_BACKPRESSURE
            | SIFT_SKIP_INSUFFICIENT_RELOC_SPACE
            | SIFT_SKIP_SNAPSHOT_HELD
            | SIFT_SKIP_DEP_QUARANTINED
            | SIFT_SKIP_UNSUPPORTED_CAP
            | SIFT_SKIP_CAP_REACHED
            | SIFT_SKIP_PAUSED
            | SIFT_SKIP_BUDGET_EXHAUSTED
    )
}

#[inline]
pub const fn defer_starved(first_due: i64, now: i64) -> bool {
    now.wrapping_sub(first_due) >= SIFT_MAINT_DEFER_STARVE_US
}

#[inline]
pub const fn fast_reserve(limit: i32) -> i32 {
    if limit >= 2 {
        let third = limit / 3;
        if third > 1 { third } else { 1 }
    } else {
        0
    }
}

#[inline]
pub const fn pool_of_tier(tier: u32) -> u8 {
    if tier == SIFT_TIER_P0 {
        SIFT_MPOOL_FAST
    } else {
        SIFT_MPOOL_HEAVY
    }
}

#[inline]
pub fn slot_is_building_fast(slots: &[CMaintSlot], pkeys: &[CMaintPartKey8], idx: usize) -> bool {
    u32::from(slots[idx].kind) == SIFT_MK_DERIVED_REFRESH
        && (pkeys[idx].refresh().flags & SIFT_REFRESH_BUILDING_FAST) != 0
}

#[inline]
pub fn cursor_coalesce(slot: &CMaintSlot, cursor: &mut CMaintCursor) {
    if cursor.compact != 0 || (u32::from(slot.kind) == SIFT_MK_TAIL_SHRINK && cursor.active) {
        cursor.rewind |= slot.part_id == 0;
    } else {
        *cursor = CMaintCursor::default();
    }
}

#[inline]
pub fn db_state_blocks_ref(e: &CMaintDbState, now: i64) -> bool {
    e.holds > 0 || e.until > now
}

#[inline]
pub fn defer_has(d: Option<&CMaintDeferDbs>, db: u32) -> bool {
    let Some(d) = d else { return false };
    let n = (d.n.max(0) as usize).min(d.db.len());
    for &x in &d.db[..n] {
        if x == db {
            return true;
        }
    }
    if d.cold_exhausted {
        return true;
    }
    if d.overflow {
        let h1 = (fmix32(db) & 511) as usize;
        let h2 = (fmix32(db ^ 0x9E37_79B9) & 511) as usize;
        return ((d.overflow_bloom[h1 >> 6] >> (h1 & 63)) & 1) != 0
            && ((d.overflow_bloom[h2 >> 6] >> (h2 & 63)) & 1) != 0;
    }
    false
}

#[inline]
pub fn defer_add(d: &mut CMaintDeferDbs, db: u32) {
    if defer_has(Some(d), db) {
        return;
    }
    if (d.n as usize) < d.db.len() {
        d.db[d.n as usize] = db;
        d.n += 1;
        return;
    }
    d.overflow = true;
    let h1 = (fmix32(db) & 511) as usize;
    let h2 = (fmix32(db ^ 0x9E37_79B9) & 511) as usize;
    d.overflow_bloom[h1 >> 6] |= 1u64 << (h1 & 63);
    d.overflow_bloom[h2 >> 6] |= 1u64 << (h2 & 63);
    d.overflow_probes += 1;
    if d.overflow_probes >= d.db.len() as u32 {
        d.cold_exhausted = true;
    }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
#[inline]
pub unsafe fn fetch_full_view(m: *mut c_void) -> CMaintFullView {
    let mut v = core::mem::MaybeUninit::<CMaintFullView>::zeroed();
    // SAFETY: `sift_maint_host_view` initializes all pointer fields of `CMaintFullView`.
    unsafe {
        sift_maint_host_view(m, v.as_mut_ptr());
        v.assume_init()
    }
}

/// # Safety
/// `p` must point to a valid initialized `AtomicU32`.
#[inline]
pub unsafe fn load_u32(p: *const AtomicU32) -> u32 {
    // SAFETY: caller guarantees `p` points to an initialized atomic u32 in SHM.
    unsafe { (*p).load(Ordering::Relaxed) }
}

/// # Safety
/// `p` must point to a valid initialized `AtomicU64`.
#[inline]
pub unsafe fn load_u64(p: *const AtomicU64) -> u64 {
    // SAFETY: caller guarantees `p` points to an initialized atomic u64 in SHM.
    unsafe { (*p).load(Ordering::Relaxed) }
}

#[inline]
pub const fn building_flag(is_scope: bool) -> u8 {
    if is_scope {
        SIFT_REFRESH_BUILDING_SCOPE
    } else {
        SIFT_REFRESH_BUILDING_FAST
    }
}

pub const DB_DIR_CAP: usize = SIFT_MAINT_DB_DIR_CAP;
pub const DB_DIR_HASH: usize = SIFT_MAINT_DB_DIR_HASH;
pub const DB_DIR_WORDS: usize = SIFT_MAINT_DB_DIR_WORDS;
pub const DBSTATE_CAP: usize = SIFT_MAINT_DBSTATE;
pub const DBSTATE_HASH: usize = SIFT_MAINT_DBSTATE_HASH;
pub const REL_BUCKETS: usize = SIFT_MAINT_REL_BUCKETS;
pub const REL_HOLDS: usize = SIFT_MAINT_REL_HOLDS;

pub(crate) use crate::maint_pg_ffi::sched::{
    host_lock as sift_maint_host_lock, host_lock_shared as sift_maint_host_lock_shared,
    host_max_derived_workers as sift_maint_host_max_derived_workers,
    host_my_procno as sift_maint_host_my_procno, host_u64set_has as sift_maint_host_u64set_has,
    host_unlock as sift_maint_host_unlock, host_view as sift_maint_host_view,
    host_watch_attempt as sift_maint_host_watch_attempt,
    host_watch_enqueued as sift_maint_host_watch_enqueued,
    host_watch_wakes as sift_maint_host_watch_wakes,
    host_workers_limit as sift_maint_host_workers_limit, sift_maint_admission,
    sift_maint_admission_blocker, sift_maint_begin, sift_maint_due_soon_idx, sift_maint_end,
    sift_maint_evict_victim, sift_maint_has_due_p0, sift_maint_heat, sift_maint_heat_decay_due,
    sift_maint_idx_insert, sift_maint_idx_remove, sift_maint_needs_worker, sift_maint_pick,
    sift_maint_pick_derived_incr, sift_maint_reap, sift_maint_reap_due, sift_maint_worker_free,
    sift_maint_worker_starts_blocked,
};
