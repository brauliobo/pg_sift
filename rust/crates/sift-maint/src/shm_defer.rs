//! Pure-Rust maintenance SHM value structs, deferred-DB bloom filter, and
//! scheduling predicates (`#![forbid(unsafe_code)]`).

use crate::maint_shm_consts::{
    SIFT_MPOOL_FAST, SIFT_MPOOL_HEAVY, SIFT_SKIP_BUDGET_EXHAUSTED, SIFT_SKIP_DEP_QUARANTINED,
    SIFT_SKIP_INSUFFICIENT_RELOC_SPACE, SIFT_SKIP_SNAPSHOT_HELD, SIFT_SKIP_STORAGE_BACKPRESSURE,
    SIFT_SKIP_UNSETTLED_DV, SIFT_SKIP_UNSUPPORTED_CAP,
};
use crate::types::MAINT_SLOTS;
use core::mem::size_of;
use sift_host::pg_consts::{
    SIFT_MK_COMPACT_PART, SIFT_MK_SLAB_FLUSH, SIFT_SKIP_CAP_REACHED, SIFT_SKIP_LOCK_BUSY, SIFT_SKIP_PACER_OLTP,
    SIFT_SKIP_PAUSED, SIFT_SKIP_PREPARED_XACT, SIFT_SKIP_STANDBY_LAG, SIFT_SKIP_STANDBY_STREAM,
    SIFT_TIER_P0 as PG_SIFT_TIER_P0, SIFT_TIER_P1 as PG_SIFT_TIER_P1,
};
use sift_host::pg_consts_shared::SIFT_MK_COMPACT_L2 as PG_SIFT_MK_COMPACT_L2;
use sift_shm::fmix32;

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
pub const SIFT_MAINT_MODE_LOCAL: u32 = 1;

/// The databases whose cold work must wait, as far as they were asked. Past the first ones a filter remembers them,
/// which may take another database for one of them.
#[derive(Clone, Debug)]
pub struct DeferDbs {
    db: [u32; SIFT_MAINT_DEFER_DBS_MAX],
    n: usize,
    /// No more questions: all cold work waits.
    pub cold_exhausted: bool,
    overflow_probes: usize,
    overflow_bloom: [u64; 8],
    /// A database that shall get no worker, or 0.
    pub skip: u32,
    /// Counts requests as due that are due at this time, 0 for now.
    pub ready_by: i64,
}

impl Default for DeferDbs {
    fn default() -> Self {
        Self {
            db: [0; SIFT_MAINT_DEFER_DBS_MAX],
            n: 0,
            cold_exhausted: false,
            overflow_probes: 0,
            overflow_bloom: [0; 8],
            skip: 0,
            ready_by: 0,
        }
    }
}

/// The two bits of a database in the filter.
fn bloom_bits(db: u32) -> [(usize, u64); 2] {
    [db, db ^ 0x9E37_79B9].map(|x| (fmix32(x) & 511) as usize).map(|bit| (bit >> 6, 1u64 << (bit & 63)))
}

impl DeferDbs {
    /// Every database but `skip` may get a worker, for requests that are due at `ready_by`.
    pub fn but(skip: u32, ready_by: i64) -> Self {
        Self { skip, ready_by, ..Self::default() }
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    pub fn has(&self, db: u32) -> bool {
        self.db[..self.n].contains(&db)
            || self.cold_exhausted
            || (self.overflow_probes > 0 && bloom_bits(db).iter().all(|&(w, bit)| self.overflow_bloom[w] & bit != 0))
    }

    pub fn add(&mut self, db: u32) {
        if self.has(db) {
            return;
        }
        if self.n < self.db.len() {
            self.db[self.n] = db;
            self.n += 1;
            return;
        }
        for (w, bit) in bloom_bits(db) {
            self.overflow_bloom[w] |= bit;
        }
        self.overflow_probes += 1;
        self.cold_exhausted = self.overflow_probes >= self.db.len();
    }
}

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

impl Default for CMaintJobErr {
    fn default() -> Self {
        Self { db: 0, rel: 0, kind: 0, pad: [0; 3], sqlstate: 0, detail: [0; SIFT_MAINT_ERR_DETAIL_LEN] }
    }
}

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
    if tier == SIFT_TIER_P0_UINT { SIFT_MPOOL_FAST } else { SIFT_MPOOL_HEAVY }
}
