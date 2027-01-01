//! `SKP2` Skip Index wire types, hashes, `MinMaxZone`, and verifier
//! mirroring `src/col/skip/{skip.h,int.h,probe.c}`.

use sift_codec::{fib64, fmix64};
use sift_host::SiftError;
use sift_sketches::sbbf::{hash_bytes as sbbf_hash_bytes, hash_i64 as sbbf_hash_i64};

use crate::{corrupt, read_u16_le, read_u32_le, rup8};

pub const SKIP_MAGIC: u32 = 0x534B_5032; // "SKP2"
pub const SKIP_VERSION: u16 = 1;
pub const SKIP_NKINDS: usize = 5;

pub const SKIP_DECL_BLOOM: u8 = 1;
pub const SKIP_DECL_TRIGRAM: u8 = 2;
pub const SKIP_DESC_EXPLICIT: u8 = 1;

pub const SKIP_EXACT_MAX: usize = 16;
pub const SKIP_DICT_MAX: usize = 512;
pub const SKIP_SPAN: u64 = 64;
pub const SKIP_FILTER_MIN_ROWS: usize = 2048;
pub const SKIP_SATURATED_PCT: u64 = 85;
pub const SKIP_TRIGRAM_MAX_BLOCKS: u32 = 512;
pub const SKIP_TRIGRAM_SATURATE: usize = 16_384;
pub const SKIP_BLOOM_MAX_PROBES: usize = 256;

pub const SKIP_GRAN_PRESENT: u8 = 0;
pub const SKIP_GRAN_EMPTY: u8 = 1;
pub const SKIP_GRAN_NONE: u8 = 2;

pub const SKIP_EXACT_HASHES: u16 = 1;

/// Skip index summary kind (`SiftSkipKind`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum SkipKind {
    DictBitset = 1,
    IntBitset64 = 2,
    ExactSet = 3,
    BloomSb = 4,
    TrigramSb = 5,
}

impl SkipKind {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::DictBitset),
            2 => Some(Self::IntBitset64),
            3 => Some(Self::ExactSet),
            4 => Some(Self::BloomSb),
            5 => Some(Self::TrigramSb),
            _ => None,
        }
    }
}

/// Exact 32-byte `SKP2` section header (`SiftSkipIndexHeader`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SkipIndexHeader {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nentries: u32,
    pub ngranules: u32,
    pub reserved: [u32; 4],
}

impl SkipIndexHeader {
    pub const SIZE: usize = 32;

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut b = [0u8; Self::SIZE];
        b[0..4].copy_from_slice(&self.magic.to_le_bytes());
        b[4..6].copy_from_slice(&self.version.to_le_bytes());
        b[6..8].copy_from_slice(&self.flags.to_le_bytes());
        b[8..12].copy_from_slice(&self.nentries.to_le_bytes());
        b[12..16].copy_from_slice(&self.ngranules.to_le_bytes());
        for (i, &r) in self.reserved.iter().enumerate() {
            let off = 16 + i * 4;
            b[off..off + 4].copy_from_slice(&r.to_le_bytes());
        }
        b
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < Self::SIZE {
            return Err(corrupt("skip index shorter than header"));
        }
        use sift_abi::bytes::{u16_at, u32_at};
        Ok(Self {
            magic: u32_at(buf, 0),
            version: u16_at(buf, 4),
            flags: u16_at(buf, 6),
            nentries: u32_at(buf, 8),
            ngranules: u32_at(buf, 12),
            reserved: [u32_at(buf, 16), u32_at(buf, 20), u32_at(buf, 24), u32_at(buf, 28)],
        })
    }
}

/// Exact 16-byte per-(column, kind) descriptor (`SiftSkipColDesc`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SkipColDesc {
    pub col: u16,
    pub kind: u8,
    pub flags: u8,
    pub param: u16,
    pub pad: u16,
    pub meta_off: u32,
    pub data_off: u32,
}

impl SkipColDesc {
    pub const SIZE: usize = 16;

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut b = [0u8; Self::SIZE];
        b[0..2].copy_from_slice(&self.col.to_le_bytes());
        b[2] = self.kind;
        b[3] = self.flags;
        b[4..6].copy_from_slice(&self.param.to_le_bytes());
        b[6..8].copy_from_slice(&self.pad.to_le_bytes());
        b[8..12].copy_from_slice(&self.meta_off.to_le_bytes());
        b[12..16].copy_from_slice(&self.data_off.to_le_bytes());
        b
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < Self::SIZE {
            return Err(corrupt("truncated SiftSkipColDesc"));
        }
        Ok(Self {
            col: read_u16_le(buf, 0)?,
            kind: buf[2],
            flags: buf[3],
            param: read_u16_le(buf, 4)?,
            pad: read_u16_le(buf, 6)?,
            meta_off: read_u32_le(buf, 8)?,
            data_off: read_u32_le(buf, 12)?,
        })
    }
}

/// Exact 16-byte `INT_BITSET64` payload (`SiftSkipIntBitset64`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SkipIntBitset64 {
    pub base: i64,
    pub bits: u64,
}

impl SkipIntBitset64 {
    pub const SIZE: usize = 16;

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut b = [0u8; Self::SIZE];
        b[0..8].copy_from_slice(&self.base.to_le_bytes());
        b[8..16].copy_from_slice(&self.bits.to_le_bytes());
        b
    }
}

/* ===================== Exact Hash Parity (`src/col/skip/int.h`) ===================== */

/// Bit-0-set 64-bit integer skip hash (`sift_skip_hash_i64`).
#[inline]
pub const fn skip_hash_i64(v: i64) -> u64 {
    sbbf_hash_i64(v) | 1
}

