//! Tier 1.5 fast intentions (`fast_intent.c`), Tier 2A/2B partition & relation
//! escalation (`esc.{h,c}`), touched-row tracker & spill runs (`touched.c`, `spill.c`),
//! 2PC lock durability (`2pc.{h,c}`), and unified 3-tier [`RowLockManager`].

use core::mem::size_of;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_f2_l0::{INVALID_XID, XidOracle, XidStatus};
use sift_shm::{RelFileLocator, fmix64, fold64};

use crate::lock::tier1::LockTupleMode;

pub const SIFT_LOCK_REL_KEY_BLKNO: u32 = 0xFFFF_D000;
pub const SIFT_LOCK_PART_KEY_BASE: u32 = 0xFFFF_D001;
pub const SIFT_F2_ROW_2PC_LOCK_BLKNO: u32 = 0xFFFF_F810;

pub const SIFT_ROWLOCK_ESCALATE_AT: usize = 32_768;
pub const SIFT_ROWLOCK_REL_ROW_CAP: usize = 32_768;
pub const SIFT_ROWLOCK_PART_TO_REL_AT: usize = 16;
pub const SIFT_ROWLOCK_RETRY_ROWS: usize = 256;

pub const SIFT_FAST_SHARDS: usize = 16;
pub const SIFT_ESC_STRIPES: usize = 16;
pub const SIFT_ESC_BUCKETS: usize = 256;
pub const SIFT_ESC_PART_ALL: u64 = 0;
pub const SIFT_ESC_FLAG_ACTIVE: u8 = 1 << 0;
pub const SIFT_ESC_FLAG_PREPARED: u8 = 1 << 1;

/// 64-byte cache-line-aligned coarse lock directory entry (`SiftPartEscEntry`).
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PartEscEntry {
    pub locator: RelFileLocator,
    pub pad0: u32,
    pub part_id: u64,
    pub top_xid: u32,
    pub sub_eff_xid: u32,
    pub subxid: u32,
    pub mode: u8,
    pub flags: u8,
    pub pad1: u16,
    pub reserved: [u8; 24],
}

const _: () = assert!(size_of::<PartEscEntry>() == 64);

impl Default for PartEscEntry {
    fn default() -> Self {
        Self {
            locator: RelFileLocator::default(),
            pad0: 0,
            part_id: SIFT_ESC_PART_ALL,
            top_xid: INVALID_XID,
            sub_eff_xid: INVALID_XID,
            subxid: 0,
            mode: 0,
            flags: 0,
            pad1: 0,
            reserved: [0u8; 24],
        }
    }
}

/// PostgreSQL lock mode constants mirroring `LOCKMODE` (`NoLock..AccessExclusiveLock`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PgLockMode {
    NoLock = 0,
    AccessShare = 1,
    RowShare = 2,
    RowExclusive = 3,
    Share = 5,
    Exclusive = 7,
    AccessExclusive = 8,
}

impl PgLockMode {
    /// PostgreSQL lock-mode conflict table for the modes used by `esc.h`.
    pub const fn conflicts(self, other: Self) -> bool {
        match (self, other) {
            (Self::NoLock, _) | (_, Self::NoLock) => false,
            (Self::AccessExclusive, _)
            | (_, Self::AccessExclusive)
            | (Self::RowShare, Self::Exclusive)
            | (Self::Exclusive, Self::RowShare)
            | (Self::RowExclusive, Self::Share | Self::Exclusive)
            | (Self::Share | Self::Exclusive, Self::RowExclusive)
            | (Self::Share, Self::Exclusive)
            | (Self::Exclusive, Self::Share)
            | (Self::Exclusive, Self::Exclusive) => true,
            (Self::AccessShare, _)
            | (_, Self::AccessShare)
            | (Self::RowShare, _)
            | (_, Self::RowShare)
            | (Self::RowExclusive, Self::RowExclusive)
            | (Self::Share, Self::Share) => false,
        }
    }
}

