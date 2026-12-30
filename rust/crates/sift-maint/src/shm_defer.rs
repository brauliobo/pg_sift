//! Pure-Rust maintenance SHM value structs, deferred-DB bloom filter, and
//! scheduling predicates (`#![forbid(unsafe_code)]`).

use crate::maint_shm_consts::{
    SIFT_MPOOL_FAST, SIFT_MPOOL_HEAVY, SIFT_SKIP_BUDGET_EXHAUSTED, SIFT_SKIP_DEP_QUARANTINED,
    SIFT_SKIP_INSUFFICIENT_RELOC_SPACE, SIFT_SKIP_SNAPSHOT_HELD, SIFT_SKIP_STORAGE_BACKPRESSURE,
    SIFT_SKIP_UNSETTLED_DV, SIFT_SKIP_UNSUPPORTED_CAP,
};
use crate::maint_shm_types::CMaintStats;
use crate::types::{MAINT_SLOTS, PacerTier};
use core::mem::size_of;
use sift_host::pg_consts::{
    SIFT_MK_COMPACT_PART, SIFT_MK_SLAB_FLUSH, SIFT_SKIP_CAP_REACHED, SIFT_SKIP_LOCK_BUSY,
    SIFT_SKIP_PACER_OLTP, SIFT_SKIP_PAUSED, SIFT_SKIP_PREPARED_XACT, SIFT_SKIP_STANDBY_LAG,
    SIFT_SKIP_STANDBY_STREAM, SIFT_TIER_P0 as PG_SIFT_TIER_P0, SIFT_TIER_P1 as PG_SIFT_TIER_P1,
    SIFT_TIER_P3 as PG_SIFT_TIER_P3,
};
use sift_host::pg_consts_shared::SIFT_MK_COMPACT_L2 as PG_SIFT_MK_COMPACT_L2;

pub const SIFT_MAINT_DEFER_DBS_MAX: usize = 64;
pub const SIFT_MAINT_HASH_SIZE: usize = 2 * MAINT_SLOTS;
pub const SIFT_MAINT_FREE_WORDS: usize = MAINT_SLOTS / 64;
pub const SIFT_MAINT_COALESCE_OCCUPANCY: u32 = (MAINT_SLOTS as u32 * 3) / 4;
pub const SIFT_MAINT_REFUSED: usize = 64;
pub const SIFT_MAINT_RECENT: usize = 4096;
pub const SIFT_MAINT_JOB_ERRS: usize = 128;
pub const SIFT_MAINT_ERR_DETAIL_LEN: usize = 152;
pub const SIFT_MAINT_FAIR_EVERY: u32 = 16;
pub const SIFT_MAINT_LEASE_US: i64 = 30 * 1_000_000;
pub const SIFT_MAINT_BUSY_US: i64 = 500_000;
pub const SIFT_MAINT_PACER_RECHECK_US: i64 = 100_000;
pub const SIFT_MAINT_DEFER_US: i64 = 5 * 1_000_000;
pub const SIFT_MAINT_CONNECT_BACKOFF_US: u32 = 2 * 1_000_000;
pub const SIFT_MAINT_CONNECT_BACKOFF_MAX_US: u32 = 60 * 1_000_000;
pub const SIFT_MAINT_L0_WATCHDOG_HITS: u8 = 16;
pub const SIFT_MAINT_COMPACT_L2_REL_CAP: u32 = 8;
pub const SIFT_MAINT_DERIVED_INCR_BYTES: u64 = 4 * 1024 * 1024;
pub const SIFT_MAINT_SNAP_TRIES: usize = 8;
pub const SIFT_MAINT_AGE_QUANTUM_US: u64 = 60 * 1_000_000;
pub const SIFT_MAINT_AGE_STEP: u64 = 1000;
pub const SIFT_MAINT_AGED_MAX: u64 = 9999;
pub const SIFT_MAINT_BACKOFF_MAX_MS: u64 = 3_600_000;
pub const SIFT_MAINT_L0_BACKOFF_MAX_MS: u64 = 30_000;
pub const SIFT_MK_PEND_DEL_FOLD: u32 = 2;
pub const SIFT_MK_SCOPE_REFRESH: u32 = 4;
pub const SIFT_MK_BM25_MERGE: u32 = 5;
pub const SIFT_MK_MERGE_PART: u32 = 7;
pub const SIFT_MK_TAIL_SHRINK: u32 = 8;
pub const SIFT_MK_COMPACT_L2_UINT: u32 = PG_SIFT_MK_COMPACT_L2 as u32;
pub const SIFT_MK_L0_SETTLE: u32 = 13;
pub const SIFT_TIER_P0_UINT: u32 = PG_SIFT_TIER_P0 as u32;
pub const SIFT_TIER_P1_UINT: u32 = PG_SIFT_TIER_P1 as u32;
pub const SIFT_TIER_P3_UINT: u32 = PG_SIFT_TIER_P3 as u32;
pub const SIFT_MAINT_MODE_LOCAL: u32 = 1;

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
                | SIFT_MK_COMPACT_L2_UINT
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
    if tier == SIFT_TIER_P0_UINT {
        SIFT_MPOOL_FAST
    } else {
        SIFT_MPOOL_HEAVY
    }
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
