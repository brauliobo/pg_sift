//! PAG2 v2..v9 wire constants, binary-exact headers/descriptors, measure math,
//! varint/zigzag span codecs, and structured cell layout matching
//! `src/col/f2/preagg/{v2.h,v2_compat.h,measure.h,v2_soa.h}`.

use sift_abi::bytes::ByteReader;
use sift_codec::fmix64;
use sift_host::SiftError;

pub const SIFT_PREAGG_MAGIC: u32 = 0x3247_4150; // "PAG2"
pub const SIFT_PREAGG_V2_VERSION: u16 = 2;
pub const SIFT_PREAGG_V2_SKETCH_VERSION: u16 = 3;
pub const SIFT_PREAGG_V2_PACKED_VERSION: u16 = 4;
pub const SIFT_PREAGG_VERSION: u16 = 5;
pub const SIFT_PREAGG_SKETCH_VERSION: u16 = 6;
pub const SIFT_PREAGG_PACKED_VERSION: u16 = 7;
pub const SIFT_PREAGG_SOA_VERSION: u16 = 8;
pub const SIFT_PREAGG_SEEK_VERSION: u16 = 9;

pub const SIFT_PREAGG_MAX_CUBES: usize = 48;
pub(crate) const SIFT_PREAGG_V2_MAX_DIMS: usize = 4;
pub(crate) const SIFT_PREAGG_V2_MAX_MEAS: usize = 8;
pub(crate) const SIFT_PREAGG_V2_MAX_DIST: usize = 4;
pub(crate) const SIFT_PREAGG_V2_MAX_SKETCHES: usize = SIFT_PREAGG_V2_MAX_MEAS;
pub const SIFT_PREAGG_MAX_DIMS: usize = 16;
pub const SIFT_PREAGG_MAX_MEAS: usize = 16;
pub const SIFT_PREAGG_MAX_DIST: usize = 8;
pub const SIFT_PREAGG_MAX_SKETCHES: usize = SIFT_PREAGG_MAX_MEAS;

pub const SIFT_DERIVED_LEAF_BASE: u16 = 0xFF00;
pub const SIFT_PAG_NBINS: usize = 5;
pub const SIFT_PAG_ENUM_SLOTS: usize = 4;
pub(crate) const SIFT_PAG_NULL_PATTERNS: usize = 3;

pub const SIFT_PAG_HAS_PACKED_DIST: u32 = 1 << 3;
pub const SIFT_PAG_HAS_DIM_NULLS: u32 = 1 << 4;
pub const SIFT_PAG_HAS_DIM_NULLS_ZERO: u32 = 1 << 5;
pub const SIFT_PAG_HAS_DIM_NULLS_ANY: u32 = 1 << 6;
pub const SIFT_PAG_NULLS_HAS_ZERO: u16 = 0x8000;

pub use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND, SIFT_PCUBE_LIST,
    SIFT_PCUBE_NULL_GROUPS, SIFT_PCUBE_PER_FACT, SIFT_PCUBE_ROLLUP_ELIDED,
};

pub const SIFT_PM_HAS_NAN: u32 = 1 << 0;
pub const SIFT_PM_HAS_PINF: u32 = 1 << 1;
pub const SIFT_PM_HAS_NINF: u32 = 1 << 2;
pub const SIFT_PM_SUM_OVERFLOW: u32 = 1 << 3;
pub const SIFT_PM_IS_FLOAT: u32 = 1 << 4;
pub const SIFT_PM_IS_NUM64: u32 = 1 << 5;
pub(crate) const SIFT_PM_HAS_NONNAN: u32 = 1 << 6;
pub(crate) const SIFT_PM_SUM_NEG_ZERO: u32 = 1 << 7;
pub(crate) const SIFT_PM_COUNT_SHIFT_MIN: u32 = 8;
pub(crate) const SIFT_PM_COUNT_SHIFT_MAX: u32 = 20;
pub(crate) const SIFT_PM_COUNT_MASK: u32 = 0x0FFF;
pub(crate) const SIFT_PM_EXTREMA_MASK: u32 = u32::MAX << SIFT_PM_COUNT_SHIFT_MIN;

pub const SIFT_PGRP_DIST_OVERFLOW: u8 = 1 << 0;

