//! `SEC_AGG_TOTALS` (`0x0216`, `AGT1` v1) precomputed per-granule and per-part
//! 128-bit aggregate totals matching `src/col/f2/part/agg_totals.{h,c}`.

use crate::le;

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
}

sift_f2_wire::impl_seq_wire_codec!(infallible_encode AggTotalsHdr, AggTotalsHdr::WIRE_SIZE, {
    magic,
    version,
    ncols,
    ngranules,
    flags,
});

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
}

sift_f2_wire::impl_seq_wire_codec!(infallible_encode AggTotalsCol, AggTotalsCol::WIRE_SIZE, {
    leaf,
    kind,
    flags,
    scale,
    sums_off,
    nn,
    sum_lo,
    sum_hi,
    min,
    max,
    sums_crc,
    reserved,
});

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
        Self { lo: v as u64, hi: (v >> 64) as i64 }
    }

    #[inline]
    pub const fn to_i128(self) -> i128 {
        ((self.hi as i128) << 64) | (self.lo as i128)
    }

    pub fn decode(b: &[u8]) -> Self {
        Self { lo: le::u64_at(b, 0), hi: le::i64_at(b, 8) }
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
