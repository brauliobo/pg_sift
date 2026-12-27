#![forbid(unsafe_code)]

//! Format 1 tombstone log (`TOMB`), pair journal directory (`PJD1`/`PJD2` with
//! CRC32C), and unit deletion vectors (`DVEC`/`DVEC_BODY`).
//!
//! Strictly isolated from `dir_substrate` (`bm25 ⊥ f1`): `tomb` depends on
//! `crate::wire` and `sift-host`, while `dir_substrate` never imports `tomb`.
//!
//! Mirrors `src/core/f1/tomb/{tomb.h,tomb.c,hdr.c,write.c,iter.c,dv.h,dv.c}`.

use crate::wire::WireCursor;
use sift_host::{SIFT_PAGE_PAYLOAD, SiftError};

/// Exact byte size of `SiftTomb` entry.
pub const SIFT_TOMB_SIZE: usize = 32;
/// `SIFT_TOMB_PAGE_INIT = MAXALIGN(sizeof(SiftTombPage)) = 8`.
pub(crate) const SIFT_TOMB_PAGE_INIT: usize = 8;
/// Entries per `SIFT_PT_WBUFDATA` tombstone page (`(8152 - 8) / 32 = 254`).
pub const SIFT_TOMB_CAP: usize = (SIFT_PAGE_PAYLOAD - SIFT_TOMB_PAGE_INIT) / SIFT_TOMB_SIZE;

/// Deletion-vector key base (`1 << 49`).
pub(crate) const SIFT_TOMB_DV_BASE: u64 = 1u64 << 49;
pub(crate) const SIFT_DV_UNIT_BITS: u32 = 24;

/// Tombstone entry flag bits.
pub const SIFT_TOMB_HOT: u16 = 0x0001;

/// Deletion-vector payload constants (`src/core/f1/tomb/tomb.h`).
pub const SIFT_DV_SLOT_BYTES: usize = 16;
pub const SIFT_DV_DATA_MAX: usize = (SIFT_TOMB_CAP - 2) * SIFT_DV_SLOT_BYTES;
pub const SIFT_DV_BITMAP: u16 = 0x0001;

/// Pair-journal directory lane & magic constants (`PJD1`/`PJD2`).
pub const SIFT_TOMB_DIR_LANE: usize = 1;

#[inline]
pub const fn sift_dv_key(generation: u64, part: u32) -> u64 {
    SIFT_TOMB_DV_BASE
        | ((generation & ((1u64 << 25) - 1)) << SIFT_DV_UNIT_BITS)
        | ((part as u64) & ((1u64 << SIFT_DV_UNIT_BITS) - 1))
}

/// Tombstone record kind (`SiftTombKind`).
#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SiftTombKind {
    Delete = 1,
    Update = 2,
    Lock = 3,
    KeyChg = 4,
    KeyAdd = 5,
    Dvec = 6,
    DvecBody = 7,
}

impl SiftTombKind {
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            1 => Some(Self::Delete),
            2 => Some(Self::Update),
            3 => Some(Self::Lock),
            4 => Some(Self::KeyChg),
            5 => Some(Self::KeyAdd),
            6 => Some(Self::Dvec),
            7 => Some(Self::DvecBody),
            _ => None,
        }
    }
}

/// 32-byte tombstone log entry (`SiftTomb`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTomb {
    pub key: u64,
    pub xid: u32,
    pub cid: u32,
    pub succ: u64,
    pub kind: u16,
    pub flags: u16,
    pub seq: u32,
}

impl SiftTomb {
    /// Reads the 16-byte payload carried in `(xid, cid, succ)` by `DVEC_BODY` slots.
    pub fn body_payload(&self) -> [u8; SIFT_DV_SLOT_BYTES] {
        let mut out = [0u8; SIFT_DV_SLOT_BYTES];
        out[0..4].copy_from_slice(&self.xid.to_le_bytes());
        out[4..8].copy_from_slice(&self.cid.to_le_bytes());
        out[8..16].copy_from_slice(&self.succ.to_le_bytes());
        out
    }

    /// Writes the 16-byte payload into `(xid, cid, succ)` for `DVEC_BODY` slots.
    pub(crate) fn set_body_payload(&mut self, data: &[u8; SIFT_DV_SLOT_BYTES]) {
        self.xid = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        self.cid = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
        self.succ = u64::from_le_bytes([
            data[8], data[9], data[10], data[11], data[12], data[13], data[14], data[15],
        ]);
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.key.to_le_bytes());
        out.extend_from_slice(&self.xid.to_le_bytes());
        out.extend_from_slice(&self.cid.to_le_bytes());
        out.extend_from_slice(&self.succ.to_le_bytes());
        out.extend_from_slice(&self.kind.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.seq.to_le_bytes());
    }

    pub fn decode(c: &mut WireCursor<'_>) -> Result<Self, SiftError> {
        Ok(Self {
            key: c.read_u64()?,
            xid: c.read_u32()?,
            cid: c.read_u32()?,
            succ: c.read_u64()?,
            kind: c.read_u16()?,
            flags: c.read_u16()?,
            seq: c.read_u32()?,
        })
    }
}

pub use crate::tomb_dv::*;

// ============================================================================
// Page-backed Tombstone Log + In-Memory Sorted Index & MVCC Verdicts
// ============================================================================