/// Pair of page-lock modes `(row_blk, key_blk)` matching `SiftEscModes`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct EscModes {
    pub row: PgLockMode,
    pub key: PgLockMode,
}

pub const fn esc_intent_modes(mode: LockTupleMode) -> EscModes {
    match mode {
        LockTupleMode::KeyShare => EscModes {
            row: PgLockMode::AccessShare,
            key: PgLockMode::NoLock,
        },
        LockTupleMode::Share => EscModes {
            row: PgLockMode::RowShare,
            key: PgLockMode::NoLock,
        },
        LockTupleMode::NoKeyExclusive => EscModes {
            row: PgLockMode::RowExclusive,
            key: PgLockMode::NoLock,
        },
        LockTupleMode::Exclusive => EscModes {
            row: PgLockMode::RowExclusive,
            key: PgLockMode::RowExclusive,
        },
    }
}

pub const fn esc_coarse_modes(mode: LockTupleMode) -> EscModes {
    match mode {
        LockTupleMode::KeyShare => EscModes {
            row: PgLockMode::AccessShare,
            key: PgLockMode::Share,
        },
        LockTupleMode::Share => EscModes {
            row: PgLockMode::Share,
            key: PgLockMode::NoLock,
        },
        LockTupleMode::NoKeyExclusive => EscModes {
            row: PgLockMode::Exclusive,
            key: PgLockMode::NoLock,
        },
        LockTupleMode::Exclusive => EscModes {
            row: PgLockMode::AccessExclusive,
            key: PgLockMode::NoLock,
        },
    }
}

pub const fn esc_modes_conflict(a: EscModes, b: EscModes) -> bool {
    a.row.conflicts(b.row) || a.key.conflicts(b.key)
}

#[inline]
pub const fn esc_stripe_of(loc: RelFileLocator, part_id: u64) -> usize {
    (fmix64(fold64(loc.hash64(), part_id)) as usize) % SIFT_ESC_STRIPES
}

// ---------------------------------------------------------------------------
// Tier 1.5 Fast Intention Table (`fast_intent.c`)
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct FastIntentSlot {
    locator: RelFileLocator,
    part_id: u64,
    xid: u32,
    mode: LockTupleMode,
}

/// Zero-lock-manager Tier 1.5 shared-memory fast intentions active while
/// `coarse_active[stripe] == 0`.
#[derive(Debug)]
pub struct FastIntentTable {
    shards: Vec<Mutex<Vec<FastIntentSlot>>>,
    active_counts: Vec<AtomicU32>,
}

impl Default for FastIntentTable {
    fn default() -> Self {
        Self::new()
    }
}

impl FastIntentTable {
    pub fn new() -> Self {
        let mut shards = Vec::with_capacity(SIFT_FAST_SHARDS);
        for _ in 0..SIFT_FAST_SHARDS {
            shards.push(Mutex::new(Vec::new()));
        }
        let mut active_counts = Vec::with_capacity(SIFT_ESC_STRIPES);
        for _ in 0..SIFT_ESC_STRIPES {
            active_counts.push(AtomicU32::new(0));
        }
        Self {
            shards,
            active_counts,
        }
    }

    pub fn record(&self, locator: RelFileLocator, part_id: u64, xid: u32, mode: LockTupleMode) {
        let stripe = esc_stripe_of(locator, part_id);
        let shard_idx = (xid as usize) % SIFT_FAST_SHARDS;
        let mut shard = self.shards[shard_idx]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = shard
            .iter_mut()
            .find(|s| s.xid == xid && s.locator == locator && s.part_id == part_id)
        {
            if mode > slot.mode {
                slot.mode = mode;
            }
            return;
        }
        shard.push(FastIntentSlot {
            locator,
            part_id,
            xid,
            mode,
        });
        self.active_counts[stripe].fetch_add(1, Ordering::AcqRel);
    }

