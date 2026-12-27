//! PAG2 v2..v9 wire constants, binary-exact headers/descriptors, measure math,
//! varint/zigzag span codecs, and structured cell layout matching
//! `src/col/f2/preagg/{v2.h,v2_compat.h,measure.h,v2_soa.h}`.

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
pub const SIFT_PREAGG_V2_MAX_DIMS: usize = 4;
pub const SIFT_PREAGG_V2_MAX_MEAS: usize = 8;
pub const SIFT_PREAGG_V2_MAX_DIST: usize = 4;
pub const SIFT_PREAGG_V2_MAX_SKETCHES: usize = SIFT_PREAGG_V2_MAX_MEAS;
pub const SIFT_PREAGG_MAX_DIMS: usize = 16;
pub const SIFT_PREAGG_MAX_MEAS: usize = 16;
pub const SIFT_PREAGG_MAX_DIST: usize = 8;
pub const SIFT_PREAGG_MAX_SKETCHES: usize = SIFT_PREAGG_MAX_MEAS;

pub const SIFT_DERIVED_LEAF_BASE: u16 = 0xFF00;
pub const SIFT_PAG_NBINS: usize = 5;
pub const SIFT_PAG_ENUM_SLOTS: usize = 4;
pub const SIFT_PAG_NULL_PATTERNS: usize = 3;

pub const SIFT_PAG_HAS_FLOAT: u32 = 1 << 0;
pub const SIFT_PAG_HAS_DISTINCT: u32 = 1 << 1;
pub const SIFT_PAG_HAS_MULTIKEY: u32 = 1 << 2;
pub const SIFT_PAG_HAS_PACKED_DIST: u32 = 1 << 3;
pub const SIFT_PAG_HAS_DIM_NULLS: u32 = 1 << 4;
pub const SIFT_PAG_HAS_DIM_NULLS_ZERO: u32 = 1 << 5;
pub const SIFT_PAG_HAS_DIM_NULLS_ANY: u32 = 1 << 6;
pub const SIFT_PAG_NULLS_HAS_ZERO: u16 = 0x8000;
pub const SIFT_PAG_NULLS_OVERFLOW: u16 = 0x7FFF;

pub use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND,
    SIFT_PCUBE_LIST, SIFT_PCUBE_NULL_GROUPS, SIFT_PCUBE_PER_FACT, SIFT_PCUBE_ROLLUP_ELIDED,
};

pub const SIFT_PM_HAS_NAN: u32 = 1 << 0;
pub const SIFT_PM_HAS_PINF: u32 = 1 << 1;
pub const SIFT_PM_HAS_NINF: u32 = 1 << 2;
pub const SIFT_PM_SUM_OVERFLOW: u32 = 1 << 3;
pub const SIFT_PM_IS_FLOAT: u32 = 1 << 4;
pub const SIFT_PM_IS_NUM64: u32 = 1 << 5;
pub const SIFT_PM_HAS_NONNAN: u32 = 1 << 6;
pub const SIFT_PM_SUM_NEG_ZERO: u32 = 1 << 7;
pub const SIFT_PM_COUNT_SHIFT_MIN: u32 = 8;
pub const SIFT_PM_COUNT_SHIFT_MAX: u32 = 20;
pub const SIFT_PM_COUNT_MASK: u32 = 0x0FFF;
pub const SIFT_PM_EXTREMA_MASK: u32 = u32::MAX << SIFT_PM_COUNT_SHIFT_MIN;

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
pub const SIFT_PDIST_SAT_TOUCHED: u8 = 0x40;
pub const SIFT_PDIST_PATCHED: u8 = 0x80;
pub const SIFT_PDIST_C_ALL_ONE: u8 = 0x01;
pub const SIFT_PDIST_C_FIXED: u8 = 0x02;
pub const SIFT_PDIST_MULT_SAT: u32 = u32::MAX;

pub const SIFT_PAG_DIST_LIST_MAX: usize = 64;
pub const SIFT_PAG_DIST_PACKED_MAX: usize = 8192;
pub const SIFT_PAG_DIST_BM_BITS: usize = 32768;

pub use sift_abi::hash::SIFT_FOLD64;

#[inline]
pub const fn maxalign(v: usize) -> usize {
    (v + 7) & !7
}

#[inline]
pub const fn maxalign_u64(v: u64) -> u64 {
    (v + 7) & !7
}

#[inline]
pub const fn fold64(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(SIFT_FOLD64)
}

#[inline]
pub const fn version_ok(version: u16) -> bool {
    version >= SIFT_PREAGG_V2_VERSION && version <= SIFT_PREAGG_SEEK_VERSION
}

#[inline]
pub const fn version_is_legacy(version: u16) -> bool {
    version >= SIFT_PREAGG_V2_VERSION && version <= SIFT_PREAGG_V2_PACKED_VERSION
}