pub const SIFT_PDIST_EMPTY: u8 = 0;
pub const SIFT_PDIST_DICT_BM: u8 = 1;
pub const SIFT_PDIST_U32_LIST: u8 = 2;
pub const SIFT_PDIST_I64_LIST: u8 = 3;
pub const SIFT_PDIST_OVERFLOW: u8 = 4;
pub const SIFT_PDIST_I64_DELTA: u8 = 5;
pub const SIFT_PDIST_I64_FIXED: u8 = 6;
pub const SIFT_PDIST_INLINE_I64: u8 = 7;
pub const SIFT_PDIST_INLINE_U32: u8 = 8;
pub const SIFT_PDIST_I64_DELTA_C: u8 = 9;
pub const SIFT_PDIST_I64_COUNTED: u8 = 10;
pub const SIFT_PDIST_MODE_MASK: u8 = 0x0F;
pub(crate) const SIFT_PDIST_SAT_TOUCHED: u8 = 0x40;
pub const SIFT_PDIST_PATCHED: u8 = 0x80;
pub const SIFT_PDIST_C_ALL_ONE: u8 = 0x01;
pub const SIFT_PDIST_C_FIXED: u8 = 0x02;
pub(crate) const SIFT_PDIST_MULT_SAT: u32 = u32::MAX;

pub const SIFT_PAG_DIST_LIST_MAX: usize = 64;
pub const SIFT_PAG_DIST_PACKED_MAX: usize = 8192;
pub const SIFT_PAG_DIST_BM_BITS: usize = 32768;

pub use sift_abi::hash::SIFT_FOLD64;

#[inline]
pub(crate) const fn maxalign_u64(v: u64) -> u64 {
    (v + 7) & !7
}

#[inline]
pub(crate) const fn fold64(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(SIFT_FOLD64)
}

#[inline]
pub(crate) const fn version_ok(version: u16) -> bool {
    version >= SIFT_PREAGG_V2_VERSION && version <= SIFT_PREAGG_SEEK_VERSION
}

#[inline]
pub(crate) const fn version_is_legacy(version: u16) -> bool {
    version >= SIFT_PREAGG_V2_VERSION && version <= SIFT_PREAGG_V2_PACKED_VERSION
}

#[inline]
pub(crate) const fn version_is_soa(version: u16) -> bool {
    version == SIFT_PREAGG_SOA_VERSION || version == SIFT_PREAGG_SEEK_VERSION
}

#[inline]
pub(crate) const fn version_has_sketches(version: u16) -> bool {
    (version >= SIFT_PREAGG_V2_SKETCH_VERSION && version <= SIFT_PREAGG_V2_PACKED_VERSION)
        || version >= SIFT_PREAGG_SKETCH_VERSION
}

/// 64-bit 2-hash Bloom bitmask for Format 2.5 v9 leading-dimension seek blocks
/// (`sift_soa_lead_bloom_bits`).
#[inline]
pub const fn lead_bloom_bits(key: i64) -> u64 {
    let h = fmix64(key as u64);
    (1u64 << (h & 63)) | (1u64 << ((h >> 32) & 63))
}

#[inline]
pub fn enum_hash(bytes: &[u8]) -> u64 {
    let mut h = fmix64((bytes.len() as u64).wrapping_add(1));
    for &b in bytes {
        h = fold64(h, u64::from(b));
    }
    fmix64(h) | 1
}

#[inline]
pub fn key_cmp(xnull: u16, x: &[i64], ynull: u16, y: &[i64], ndims: usize) -> core::cmp::Ordering {
    if xnull != ynull {
        return xnull.cmp(&ynull);
    }
    for d in 0..ndims {
        if x[d] != y[d] {
            return x[d].cmp(&y[d]);
        }
    }
    core::cmp::Ordering::Equal
}

pub use sift_abi::align::pad8;
pub use sift_abi::varint::{put_varint, unzigzag, varint_len, zigzag};

#[inline]
pub(crate) fn corrupt(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_index(format!("The pre-aggregate section of a part is damaged: {}", msg.into()))
}

