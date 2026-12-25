//! `SEC_DYN_JSONB` constants, zone map, bloom skip helpers, and shared types
//! matching `src/col/shred/dyn.h` and `src/col/shred/dyn_int.h`.

use sift_abi::hash::fmix64;
pub const SIFT_DYN_MAGIC: u32 = 0x5346_444A; // "SFDJ"
pub const SIFT_DYN_VERSION: u16 = 1;
pub const SIFT_DYN_SUBCOL_DEFAULT: u32 = 256;
pub const SIFT_DYN_DEFAULT_GRAN_ROWS: u32 = 1024;
pub const SIFT_DYN_BLOB_THRESHOLD: u32 = 4096;

pub const SIFT_DYN_Z_HAS_INT: u16 = 1 << 0;
pub const SIFT_DYN_Z_HAS_FLOAT: u16 = 1 << 1;
pub const SIFT_DYN_Z_HAS_STR: u16 = 1 << 2;
pub const SIFT_DYN_Z_HAS_BLOB: u16 = 1 << 3;
pub const SIFT_DYN_Z_HAS_MIXED: u16 = 1 << 4;

pub const SIFT_DYN_WIRE_ZSTD: u16 = 0x0001;
pub const SIFT_DYN_WIRE_LZ4: u16 = 0x0002;
pub const SIFT_DYN_WIRE_COMPACT_RES: u16 = 0x0004;
pub const SIFT_DYN_WIRE_COMPACT_BOOL: u16 = 0x0008;
pub const SIFT_DYN_WIRE_ZONES_ONLY: u16 = 0x0010;
pub const SIFT_DYN_COMPRESS_MIN: usize = 256;

pub const SIFT_DYN_SC_UNIFORM_TAG: u8 = 0x01;
pub const SIFT_DYN_SC_INT8: u8 = 0x02;
pub const SIFT_DYN_SC_INT32: u8 = 0x04;
pub const SIFT_DYN_SC_SOFF_U16: u8 = 0x08;
pub const SIFT_DYN_SC_SOFF_U32: u8 = 0x10;
pub const SIFT_DYN_SC_SLEN_U8: u8 = 0x20;
pub const SIFT_DYN_SC_SLEN_U16: u8 = 0x40;

pub const DYN_WIRE_HDR_SIZE: usize = 88;
pub const DYN_WIRE_SUBCOL_SIZE: usize = 16;
pub const DYN_ZONE_WIRE_SIZE: usize = 80;
pub const DYN_VARIANT_WIRE_SIZE: usize = 24;
pub const DYN_RES_WIRE_SIZE: usize = 32;

/// Inline Dynamic/Variant type tags (`SiftDynTypeTag`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum DynTypeTag {
    #[default]
    Absent = 0,
    Null = 1,
    Bool = 2,
    Int64 = 3,
    Float64 = 4,
    String = 5,
    Array = 6,
    Object = 7,
    Blob = 8,
}

impl DynTypeTag {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Absent),
            1 => Some(Self::Null),
            2 => Some(Self::Bool),
            3 => Some(Self::Int64),
            4 => Some(Self::Float64),
            5 => Some(Self::String),
            6 => Some(Self::Array),
            7 => Some(Self::Object),
            8 => Some(Self::Blob),
            _ => None,
        }
    }

    #[inline]
    pub const fn bit(self) -> u16 {
        1u16 << (self as u32)
    }

    #[inline]
    pub const fn is_varlen(self) -> bool {
        (self as u8) >= (Self::String as u8)
    }
}

/// Computes the 2-bit 64-bit bloom mask for an `i64` (`dyn_bloom_i64`).
#[inline]
pub const fn dyn_bloom_i64(v: i64) -> u64 {
    let h = fmix64((v as u64) ^ 0x9E37_79B9_7F4A_7C15);
    (1u64 << (h & 63)) | (1u64 << ((h >> 6) & 63))
}

/// Computes the 2-bit 64-bit bloom mask for a byte string (`dyn_bloom_str`).
#[inline]
pub fn dyn_bloom_str(s: &[u8]) -> u64 {
    let mut h = 14_695_981_039_346_656_037u64;
    for &b in s {
        h ^= u64::from(b);
        h = h.wrapping_mul(1_099_511_628_211);
    }
    let h = fmix64(h);
    (1u64 << (h & 63)) | (1u64 << ((h >> 6) & 63))
}

/// Per-granule zone map + 64-bit bloom skip filter (`SiftDynZone`, 80 bytes on wire).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct DynZone {
    pub imin: i64,
    pub imax: i64,
    pub fmin: f64,
    pub fmax: f64,
    pub bloom: u64,
    pub str_min_len: u32,
    pub str_max_len: u32,
    pub n_present: u32,
    pub n_null: u32,
    pub n_int: u32,
    pub n_float: u32,
    pub n_str: u32,
    pub n_blob: u32,
    pub type_mask: u16,
    pub flags: u16,
    pub pad: u32,
}

