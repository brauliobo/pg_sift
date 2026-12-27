use core::mem::size_of;

use sift_f2_l0::INVALID_XID;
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