sift_abi::int_enum! {
    /// Dimension kinds (`SiftPreaggDimKind`).
    #[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
    pub enum DimKind : u8 => from_u8 {
        Int64 = 1,
        Dict32 = 2,
        NullFlag = 3,
        Month = 4,
        TsDay = 5,
        TsMonth = 6,
        TsMinute = 7,
        TsHour = 8,
        TsWeek = 9,
        TsQuarter = 10,
        TsYear = 11,
        DateDay = 12,
        DateMonth = 13,
        DateMinute = 14,
        DateHour = 15,
        DateWeek = 16,
        DateQuarter = 17,
        DateYear = 18,
        Image32 = 19,
    }
}

impl DimKind {
    #[inline]
    pub(crate) const fn is_dict(self) -> bool {
        matches!(self, Self::Dict32 | Self::Image32)
    }

    #[inline]
    pub const fn is_unsigned(self) -> bool {
        matches!(self, Self::Dict32 | Self::Image32 | Self::NullFlag)
    }

    #[inline]
    pub(crate) const fn is_date_trunc(self) -> bool {
        let v = self as u8;
        v >= Self::DateDay as u8 && v <= Self::DateYear as u8
    }

    #[inline]
    pub(crate) const fn is_seek_eligible(self) -> bool {
        matches!(self, Self::Int64 | Self::Dict32 | Self::Image32)
    }
}

sift_abi::int_enum! {
    /// Measure kinds (`SiftPreaggMeasKind`).
    #[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
    pub enum MeasKind : u8 => from_u8 {
        Int64 = 1,
        Num64 = 2,
        F4 = 3,
        F8 = 4,
    }
}

impl MeasKind {
    #[inline]
    pub(crate) const fn is_float(self) -> bool {
        matches!(self, Self::F4 | Self::F8)
    }

    #[inline]
    pub(crate) const fn default_flags(self) -> u32 {
        match self {
            Self::Int64 => 0,
            Self::Num64 => SIFT_PM_IS_NUM64,
            Self::F4 | Self::F8 => SIFT_PM_IS_FLOAT,
        }
    }
}

sift_abi::int_enum! {
    /// Sketch kinds (`SiftPreaggSketchKind`).
    #[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
    pub enum SketchKind : u16 => from_u16 {
        Hll32 = 1,
        Hll64 = 2,
        HllBytes = 3,
        Kll = 4,
        KllDate = 5,
        KllTimestamp = 6,
    }
}

impl SketchKind {
    #[inline]
    pub(crate) const fn is_kll(self) -> bool {
        (self as u16) >= Self::Kll as u16
    }
}

/// Wire layout discriminated from `SiftPreaggSecHdr` + cube directory stride (`SiftPreaggWireLayout`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum WireLayout {
    LegacyV2,
    LegacyRc8,
    Compact,
    Soa,
}

impl WireLayout {
    #[inline]
    pub(crate) const fn is_byte_dir(self) -> bool {
        matches!(self, Self::Compact | Self::Soa)
    }

    #[inline]
    pub const fn cube_desc_wire_size(self) -> usize {
        match self {
            Self::LegacyV2 => PreaggCubeDesc::V2_WIRE_SIZE,
            Self::LegacyRc8 | Self::Compact | Self::Soa => PreaggCubeDesc::WIRE_SIZE,
        }
    }

    #[inline]
    pub(crate) const fn group_hdr_wire_size(self) -> usize {
        match self {
            Self::LegacyV2 => PreaggGroupHdr::V2_WIRE_SIZE,
            Self::LegacyRc8 | Self::Compact | Self::Soa => PreaggGroupHdr::WIRE_SIZE,
        }
    }
}

/// 32-byte section header (`SiftPreaggSecHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggSecHdr {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub ngranules: u32,
    pub flags: u32,
    pub cubes_off: u64,
    pub dist_off: u64,
}

sift_f2_wire::impl_seq_wire_codec!(vec_encode_into PreaggSecHdr, 32, {
    magic,
    version,
    ncubes,
    ngranules,
    flags,
    cubes_off,
    dist_off,
});

/// 8-byte per-granule dimension NULL pattern summary (`SiftPreaggGranNulls`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggGranNulls {
    pub n: u16,
    pub pat: [u16; SIFT_PAG_NULL_PATTERNS],
}