    /// Returns a conflicting running XID holding a fast intention against `want` coarse modes.
    pub fn find_conflict<O: XidOracle + ?Sized>(
        &self,
        locator: RelFileLocator,
        part_id: u64,
        requester_xid: u32,
        want: EscModes,
        oracle: &O,
    ) -> Option<u32> {
        let stripe = esc_stripe_of(locator, part_id);
        if part_id != SIFT_ESC_PART_ALL && self.active_counts[stripe].load(Ordering::Acquire) == 0 {
            return None;
        }
        for shard_lock in &self.shards {
            let shard = shard_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for slot in shard.iter() {
                if slot.xid == requester_xid || slot.locator != locator {
                    continue;
                }
                if part_id != SIFT_ESC_PART_ALL && slot.part_id != part_id {
                    continue;
                }
                if oracle.status(slot.xid) != XidStatus::InProgress {
                    continue;
                }
                if esc_modes_conflict(esc_intent_modes(slot.mode), want) {
                    return Some(slot.xid);
                }
            }
        }
        None
    }

    pub fn release_xid(&self, xid: u32) {
        let shard_idx = (xid as usize) % SIFT_FAST_SHARDS;
        let mut shard = self.shards[shard_idx]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut i = 0usize;
        while i < shard.len() {
            if shard[i].xid == xid {
                let s = shard.swap_remove(i);
                let stripe = esc_stripe_of(s.locator, s.part_id);
                sift_shm::atomic_sub_sat_u32(&self.active_counts[stripe], 1);
            } else {
                i += 1;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tier 2A/2B Coarse Escalation Directory (`esc.c`)
// ---------------------------------------------------------------------------

/// Shared coarse lock directory tracking Tier 2A (partition) and Tier 2B (relation) holders.
#[derive(Debug)]
pub struct CoarseLockManager {
    stripes: Vec<Mutex<Vec<PartEscEntry>>>,
    coarse_active: Vec<AtomicU32>,
    pub dir_overflows: AtomicU64,
}

impl Default for CoarseLockManager {
    fn default() -> Self {
        Self::new()
    }
}

impl CoarseLockManager {
    pub fn new() -> Self {
        let mut stripes = Vec::with_capacity(SIFT_ESC_STRIPES);
        let mut coarse_active = Vec::with_capacity(SIFT_ESC_STRIPES);
        for _ in 0..SIFT_ESC_STRIPES {
            stripes.push(Mutex::new(Vec::new()));
            coarse_active.push(AtomicU32::new(0));
        }
        Self {
            stripes,
            coarse_active,
            dir_overflows: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn coarse_active_in_stripe(&self, locator: RelFileLocator, part_id: u64) -> bool {
        let si = esc_stripe_of(locator, part_id);
        let rel_si = esc_stripe_of(locator, SIFT_ESC_PART_ALL);
        self.coarse_active[si].load(Ordering::Acquire) > 0
            || self.coarse_active[rel_si].load(Ordering::Acquire) > 0
    }

    /// Checks whether a coarse holder on `(locator, part_id)` or `(locator, ALL)` conflicts with `want`.
    pub fn find_conflict<O: XidOracle + ?Sized>(
        &self,
        locator: RelFileLocator,
        part_id: u64,
        requester_xid: u32,
        want: EscModes,
        oracle: &O,
    ) -> Option<u32> {
        let check_targets = if part_id == SIFT_ESC_PART_ALL {
            vec![SIFT_ESC_PART_ALL]
        } else {
            vec![SIFT_ESC_PART_ALL, part_id]
        };
        for target_part in check_targets {
            let si = esc_stripe_of(locator, target_part);
            if self.coarse_active[si].load(Ordering::Acquire) == 0 {
                continue;
            }
            let stripe = self.stripes[si]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for e in stripe.iter() {
                if e.locator != locator || e.part_id != target_part || e.top_xid == requester_xid {
                    continue;
                }
                if (e.flags & SIFT_ESC_FLAG_PREPARED) == 0
                    && oracle.status(e.top_xid) != XidStatus::InProgress
                {
                    continue;
                }
                if let Some(m) = LockTupleMode::from_u8(e.mode)
                    && esc_modes_conflict(esc_coarse_modes(m), want)
                {
                    return Some(e.top_xid);
                }
            }
        }
        None
    }

    /// Acquires or upgrades a coarse lock on `(locator, part_id)` (or relation when `part_id == 0`).
    pub fn acquire_coarse<O: XidOracle + ?Sized>(
        &self,
        locator: RelFileLocator,
        part_id: u64,
        xid: u32,
        subxid: u32,
        mode: LockTupleMode,
        oracle: &O,
    ) -> Result<(), u32> {
        let want = esc_coarse_modes(mode);
        if let Some(cx) = self.find_conflict(locator, part_id, xid, want, oracle) {
            return Err(cx);
        }
        let si = esc_stripe_of(locator, part_id);
        let mut stripe = self.stripes[si]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Reap finished non-prepared holders.
        stripe.retain(|e| {
            (e.flags & SIFT_ESC_FLAG_PREPARED) != 0
                || e.top_xid == xid
                || oracle.status(e.top_xid) == XidStatus::InProgress
        });
        // Check again under lock.
        for e in stripe.iter() {
            if e.locator == locator
                && e.part_id == part_id
                && e.top_xid != xid
                && let Some(m) = LockTupleMode::from_u8(e.mode)
                && esc_modes_conflict(esc_coarse_modes(m), want)
            {
                return Err(e.top_xid);
            }
        }
        if let Some(existing) = stripe
            .iter_mut()
            .find(|e| e.locator == locator && e.part_id == part_id && e.top_xid == xid)
        {
            if (mode as u8) > existing.mode {
                existing.mode = mode as u8;
            }
            return Ok(());
        }
        if stripe.len() >= SIFT_ESC_BUCKETS {
            self.dir_overflows.fetch_add(1, Ordering::Relaxed);
        }
        stripe.push(PartEscEntry {
            locator,
            pad0: 0,
            part_id,
            top_xid: xid,
            sub_eff_xid: xid,
            subxid,
            mode: mode as u8,
            flags: SIFT_ESC_FLAG_ACTIVE,
            pad1: 0,
            reserved: [0u8; 24],
        });
        self.coarse_active[si].store(stripe.len() as u32, Ordering::Release);
        Ok(())
    }

    pub fn holds_coarse(
        &self,
        locator: RelFileLocator,
        part_id: u64,
        xid: u32,
        mode: LockTupleMode,
    ) -> bool {
        for target in [SIFT_ESC_PART_ALL, part_id] {
            let si = esc_stripe_of(locator, target);
            if self.coarse_active[si].load(Ordering::Acquire) == 0 {
                continue;
            }
            let stripe = self.stripes[si]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for e in stripe.iter() {
                if e.locator == locator
                    && e.part_id == target
                    && e.top_xid == xid
                    && let Some(m) = LockTupleMode::from_u8(e.mode)
                    && m >= mode
                {
                    return true;
                }
            }
        }
        false
    }

    pub fn mark_prepared(&self, xid: u32) {
        for si in 0..SIFT_ESC_STRIPES {
            let mut stripe = self.stripes[si]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for e in stripe.iter_mut() {
                if e.top_xid == xid {
                    e.flags |= SIFT_ESC_FLAG_PREPARED;
                }
            }
        }
    }

    pub fn release_xid(&self, xid: u32) {
        for si in 0..SIFT_ESC_STRIPES {
            let mut stripe = self.stripes[si]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = stripe.len();
            stripe.retain(|e| e.top_xid != xid);
            if stripe.len() != before {
                self.coarse_active[si].store(stripe.len() as u32, Ordering::Release);
            }
        }
    }

    pub fn drop_rel(&self, locator: RelFileLocator) {
        for si in 0..SIFT_ESC_STRIPES {
            let mut stripe = self.stripes[si]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = stripe.len();
            stripe.retain(|e| e.locator != locator);
            if stripe.len() != before {
                self.coarse_active[si].store(stripe.len() as u32, Ordering::Release);
            }
        }
    }
}