impl DynZone {
    pub fn empty() -> Self {
        Self {
            imin: i64::MAX,
            imax: i64::MIN,
            fmin: f64::INFINITY,
            fmax: f64::NEG_INFINITY,
            bloom: 0,
            str_min_len: u32::MAX,
            str_max_len: 0,
            n_present: 0,
            n_null: 0,
            n_int: 0,
            n_float: 0,
            n_str: 0,
            n_blob: 0,
            type_mask: 0,
            flags: 0,
            pad: 0,
        }
    }

    #[inline]
    pub const fn may_match_i64_range(&self, lo: i64, hi: i64) -> bool {
        if (self.flags & SIFT_DYN_Z_HAS_INT) == 0 {
            return false;
        }
        self.imax >= lo && self.imin <= hi
    }

    #[inline]
    pub fn may_match_f64_range(&self, lo: f64, hi: f64) -> bool {
        if (self.flags & SIFT_DYN_Z_HAS_FLOAT) == 0 {
            return false;
        }
        self.fmax >= lo && self.fmin <= hi
    }

    #[inline]
    pub const fn skip_may_match_i64(&self, val: i64) -> bool {
        if !self.may_match_i64_range(val, val) {
            return false;
        }
        let bits = dyn_bloom_i64(val);
        (self.bloom & bits) == bits
    }

    #[inline]
    pub fn skip_may_match_str(&self, s: &[u8]) -> bool {
        let slen = s.len() as u32;
        if slen > SIFT_DYN_BLOB_THRESHOLD {
            return (self.flags & SIFT_DYN_Z_HAS_BLOB) != 0;
        }
        if (self.flags & SIFT_DYN_Z_HAS_STR) == 0 {
            return false;
        }
        if slen < self.str_min_len || slen > self.str_max_len {
            return false;
        }
        let bits = dyn_bloom_str(s);
        (self.bloom & bits) == bits
    }
}

/// Zero-copy value returned by `DynPart::get_value`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum DynValue<'a> {
    Null,
    Bool(bool),
    Int64(i64),
    Float64(f64),
    String(&'a [u8]),
    Array(&'a [u8]),
    Object(&'a [u8]),
    Blob(&'a [u8]),
}

impl<'a> DynValue<'a> {
    #[inline]
    pub const fn tag(&self) -> DynTypeTag {
        match self {
            Self::Null => DynTypeTag::Null,
            Self::Bool(_) => DynTypeTag::Bool,
            Self::Int64(_) => DynTypeTag::Int64,
            Self::Float64(_) => DynTypeTag::Float64,
            Self::String(_) => DynTypeTag::String,
            Self::Array(_) => DynTypeTag::Array,
            Self::Object(_) => DynTypeTag::Object,
            Self::Blob(_) => DynTypeTag::Blob,
        }
    }
}

/// Configuration for automatic per-part dynamic JSONB shredding (`SiftDynConfig`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DynConfig {
    pub max_subcols: u32,
    pub min_rows_promote: u32,
    pub granule_rows: u32,
    pub blob_threshold: u32,
    pub jsonb_att: i16,
    pub granule_ends: Vec<u32>,
}

impl Default for DynConfig {
    fn default() -> Self {
        Self {
            max_subcols: SIFT_DYN_SUBCOL_DEFAULT,
            min_rows_promote: 2,
            granule_rows: SIFT_DYN_DEFAULT_GRAN_ROWS,
            blob_threshold: SIFT_DYN_BLOB_THRESHOLD,
            jsonb_att: 0,
            granule_ends: Vec::new(),
        }
    }
}

/// Part-level statistics (`SiftDynStats`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DynStats {
    pub nrows: u32,
    pub ngranules: u32,
    pub n_distinct_keys: u32,
    pub n_subcols: u32,
    pub raw_input_bytes: u64,
    pub subcol_bytes: u64,
    pub residual_bytes: u64,
    pub blob_bytes: u64,
    pub mixed_type_subcols: u32,
    pub blob_values: u32,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct DynVariantSlot {
    pub(crate) row: u32,
    pub(crate) tag: DynTypeTag,
    pub(crate) b: u8,
    pub(crate) val_u64: u64,
    pub(crate) val_len: u32,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct DynResEntry {
    pub(crate) key_off: u32,
    pub(crate) key_len: u32,
    pub(crate) tag: DynTypeTag,
    pub(crate) b: u8,
    pub(crate) val_u64: u64,
    pub(crate) val_len: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DynSubcol {
    pub(crate) name_off: u32,
    pub(crate) name_len: u32,
    pub(crate) dominant_tag: DynTypeTag,
    pub(crate) type_mask: u16,
    pub(crate) tags: Vec<u8>,
    pub(crate) iv: Vec<i64>,
    pub(crate) fv: Vec<f64>,
    pub(crate) soff: Vec<u64>,
    pub(crate) slen: Vec<u32>,
    pub(crate) variants: Vec<DynVariantSlot>,
    pub(crate) zones: Vec<DynZone>,
}