#[inline]
pub const fn version_is_soa(version: u16) -> bool {
    version == SIFT_PREAGG_SOA_VERSION || version == SIFT_PREAGG_SEEK_VERSION
}

#[inline]
pub const fn version_has_sketches(version: u16) -> bool {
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
pub fn key_hash(nullmask: u16, keys: &[i64], ndims: usize) -> u64 {
    let mut h = fmix64(u64::from(nullmask) + 1);
    for (d, &k) in keys.iter().take(ndims).enumerate() {
        h = fmix64(h ^ (k as u64)).wrapping_add(d as u64);
    }
    h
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

/// Safe checked byte reader mirroring `SiftSpan`.
#[derive(Copy, Clone, Debug)]
pub struct Span<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Span<'a> {
    #[inline]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    pub const fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.pos == self.data.len()
    }

    #[inline]
    pub const fn pos(&self) -> usize {
        self.pos
    }

    #[inline]
    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    #[inline]
    pub fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        if end > self.data.len() {
            return None;
        }
        let s = &self.data[self.pos..end];
        self.pos = end;
        Some(s)
    }

    #[inline]
    pub fn read_u8(&mut self) -> Option<u8> {
        let b = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    #[inline]
    pub fn read_u16_le(&mut self) -> Option<u16> {
        let s = self.take(2)?;
        Some(u16::from_le_bytes([s[0], s[1]]))
    }

    #[inline]
    pub fn read_u32_le(&mut self) -> Option<u32> {
        let s = self.take(4)?;
        Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    #[inline]
    pub fn read_u64_le(&mut self) -> Option<u64> {
        let s = self.take(8)?;
        Some(u64::from_le_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }

    #[inline]
    pub fn read_f64_le(&mut self) -> Option<f64> {
        self.read_u64_le().map(f64::from_bits)
    }

    #[inline(always)]
    pub fn read_varint(&mut self) -> Option<u64> {
        let b = *self.data.get(self.pos)?;
        if b < 0x80 {
            self.pos += 1;
            return Some(u64::from(b));
        }
        let second = *self.data.get(self.pos + 1)?;
        if second < 0x80 {
            self.pos += 2;
            return Some(u64::from(b & 0x7f) | (u64::from(second) << 7));
        }
        let third = *self.data.get(self.pos + 2)?;
        let low =
            u64::from(b & 0x7f) | (u64::from(second & 0x7f) << 7) | (u64::from(third & 0x7f) << 14);
        if third < 0x80 {
            self.pos += 3;
            return Some(low);
        }
        self.read_varint_slow(low)
    }

    #[inline(never)]
    fn read_varint_slow(&mut self, mut x: u64) -> Option<u64> {
        let data = self.data;
        let mut pos = self.pos + 3;
        let mut shift = 21u32;
        while shift < 64 {
            let b = *data.get(pos)?;
            pos += 1;
            x |= u64::from(b & 0x7F) << shift;
            if b < 0x80 {
                self.pos = pos;
                return Some(x);
            }
            shift += 7;
        }
        None
    }

    #[inline(always)]
    pub fn read_varint32(&mut self) -> Option<u32> {
        let v = self.read_varint()?;
        u32::try_from(v).ok()
    }
}

#[inline]
pub fn corrupt(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_index(format!(
        "The pre-aggregate section of a part is damaged: {}",
        msg.into()
    ))
}

/// Dimension kinds (`SiftPreaggDimKind`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum DimKind {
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

impl DimKind {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Int64),
            2 => Some(Self::Dict32),
            3 => Some(Self::NullFlag),
            4 => Some(Self::Month),
            5 => Some(Self::TsDay),
            6 => Some(Self::TsMonth),
            7 => Some(Self::TsMinute),
            8 => Some(Self::TsHour),
            9 => Some(Self::TsWeek),
            10 => Some(Self::TsQuarter),
            11 => Some(Self::TsYear),
            12 => Some(Self::DateDay),
            13 => Some(Self::DateMonth),
            14 => Some(Self::DateMinute),
            15 => Some(Self::DateHour),
            16 => Some(Self::DateWeek),
            17 => Some(Self::DateQuarter),
            18 => Some(Self::DateYear),
            19 => Some(Self::Image32),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_dict(self) -> bool {
        matches!(self, Self::Dict32 | Self::Image32)
    }

    #[inline]
    pub const fn is_unsigned(self) -> bool {
        matches!(self, Self::Dict32 | Self::Image32 | Self::NullFlag)
    }

    #[inline]
    pub const fn is_date_trunc(self) -> bool {
        let v = self as u8;
        v >= Self::DateDay as u8 && v <= Self::DateYear as u8
    }

    #[inline]
    pub const fn is_seek_eligible(self) -> bool {
        matches!(self, Self::Int64 | Self::Dict32 | Self::Image32)
    }
}

/// Measure kinds (`SiftPreaggMeasKind`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum MeasKind {
    Int64 = 1,
    Num64 = 2,
    F4 = 3,
    F8 = 4,
}

