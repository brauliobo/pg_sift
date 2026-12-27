//! `SEC_AGG_TOTALS` (`0x0216`, `AGT1` v1) precomputed per-granule and per-part
//! 128-bit aggregate totals matching `src/col/f2/part/agg_totals.{h,c}`.

use sift_host::SiftError;

use crate::{corrupt_data, le};

pub const SIFT_AGG_TOTALS_MAGIC: u32 = 0x4147_5431; // "AGT1"
pub const SIFT_AGG_TOTALS_VERSION: u16 = 1;

pub const SIFT_AGGTOT_F_HAS_EXC: u8 = 1u8 << 0;
pub const SIFT_AGGTOT_F_HAS_MINMAX: u8 = 1u8 << 1;
pub const SIFT_AGGTOT_F_OVERFLOW: u8 = 1u8 << 2;

/// 16-byte `SEC_AGG_TOTALS` header (`SiftAggTotalsHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AggTotalsHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
    pub ngranules: u32,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<AggTotalsHdr>() == 16);

impl AggTotalsHdr {
    pub const WIRE_SIZE: usize = 16;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt_data("SEC_AGG_TOTALS header truncated"));
        }
        Ok(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            ncols: le::u16_at(b, 6),
            ngranules: le::u32_at(b, 8),
            flags: le::u32_at(b, 12),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.ncols);
        le::put_u32_at(dst, 8, self.ngranules);
        le::put_u32_at(dst, 12, self.flags);
    }
}

/// 64-byte per-column totals descriptor (`SiftAggTotalsCol`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AggTotalsCol {
    pub leaf: u16,
    pub kind: u8,
    pub flags: u8,
    pub scale: i32,
    pub sums_off: u64,
    pub nn: u64,
    pub sum_lo: u64,
    pub sum_hi: i64,
    pub min: i64,
    pub max: i64,
    pub sums_crc: u32,
    pub reserved: u32,
}

const _: () = assert!(core::mem::size_of::<AggTotalsCol>() == 64);

impl AggTotalsCol {
    pub const WIRE_SIZE: usize = 64;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt_data("SiftAggTotalsCol truncated"));
        }
        Ok(Self {
            leaf: le::u16_at(b, 0),
            kind: b[2],
            flags: b[3],
            scale: le::i32_at(b, 4),
            sums_off: le::u64_at(b, 8),
            nn: le::u64_at(b, 16),
            sum_lo: le::u64_at(b, 24),
            sum_hi: le::i64_at(b, 32),
            min: le::i64_at(b, 40),
            max: le::i64_at(b, 48),
            sums_crc: le::u32_at(b, 56),
            reserved: le::u32_at(b, 60),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u16_at(dst, 0, self.leaf);
        dst[2] = self.kind;
        dst[3] = self.flags;
        le::put_i32_at(dst, 4, self.scale);
        le::put_u64_at(dst, 8, self.sums_off);
        le::put_u64_at(dst, 16, self.nn);
        le::put_u64_at(dst, 24, self.sum_lo);
        le::put_i64_at(dst, 32, self.sum_hi);
        le::put_i64_at(dst, 40, self.min);
        le::put_i64_at(dst, 48, self.max);
        le::put_u32_at(dst, 56, self.sums_crc);
        le::put_u32_at(dst, 60, self.reserved);
    }
}

/// 16-byte per-granule signed 128-bit sum (`SiftGranSum`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranSum {
    pub lo: u64,
    pub hi: i64,
}

const _: () = assert!(core::mem::size_of::<GranSum>() == 16);

impl GranSum {
    pub const WIRE_SIZE: usize = 16;

    #[inline]
    pub const fn from_i128(v: i128) -> Self {
        Self {
            lo: v as u64,
            hi: (v >> 64) as i64,
        }
    }

    #[inline]
    pub const fn to_i128(self) -> i128 {
        ((self.hi as i128) << 64) | (self.lo as i128)
    }

    pub fn decode(b: &[u8]) -> Self {
        Self {
            lo: le::u64_at(b, 0),
            hi: le::i64_at(b, 8),
        }
    }

    pub fn encode(self, dst: &mut [u8]) {
        le::put_u64_at(dst, 0, self.lo);
        le::put_i64_at(dst, 8, self.hi);
    }
}

/// Checked signed 128-bit addition matching `sift_agg_totals_i128_add`.
#[inline]
pub fn i128_add_checked(lo: &mut u64, hi: &mut i64, blo: u64, bhi: i64) -> bool {
    let a = ((*hi as i128) << 64) | (*lo as i128);
    let b = ((bhi as i128) << 64) | (blo as i128);
    match a.checked_add(b) {
        Some(sum) => {
            *lo = sum as u64;
            *hi = (sum >> 64) as i64;
            true
        }
        None => false,
    }
}
