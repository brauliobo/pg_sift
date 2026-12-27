//! `SEC_TID_HASH` (`0x0103`, `TIDH` v2/v3), `SEC_TID_OFFSETS` (`0x0105`),
//! and in-memory sorted `TidDir` matching `src/col/f2/tid/{hash.{h,c},dir.{h,c}}`.

use sift_codec::fmix64;
use sift_host::SiftError;

use crate::{corrupt_data, le};

pub const SIFT_TID_HASH_MAGIC: u32 = 0x4844_4954; // "TIDH"
pub const SIFT_TID_HASH_VER_V2: u16 = 2;
pub const SIFT_TID_HASH_VER_V3: u16 = 3;
pub const SIFT_TID_HASH_V2_LOAD: u32 = 2;
pub const SIFT_TID_HASH_MIN_ROWS: u64 = 4096;
pub const SIFT_TID_HASH_FLAG_RPACK: u16 = 1u16 << 0;

/// 16-byte `SEC_TID_HASH` header (`SiftTidHashHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TidHashHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub log2_buckets: u32,
    pub nrows: u32,
}

const _: () = assert!(core::mem::size_of::<TidHashHdr>() == 16);

impl TidHashHdr {
    pub const WIRE_SIZE: usize = 16;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt_data("SEC_TID_HASH header truncated"));
        }
        Ok(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            flags: le::u16_at(b, 6),
            log2_buckets: le::u32_at(b, 8),
            nrows: le::u32_at(b, 12),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.flags);
        le::put_u32_at(dst, 8, self.log2_buckets);
        le::put_u32_at(dst, 12, self.nrows);
    }
}

/// 8-byte v2 hash slot (`SiftTidHashSlotV2`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TidHashSlotV2 {
    pub row_idx: u32,
    pub fp16: u16,
    pub granule_id: u16,
}

const _: () = assert!(core::mem::size_of::<TidHashSlotV2>() == 8);

impl TidHashSlotV2 {
    pub const WIRE_SIZE: usize = 8;

    pub fn decode(b: &[u8]) -> Self {
        Self {
            row_idx: le::u32_at(b, 0),
            fp16: le::u16_at(b, 4),
            granule_id: le::u16_at(b, 6),
        }
    }

    pub fn encode(self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.row_idx);
        le::put_u16_at(dst, 4, self.fp16);
        le::put_u16_at(dst, 6, self.granule_id);
    }
}

/// 12-byte v3 hash slot for parts with `> 65536` granules (`SiftTidHashSlotV3`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TidHashSlotV3 {
    pub row_idx: u32,
    pub granule_id: u32,
    pub fp16: u16,
    pub pad: u16,
}

const _: () = assert!(core::mem::size_of::<TidHashSlotV3>() == 12);

impl TidHashSlotV3 {
    pub const WIRE_SIZE: usize = 12;

    pub fn decode(b: &[u8]) -> Self {
        Self {
            row_idx: le::u32_at(b, 0),
            granule_id: le::u32_at(b, 4),
            fp16: le::u16_at(b, 8),
            pad: le::u16_at(b, 10),
        }
    }

    pub fn encode(self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.row_idx);
        le::put_u32_at(dst, 4, self.granule_id);
        le::put_u16_at(dst, 8, self.fp16);
        le::put_u16_at(dst, 10, self.pad);
    }
}

/// Exact `ceil(log2(nrows / load))` clamped to `[1, 30]` (`sift_tid_hash_log2`).
#[inline]
pub const fn tid_hash_log2(nrows: u64, load: u32) -> u32 {
    let q = if load == 0 {
        nrows
    } else {
        nrows / (load as u64)
    };
    let l = if q <= 1 {
        1
    } else {
        64 - (q - 1).leading_zeros()
    };
    if l > 30 { 30 } else { l }
}

/// Hash bucket index for `tid` (`sift_tid_hash_bucket`).
#[inline]
pub const fn tid_hash_bucket(tid: u64, log2_buckets: u32) -> u32 {
    (fmix64(tid) >> (64 - log2_buckets)) as u32
}

/// 16-bit fingerprint tag for `tid` (`sift_tid_hash_fp`).
#[inline]
pub const fn tid_hash_fp(tid: u64) -> u16 {
    (fmix64(tid) & 0xFFFF) as u16
}