impl MeasKind {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Int64),
            2 => Some(Self::Num64),
            3 => Some(Self::F4),
            4 => Some(Self::F8),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_float(self) -> bool {
        matches!(self, Self::F4 | Self::F8)
    }

    #[inline]
    pub const fn default_flags(self) -> u32 {
        match self {
            Self::Int64 => 0,
            Self::Num64 => SIFT_PM_IS_NUM64,
            Self::F4 | Self::F8 => SIFT_PM_IS_FLOAT,
        }
    }
}

/// Sketch kinds (`SiftPreaggSketchKind`).
#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SketchKind {
    Hll32 = 1,
    Hll64 = 2,
    HllBytes = 3,
    Kll = 4,
    KllDate = 5,
    KllTimestamp = 6,
}

impl SketchKind {
    pub const fn from_u16(v: u16) -> Option<Self> {
        match v {
            1 => Some(Self::Hll32),
            2 => Some(Self::Hll64),
            3 => Some(Self::HllBytes),
            4 => Some(Self::Kll),
            5 => Some(Self::KllDate),
            6 => Some(Self::KllTimestamp),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_kll(self) -> bool {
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
    pub const fn is_byte_dir(self) -> bool {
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
    pub const fn group_hdr_wire_size(self) -> usize {
        match self {
            Self::LegacyV2 => PreaggGroupHdr::V2_WIRE_SIZE,
            Self::LegacyRc8 | Self::Compact | Self::Soa => PreaggGroupHdr::WIRE_SIZE,
        }
    }
}

/// 32-byte section header (`SiftPreaggSecHdr`).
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

impl PreaggSecHdr {
    pub const WIRE_SIZE: usize = 32;

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated PAG2 header"));
        }
        let mut sp = Span::new(bytes);
        let magic = sp.read_u32_le().ok_or_else(|| corrupt("header"))?;
        let version = sp.read_u16_le().ok_or_else(|| corrupt("header"))?;
        let ncubes = sp.read_u16_le().ok_or_else(|| corrupt("header"))?;
        let ngranules = sp.read_u32_le().ok_or_else(|| corrupt("header"))?;
        let flags = sp.read_u32_le().ok_or_else(|| corrupt("header"))?;
        let cubes_off = sp.read_u64_le().ok_or_else(|| corrupt("header"))?;
        let dist_off = sp.read_u64_le().ok_or_else(|| corrupt("header"))?;
        Ok(Self {
            magic,
            version,
            ncubes,
            ngranules,
            flags,
            cubes_off,
            dist_off,
        })
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.ncubes.to_le_bytes());
        out.extend_from_slice(&self.ngranules.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.cubes_off.to_le_bytes());
        out.extend_from_slice(&self.dist_off.to_le_bytes());
    }
}

/// 8-byte per-granule dimension NULL pattern summary (`SiftPreaggGranNulls`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggGranNulls {
    pub n: u16,
    pub pat: [u16; SIFT_PAG_NULL_PATTERNS],
}

impl PreaggGranNulls {
    pub const WIRE_SIZE: usize = 8;

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut sp = Span::new(bytes);
        let n = sp.read_u16_le().ok_or_else(|| corrupt("gran nulls"))?;
        let p0 = sp.read_u16_le().ok_or_else(|| corrupt("gran nulls"))?;
        let p1 = sp.read_u16_le().ok_or_else(|| corrupt("gran nulls"))?;
        let p2 = sp.read_u16_le().ok_or_else(|| corrupt("gran nulls"))?;
        Ok(Self {
            n,
            pat: [p0, p1, p2],
        })
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.n.to_le_bytes());
        for &p in &self.pat {
            out.extend_from_slice(&p.to_le_bytes());
        }
    }

    pub fn add_mask(&mut self, mask: u16) {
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

    pub const fn all_have(&self, flags: u32, dim: usize) -> bool {
        if (flags & SIFT_PAG_HAS_DIM_NULLS_ZERO) == 0 || dim >= SIFT_PREAGG_MAX_DIMS {
            return false;
        }
        let cnt = self.n & !SIFT_PAG_NULLS_HAS_ZERO;
        if (self.n & SIFT_PAG_NULLS_HAS_ZERO) != 0 || cnt == 0 || cnt == SIFT_PAG_NULLS_OVERFLOW {
            return false;
        }
        ((self.pat[0] >> dim) & 1) != 0
    }

    pub const fn none_have_mask(&self, flags: u32, dim_mask: u16) -> bool {
        if (flags & SIFT_PAG_HAS_DIM_NULLS_ANY) == 0 || self.n == 0 {
            return false;
        }
        (self.pat[1] & dim_mask) == 0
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

impl PreaggSketchSpec {
    pub const WIRE_SIZE: usize = 8;

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut sp = Span::new(bytes);
        Ok(Self {
            leaf: sp.read_u16_le().ok_or_else(|| corrupt("sketch spec"))?,
            kind: sp.read_u16_le().ok_or_else(|| corrupt("sketch spec"))?,
            k: sp.read_u16_le().ok_or_else(|| corrupt("sketch spec"))?,
            pad: sp.read_u16_le().ok_or_else(|| corrupt("sketch spec"))?,
        })
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.leaf.to_le_bytes());
        out.extend_from_slice(&self.kind.to_le_bytes());
        out.extend_from_slice(&self.k.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
    }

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
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggSketchRef {
    pub off: u32,
    pub len: u32,
}

impl PreaggSketchRef {
    pub const WIRE_SIZE: usize = 8;

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut sp = Span::new(bytes);
        Ok(Self {
            off: sp.read_u32_le().ok_or_else(|| corrupt("sketch ref"))?,
            len: sp.read_u32_le().ok_or_else(|| corrupt("sketch ref"))?,
        })
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.off.to_le_bytes());
        out.extend_from_slice(&self.len.to_le_bytes());
    }
}

