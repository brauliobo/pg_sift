//! Granule zone-map verdict (`ZoneVerdict`), `SiftZone` wire codec, and
//! `PullPrune` predicate-pushdown engine combining `MinMaxZone`/`SiftZone`,
//! `SEC_TIME_DAYMASK`, `SEC_KEY_MARKS` ver 1/2 (granule + 256-row subgranule
//! frame pruning), and `SKP2` skip indexes matching
//! `src/col/f2/{zone_verdict.c,prune.c,pull_prune.{h,c}}`.

use sift_host::SiftError;

use crate::{corrupt, le};

pub use sift_abi::format::{
    SIFT_ZONE_ALL_INT_EXACT, SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_KEY_ALL_ABSENT,
    SIFT_ZONE_KEY_ALL_PRESENT, SIFT_ZONE_KEY_EXACT, SIFT_ZONE_NONE, SIFT_ZONE_PROMO,
    SIFT_ZONE_PROMO_EXC,
};

/// 16-byte exception summary entry (`SEC_VARIANT_EXC`, `SiftVariantExcSummary`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftVariantExcSummary {
    pub granule: u32,
    pub col: u16,
    pub class_flags: u16,
    pub n_entries: u32,
    pub pad2: u32,
}

const _: () = assert!(core::mem::size_of::<SiftVariantExcSummary>() == 16);

impl SiftVariantExcSummary {
    pub const WIRE_SIZE: usize = 16;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftVariantExcSummary truncated"));
        }
        Ok(Self {
            granule: le::u32_at(b, 0),
            col: le::u16_at(b, 4),
            class_flags: le::u16_at(b, 6),
            n_entries: le::u32_at(b, 8),
            pad2: le::u32_at(b, 12),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.granule);
        le::put_u16_at(dst, 4, self.col);
        le::put_u16_at(dst, 6, self.class_flags);
        le::put_u32_at(dst, 8, self.n_entries);
        le::put_u32_at(dst, 12, self.pad2);
    }
}

/// 24-byte per-(column, granule) zone map entry (`SEC_ZONES`, `SiftZone`).
///
/// The raw 64-bit `min_raw`/`max_raw` fields hold either little-endian `i64`
/// (integer columns) or IEEE-754 `f64` bits (when `SIFT_ZONE_FLOAT` is set).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftZone {
    pub min_raw: i64,
    pub max_raw: i64,
    pub nnull: u32,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<SiftZone>() == 24);

impl SiftZone {
    pub const WIRE_SIZE: usize = 24;

    #[inline]
    pub const fn min_i64(&self) -> i64 {
        self.min_raw
    }

    #[inline]
    pub const fn max_i64(&self) -> i64 {
        self.max_raw
    }

    #[inline]
    pub const fn min_f64(&self) -> f64 {
        f64::from_bits(self.min_raw as u64)
    }

    #[inline]
    pub const fn max_f64(&self) -> f64 {
        f64::from_bits(self.max_raw as u64)
    }

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftZone truncated"));
        }
        Ok(Self {
            min_raw: le::i64_at(b, 0),
            max_raw: le::i64_at(b, 8),
            nnull: le::u32_at(b, 16),
            flags: le::u32_at(b, 20),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_i64_at(dst, 0, self.min_raw);
        le::put_i64_at(dst, 8, self.max_raw);
        le::put_u32_at(dst, 16, self.nnull);
        le::put_u32_at(dst, 20, self.flags);
    }
}

/// Encodes per-column zone slices (`[col][granule]`) into `SEC_ZONES` bytes.
pub fn encode_zones(cols: &[&[SiftZone]]) -> Vec<u8> {
    let total: usize = cols.iter().map(|c| c.len() * SiftZone::WIRE_SIZE).sum();
    let mut out = vec![0u8; total];
    let mut off = 0usize;
    for col in cols {
        for z in *col {
            z.encode(&mut out[off..off + SiftZone::WIRE_SIZE]);
            off += SiftZone::WIRE_SIZE;
        }
    }
    out
}

/// Decodes one column's `ngranules` `SiftZone` entries from bytes.
pub fn decode_zones(bytes: &[u8], ngranules: u32) -> Result<Vec<SiftZone>, SiftError> {
    let need = (ngranules as usize) * SiftZone::WIRE_SIZE;
    if bytes.len() < need {
        return Err(corrupt("SEC_ZONES slice truncated"));
    }
    let mut out = Vec::with_capacity(ngranules as usize);
    for g in 0..(ngranules as usize) {
        let off = g * SiftZone::WIRE_SIZE;
        out.push(SiftZone::decode(&bytes[off..off + SiftZone::WIRE_SIZE])?);
    }
    Ok(out)
}

/// Three-valued granule pruning verdict (`ZoneVerdict`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ZoneVerdict {
    /// Every row in the granule satisfies the predicate (skip chunk evaluation).
    AllMatch,
    /// Zero rows in the granule can satisfy the predicate (skip granule I/O).
    AllSkip,
    /// Some rows may satisfy the predicate (must evaluate granule).
    Partial,
}