impl PreaggGranNulls {
    pub const WIRE_SIZE: usize = 8;

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.n.to_le_bytes());
        for &p in &self.pat {
            out.extend_from_slice(&p.to_le_bytes());
        }
    }

    pub(crate) fn add_mask(&mut self, mask: u16) {
        self.pat[1] |= mask;
        if mask == 0 {
            self.n |= SIFT_PAG_NULLS_HAS_ZERO;
            self.pat[0] = 0;
            return;
        }
        if (self.n & SIFT_PAG_NULLS_HAS_ZERO) != 0 {
            return;
        }
        if (self.n & !SIFT_PAG_NULLS_HAS_ZERO) == 0 {
            self.pat[0] = mask;
            self.n = 1;
        } else {
            self.pat[0] &= mask;
        }
    }
}

/// 8-byte sketch spec (`SiftPreaggSketchSpec`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggSketchSpec {
    pub leaf: u16,
    pub kind: u16,
    pub k: u16,
    pub pad: u16,
}

sift_f2_wire::impl_seq_wire_codec!(vec_encode_into PreaggSketchSpec, 8, { leaf, kind, k, pad });

impl PreaggSketchSpec {
    pub fn is_valid(&self, ncols: usize) -> bool {
        if usize::from(self.leaf) >= ncols {
            return false;
        }
        let Some(kind) = SketchKind::from_u16(self.kind) else {
            return false;
        };
        if kind.is_kll() {
            self.k >= sift_sketches::KLL_K_MIN && self.k <= sift_sketches::KLL_K_MAX
        } else {
            self.k == 0
        }
    }
}

/// 8-byte sketch reference (`SiftPreaggSketchRef`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggSketchRef {
    pub off: u32,
    pub len: u32,
}

sift_f2_wire::impl_seq_wire_codec!(vec_encode_into PreaggSketchRef, 8, { off, len });

/// 8-byte distinct set reference (`SiftPreaggDistRef`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggDistRef {
    pub off: u32,
    pub len: u16,
    pub mode: u8,
    pub count: u8,
}

sift_f2_wire::impl_seq_wire_codec!(vec_encode_into PreaggDistRef, 8, { off, len, mode, count });

impl PreaggDistRef {
    #[inline]
    pub(crate) const fn base_mode(&self) -> u8 {
        self.mode & SIFT_PDIST_MODE_MASK
    }
}

/// 24-byte option bucket counts (`SiftPreaggBins`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggBins {
    pub n: [u32; SIFT_PAG_NBINS],
    pub pad: u32,
}

sift_f2_wire::impl_seq_wire_codec!(vec_encode_into PreaggBins, 24, { n, pad });

impl PreaggBins {
    #[inline]
    pub(crate) fn is_nonzero(&self) -> bool {
        self.n.iter().any(|&v| v != 0)
    }

    #[inline]
    pub(crate) fn bin_f8(cut: [f64; 2], v: f64) -> usize {
        if v.is_nan() || v > cut[1] {
            4
        } else if v == cut[1] {
            3
        } else if v > cut[0] {
            2
        } else if v == cut[0] {
            1
        } else {
            0
        }
    }

    #[inline]
    pub(crate) fn bin_i64(cut: [f64; 2], v: i64) -> usize {
        let c0 = cut[0] as i64;
        let c1 = cut[1] as i64;
        if v > c1 {
            4
        } else if v == c1 {
            3
        } else if v > c0 {
            2
        } else if v == c0 {
            1
        } else {
            0
        }
    }
}

/// 48-byte per-fact element enum summary (`SiftPreaggElemEnum`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggElemEnum {
    pub hash: [u64; SIFT_PAG_ENUM_SLOTS],
    pub cnt: [u32; SIFT_PAG_ENUM_SLOTS],
}

impl PreaggElemEnum {
    pub const WIRE_SIZE: usize = 48;

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut sp = ByteReader::new(bytes);
        let mut hash = [0u64; SIFT_PAG_ENUM_SLOTS];
        let mut cnt = [0u32; SIFT_PAG_ENUM_SLOTS];
        for h in &mut hash {
            *h = sp.read::<u64>().ok_or_else(|| corrupt("elem enum"))?;
        }
        for c in &mut cnt {
            *c = sp.read::<u32>().ok_or_else(|| corrupt("elem enum"))?;
        }
        Ok(Self { hash, cnt })
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        for &h in &self.hash {
            out.extend_from_slice(&h.to_le_bytes());
        }
        for &c in &self.cnt {
            out.extend_from_slice(&c.to_le_bytes());
        }
    }
}

