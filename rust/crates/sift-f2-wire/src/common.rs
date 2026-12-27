//! Shared Format 2 wire value types used across multiple F2 pure crates.

use crate::le;

pub const SIFT_PD_TID_MASK: u64 = (1u64 << 48) - 1;
pub const SIFT_PD_TID_UPDATED: u64 = 1u64 << 63;
pub const SIFT_PD_TID_SUCC: u64 = 1u64 << 62;
pub const SIFT_PD_TID_RUN: u64 = 1u64 << 61;

/// Wire 16-byte `SiftPendDelRec` (`src/col/f2/del/pend.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PendDelRec {
    pub tid: u64,
    pub xmax: u32,
    pub cmax: u32,
}

const _: () = assert!(core::mem::size_of::<PendDelRec>() == 16);

impl PendDelRec {
    #[inline]
    pub const fn is_succ(self) -> bool {
        (self.tid & SIFT_PD_TID_SUCC) != 0
    }

    #[inline]
    pub const fn raw_tid(self) -> u64 {
        self.tid & SIFT_PD_TID_MASK
    }

    pub fn encode(self, dst: &mut [u8]) {
        le::put_u64_at(dst, 0, self.tid);
        le::put_u32_at(dst, 8, self.xmax);
        le::put_u32_at(dst, 12, self.cmax);
    }
}

/// 16-byte typed scalar cell inside a correlation row (`SiftCorrVal`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CorrVal {
    pub leaf: u16,
    pub kind: u8,
    pub isnull: u8,
    pub str_len: u32,
    pub val: i64,
}

const _: () = assert!(core::mem::size_of::<CorrVal>() == 16);

/// TTL maintenance / commit plan (`SiftTtlPlan`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TtlPlan {
    pub drop_gens: Vec<u64>,
    pub mark_gens: Vec<u64>,
    pub unmark_gens: Vec<u64>,
    pub npartial: usize,
    pub nkeep: usize,
}

/// Top-N / frontier bound parameters matching `SiftF2Bound`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FrontierBound {
    pub active: bool,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub worst_null: bool,
    pub value: i64,
}

impl FrontierBound {
    /// Returns `true` when `best_val` cannot beat the current K-th accepted winner
    /// (`frontier.c:bound_excludes_val`).
    #[inline]
    pub const fn excludes_val(self, best_val: i64) -> bool {
        if !self.active {
            return false;
        }
        if self.worst_null {
            return self.nulls_first;
        }
        if self.ties {
            if self.desc {
                best_val < self.value
            } else {
                best_val > self.value
            }
        } else if self.desc {
            best_val <= self.value
        } else {
            best_val >= self.value
        }
    }

    /// Best-first rank key for a known `best_val` (`desc`: `~best_val`, `asc`: `best_val`).
    #[inline]
    pub const fn rank_for(self, best_val: i64) -> i64 {
        if self.desc { !best_val } else { best_val }
    }
}

/// One folded row from `SiftLineageFoldBuf`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LineageFoldedRow {
    pub old_gen: u64,
    pub tid: u64,
    pub old_granule: u32,
    pub old_row: u16,
    pub flags: u16,
}

impl LineageFoldedRow {
    pub const WIRE_SIZE: usize = 24;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.old_gen.to_le_bytes());
        out.extend_from_slice(&self.tid.to_le_bytes());
        out.extend_from_slice(&self.old_granule.to_le_bytes());
        out.extend_from_slice(&self.old_row.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, sift_host::SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(sift_host::SiftError::corrupt_index(
                "truncated SiftLineageFoldedRow",
            ));
        }
        Ok(Self {
            old_gen: le::u64_at(bytes, 0),
            tid: le::u64_at(bytes, 8),
            old_granule: le::u32_at(bytes, 16),
            old_row: le::u16_at(bytes, 20),
            flags: le::u16_at(bytes, 22),
        })
    }
}

/// 24-byte Format 2.4 remote object v2 bounded root locator (`SiftTierRefV2`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TierRefV2 {
    pub root_off: u64,
    pub root_len: u32,
    pub root_crc32c: u32,
    pub root_digest: u64,
}

impl TierRefV2 {
    pub const WIRE_SIZE: usize = 24;

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u64_at(dst, 0, self.root_off);
        le::put_u32_at(dst, 8, self.root_len);
        le::put_u32_at(dst, 12, self.root_crc32c);
        le::put_u64_at(dst, 16, self.root_digest);
    }

    pub fn decode(src: &[u8]) -> Self {
        Self {
            root_off: le::u64_at(src, 0),
            root_len: le::u32_at(src, 8),
            root_crc32c: le::u32_at(src, 12),
            root_digest: le::u64_at(src, 16),
        }
    }
}