/// Bit-0-set 64-bit byte-slice skip hash (`sift_skip_hash_bytes`).
#[inline]
pub fn skip_hash_bytes(bytes: &[u8]) -> u64 {
    sbbf_hash_bytes(bytes) | 1
}

#[inline]
const fn skip_fold(b: u8) -> u8 {
    if b >= b'A' && b <= b'Z' { b | 0x20 } else { b }
}

/// Packs 3 bytes with ASCII case folding (`sift_skip_trigram`).
#[inline]
pub const fn skip_trigram(p: [u8; 3]) -> u32 {
    ((skip_fold(p[0]) as u32) << 16) | ((skip_fold(p[1]) as u32) << 8) | (skip_fold(p[2]) as u32)
}

/// Bit-0-set 64-bit trigram hash (`sift_skip_hash_trigram`).
#[inline]
pub const fn skip_hash_trigram(t: u32) -> u64 {
    fmix64((t as u64).wrapping_add(fib64(1))) | 1
}

/// Whether two descriptors of the same `(col, kind)` can be joined (`sift_skip_param_joins`).
#[inline]
pub const fn skip_param_joins(kind: u8, a: u16, b: u16) -> bool {
    a == b || kind == SkipKind::BloomSb as u8 || kind == SkipKind::TrigramSb as u8
}

/// Parses `:bloom` / `:trigram` suffix from a DDL item (`sift_skip_decl_take`).
pub fn skip_decl_take(spec: &str) -> (u8, &str) {
    let trimmed = spec.trim_start();
    let mut flag = 0u8;
    let rest = if let Some(after_colon) = trimmed.strip_prefix(':') {
        let s = after_colon.trim_start();
        if let Some(tail) = s.strip_prefix("bloom")
            && (tail.is_empty() || tail.starts_with(',') || tail.starts_with(char::is_whitespace))
        {
            flag = SKIP_DECL_BLOOM;
            tail
        } else if let Some(tail) = s.strip_prefix("trigram")
            && (tail.is_empty() || tail.starts_with(',') || tail.starts_with(char::is_whitespace))
        {
            flag = SKIP_DECL_TRIGRAM;
            tail
        } else {
            s
        }
    } else {
        trimmed
    };
    let next = rest.find(',').map_or("", |i| &rest[i..]);
    (flag, next)
}

/* ===================== SKP2 Verifier ===================== */

/// Validated zero-copy `SKP2` skip-index reader (`SiftSkipReader`).
#[derive(Clone, Debug)]
pub struct SkipIndexReader<'a> {
    bytes: &'a [u8],
    ngranules: usize,
    descs: Vec<SkipColDesc>,
}

impl<'a> SkipIndexReader<'a> {
    /// Opens and validates the `SKP2` header and column descriptor table (`sift_skip_open`).
    pub fn open(bytes: &'a [u8], ncols: usize, ngranules: u32) -> Result<Self, SiftError> {
        let hdr = SkipIndexHeader::from_bytes(bytes)?;
        let hdr_end = SkipIndexHeader::SIZE
            .checked_add((hdr.nentries as usize).saturating_mul(SkipColDesc::SIZE))
            .ok_or_else(|| corrupt("skip index descriptor table overflow"))?;
        if hdr.magic != SKIP_MAGIC || hdr.version != SKIP_VERSION || hdr.ngranules != ngranules || bytes.len() < hdr_end
        {
            return Err(corrupt("skip index header does not match part granules"));
        }
        let mut descs = Vec::with_capacity(hdr.nentries as usize);
        let meta_min = rup8((ngranules as usize + 1) * 4 + (ngranules as usize));
        for i in 0..(hdr.nentries as usize) {
            let off = SkipIndexHeader::SIZE + i * SkipColDesc::SIZE;
            let d = SkipColDesc::from_bytes(&bytes[off..off + SkipColDesc::SIZE])?;
            if usize::from(d.col) >= ncols
                || SkipKind::from_u8(d.kind).is_none()
                || (d.meta_off as usize) < hdr_end
                || (d.meta_off as usize).checked_add(meta_min).is_none_or(|end| end > d.data_off as usize)
                || (d.data_off as usize) > bytes.len()
            {
                return Err(corrupt("skip index descriptor out of bounds"));
            }
            descs.push(d);
        }
        Ok(Self { bytes, ngranules: ngranules as usize, descs })
    }

    #[inline]
    pub fn descriptors(&self) -> &[SkipColDesc] {
        &self.descs
    }

    /// The flag of granule `g` in entry `e`, and its payload.
    pub fn granule(&self, e: usize, g: usize) -> Result<(u8, &'a [u8]), SiftError> {
        let (d, ng) = (self.descs[e], self.ngranules);
        let (meta_off, data_off) = (d.meta_off as usize, d.data_off as usize);
        let from = read_u32_le(self.bytes, meta_off + g * 4)? as usize;
        let to = read_u32_le(self.bytes, meta_off + (g + 1) * 4)? as usize;
        let payload = self.bytes.get(data_off + from..data_off + to);
        let flag = self.bytes.get(meta_off + (ng + 1) * 4 + g);
        flag.copied().zip(payload).ok_or_else(|| corrupt("skip index payload out of bounds"))
    }
}

/// Binary-searches `nd` little-endian `u64` hashes stored contiguously in `sorted`.
pub fn hash_in_sorted_bytes(sorted: &[u8], nd: usize, target: u64) -> bool {
    sorted[..nd * 8].as_chunks::<8>().0.binary_search_by_key(&target, |&c| u64::from_le_bytes(c)).is_ok()
}