pub mod cube;
pub mod measure;

pub use cube::{PreaggCell, PreaggCubeDesc, PreaggGroupHdr, detect_wire_layout};
pub use measure::PreaggMeasure;

#[cfg(test)]
mod tests {
    use super::PreaggBins;
    use std::cmp::Ordering;

    fn pg_cmp(a: f64, b: f64) -> Ordering {
        if a.is_nan() {
            if b.is_nan() { Ordering::Equal } else { Ordering::Greater }
        } else if b.is_nan() {
            Ordering::Less
        } else if a < b {
            Ordering::Less
        } else if a > b {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    }

    fn bin_rep_f8(cut: [f64; 2], b: usize) -> f64 {
        match b {
            0 => f64::NEG_INFINITY,
            1 => cut[0],
            2 => cut[0] + (cut[1] - cut[0]) * 0.5,
            3 => cut[1],
            _ => f64::INFINITY,
        }
    }

    fn bin_rep_i64(cut: [f64; 2], b: usize) -> i64 {
        let (c0, c1) = (cut[0] as i64, cut[1] as i64);
        match b {
            0 => c0 - 1,
            1 => c0,
            2 => c0 + 1,
            3 => c1,
            _ => c1 + 1,
        }
    }

    fn check_ops(cmp_v: Ordering, cmp_rep: Ordering) {
        for op in 0..6 {
            let eval = |c: Ordering| match op {
                0 => c == Ordering::Less,
                1 => c != Ordering::Greater,
                2 => c == Ordering::Equal,
                3 => c != Ordering::Equal,
                4 => c == Ordering::Greater,
                _ => c != Ordering::Less,
            };
            assert_eq!(eval(cmp_v), eval(cmp_rep));
        }
    }

    #[test]
    fn bin_f8_and_i64_match_representatives() {
        let cut = [6.0, 8.0];
        let zero = [-0.5, 0.0];
        let icut = [2.0, 5.0];
        let edges = [
            f64::NEG_INFINITY,
            -1e308,
            5.999_999_999,
            6.0,
            6.000_000_001,
            7.0,
            7.999_999,
            8.0,
            8.000_000_1,
            1e308,
            f64::INFINITY,
            f64::NAN,
            -0.0,
            0.0,
        ];
        assert_eq!(PreaggBins::bin_f8(cut, 5.0), 0);
        assert_eq!(PreaggBins::bin_f8(cut, 6.0), 1);
        assert_eq!(PreaggBins::bin_f8(cut, 7.0), 2);
        assert_eq!(PreaggBins::bin_f8(cut, 8.0), 3);
        assert_eq!(PreaggBins::bin_f8(cut, 9.0), 4);
        assert_eq!(PreaggBins::bin_f8(cut, f64::NAN), 4);
        assert_eq!(PreaggBins::bin_f8(zero, -0.0), 3);
        assert_eq!(PreaggBins::bin_f8(zero, 0.0), 3);
        assert_eq!((1..=6).map(|v| PreaggBins::bin_i64(icut, v)).collect::<Vec<_>>(), vec![0, 1, 2, 2, 3, 4]);

        let check_f8 = |c: [f64; 2], v: f64| {
            let b = PreaggBins::bin_f8(c, v);
            let rep = bin_rep_f8(c, b);
            assert_eq!(PreaggBins::bin_f8(c, rep), b);
            for &edge in &c {
                check_ops(pg_cmp(v, edge), pg_cmp(rep, edge));
            }
        };
        for &v in &edges {
            check_f8(cut, v);
            check_f8(zero, v);
        }
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..200_000 {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            check_f8(cut, ((state >> 40) as i64) as f64 / 65_536.0);
            let v = ((state >> 59) as i64) - 8;
            let rep = bin_rep_i64(icut, PreaggBins::bin_i64(icut, v));
            for &edge in &icut {
                check_ops(v.cmp(&(edge as i64)), rep.cmp(&(edge as i64)));
            }
        }
    }
}