/// 8-byte distinct set reference (`SiftPreaggDistRef`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggDistRef {
    pub off: u32,
    pub len: u16,
    pub mode: u8,
    pub count: u8,
}

impl PreaggDistRef {
    pub const WIRE_SIZE: usize = 8;

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut sp = Span::new(bytes);
        Ok(Self {
            off: sp.read_u32_le().ok_or_else(|| corrupt("dist ref"))?,
            len: sp.read_u16_le().ok_or_else(|| corrupt("dist ref"))?,
            mode: sp.read_u8().ok_or_else(|| corrupt("dist ref"))?,
            count: sp.read_u8().ok_or_else(|| corrupt("dist ref"))?,
        })
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.off.to_le_bytes());
        out.extend_from_slice(&self.len.to_le_bytes());
        out.push(self.mode);
        out.push(self.count);
    }

    #[inline]
    pub const fn base_mode(&self) -> u8 {
        self.mode & SIFT_PDIST_MODE_MASK
    }

    #[inline]
    pub const fn is_integer_mode(mode: u8) -> bool {
        matches!(
            mode & SIFT_PDIST_MODE_MASK,
            SIFT_PDIST_I64_LIST
                | SIFT_PDIST_I64_DELTA
                | SIFT_PDIST_I64_FIXED
                | SIFT_PDIST_INLINE_I64
                | SIFT_PDIST_I64_DELTA_C
                | SIFT_PDIST_I64_COUNTED
        )
    }

    #[inline]
    pub const fn is_inline_mode(mode: u8) -> bool {
        matches!(
            mode & SIFT_PDIST_MODE_MASK,
            SIFT_PDIST_INLINE_I64 | SIFT_PDIST_INLINE_U32
        )
    }
}

/// 24-byte option bucket counts (`SiftPreaggBins`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PreaggBins {
    pub n: [u32; SIFT_PAG_NBINS],
    pub pad: u32,
}

impl PreaggBins {
    pub const WIRE_SIZE: usize = 24;

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut sp = Span::new(bytes);
        let mut n = [0u32; SIFT_PAG_NBINS];
        for slot in &mut n {
            *slot = sp.read_u32_le().ok_or_else(|| corrupt("bins"))?;
        }
        let pad = sp.read_u32_le().ok_or_else(|| corrupt("bins"))?;
        Ok(Self { n, pad })
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        for &v in &self.n {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&self.pad.to_le_bytes());
    }

    #[inline]
    pub fn is_nonzero(&self) -> bool {
        self.n.iter().any(|&v| v != 0)
    }

    #[inline]
    pub fn bin_f8(cut: [f64; 2], v: f64) -> usize {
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
    pub fn bin_i64(cut: [f64; 2], v: i64) -> usize {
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
        let mut sp = Span::new(bytes);
        let mut hash = [0u64; SIFT_PAG_ENUM_SLOTS];
        let mut cnt = [0u32; SIFT_PAG_ENUM_SLOTS];
        for h in &mut hash {
            *h = sp.read_u64_le().ok_or_else(|| corrupt("elem enum"))?;
        }
        for c in &mut cnt {
            *c = sp.read_u32_le().ok_or_else(|| corrupt("elem enum"))?;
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

pub use cube::{
    PreaggCell, PreaggCubeDesc, PreaggGroupHdr, detect_wire_layout, v5_layout_from_span,
};
pub use measure::PreaggMeasure;
