//! `SEC_GRANULE_STATE` (`0x021A`, `GST1` ver 1/2), per-granule visibility /
//! liveness bitmaps (`vis.{h,c}`), and deletion-vector join helpers (`dv_join.{h,c}`).

use sift_host::SiftError;

use crate::{corrupt, le};

pub const SIFT_GRANULE_STATE_MAGIC: u32 = 0x4753_5431; // "GST1"
pub const SIFT_GRANULE_STATE_VERSION_LEGACY: u16 = 1;
pub const SIFT_GRANULE_STATE_VERSION: u16 = 2;

pub const SIFT_GSTATE_HDR_FOLDED: u16 = 1u16 << 0;
pub(crate) const SIFT_GSTATE_HDR_APPLIED: u16 = 1u16 << 1;
pub const SIFT_GSTATE_HDR_KNOWN: u16 = SIFT_GSTATE_HDR_FOLDED | SIFT_GSTATE_HDR_APPLIED;

pub const SIFT_GSTATE_HAS_DV: u32 = 1u32 << 0;
pub const SIFT_GSTATE_HAS_DELTA: u32 = 1u32 << 1;
pub const SIFT_GSTATE_DV_SETTLED: u32 = 1u32 << 2;
pub const SIFT_GSTATE_EXACT_DIGEST: u32 = 1u32 << 3;
pub const SIFT_GSTATE_KNOWN: u32 =
    SIFT_GSTATE_HAS_DV | SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_DV_SETTLED | SIFT_GSTATE_EXACT_DIGEST;

pub const SIFT_GSTATE_NO_DV_SLICE: u32 = u32::MAX;
pub const SIFT_GSTATE_HASH_SEED0: u64 = 0x9E37_79B9_7F4A_7C15;
pub const SIFT_GSTATE_HASH_SEED1: u64 = 0xBF58_476D_1CE4_E5B9;

/// 16-byte `SEC_GRANULE_STATE` header (`SiftGranuleStateHeader`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleStateHeader {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub count: u32,
    pub col_count: u32,
}

const _: () = assert!(core::mem::size_of::<GranuleStateHeader>() == 16);

impl GranuleStateHeader {
    pub const WIRE_SIZE: usize = 16;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SEC_GRANULE_STATE header truncated"));
        }
        Ok(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            flags: le::u16_at(b, 6),
            count: le::u32_at(b, 8),
            col_count: le::u32_at(b, 12),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.flags);
        le::put_u32_at(dst, 8, self.count);
        le::put_u32_at(dst, 12, self.col_count);
    }
}

/// 24-byte per-column digest entry (`SiftGranuleColDigest`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleColDigest {
    pub attnum: i16,
    pub reserved: [u16; 3],
    pub hash_lo: u64,
    pub hash_hi: u64,
}

const _: () = assert!(core::mem::size_of::<GranuleColDigest>() == 24);

impl GranuleColDigest {
    pub const WIRE_SIZE: usize = 24;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftGranuleColDigest truncated"));
        }
        Ok(Self {
            attnum: le::i16_at(b, 0),
            reserved: [le::u16_at(b, 2), le::u16_at(b, 4), le::u16_at(b, 6)],
            hash_lo: le::u64_at(b, 8),
            hash_hi: le::u64_at(b, 16),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_i16_at(dst, 0, self.attnum);
        le::put_u16_at(dst, 2, self.reserved[0]);
        le::put_u16_at(dst, 4, self.reserved[1]);
        le::put_u16_at(dst, 6, self.reserved[2]);
        le::put_u64_at(dst, 8, self.hash_lo);
        le::put_u64_at(dst, 16, self.hash_hi);
    }
}

/// 56-byte per-granule state record (`SiftGranuleState`; legacy v1 = first 48 B).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleState {
    pub slot: u32,
    pub flags: u32,
    pub dv_gen: u64,
    pub delta_cut: u64,
    pub hash_lo: u64,
    pub hash_hi: u64,
    pub ndead: u32,
    pub dv_slice: u32,
    pub col_off: u32,
    pub col_count: u32,
}

const _: () = assert!(core::mem::size_of::<GranuleState>() == 56);
