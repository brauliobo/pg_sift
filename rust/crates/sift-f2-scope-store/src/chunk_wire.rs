//! Authoritative Format 2.0–2.5 `SCT2` v4..v6 wire structures, `ScopeCowDir`
//! v2 codecs, and `chunk_em` entity-month span delta-varint codecs matching
//! `src/col/f2/scope/{chunk_tree.h,chunk_cow.h,chunk_cow.c,chunk_em.c}`.

use sift_f2_cube::ent_month::{
    EM_ENTRY_SIZE, EM_HEADER_SIZE, SIFT_ENT_MONTH_MAGIC, SiftScopeEntityMonthEntry,
    SiftScopeEntityMonthHeader,
};
use sift_f2_cube::wire::WireCur;
use sift_f2_wire::meas_mask::{put_varint_vec, unzigzag, zigzag};
use sift_f2_wire::page::crc32c;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::ScopeCodec;

use crate::{compress, corrupt, le, range_within};

pub const SIFT_SCOPE_CTREE_MAGIC: u32 = 0x5343_5432; // "SCT2"
pub const SIFT_SCOPE_CTREE_VER_V4: u16 = 4;
pub const SIFT_SCOPE_CTREE_VER: u16 = 5;
pub const SIFT_SCOPE_CTREE_VER_OPT_SPLIT: u16 = 6;
pub const SIFT_SCOPE_CTREE_MAX_CHUNKS: usize = 1024;
pub const SIFT_SCOPE_CHUNK_BYTES: usize = 64 * 1024;
pub const SIFT_SCOPE_CHUNK_MAX_RAW: u64 = 2u64 << 30;
pub const SIFT_SCOPE_COMPACT_BYTES: usize = 2 * SIFT_SCOPE_CHUNK_BYTES;
pub const SIFT_SCOPE_PREBUILT_HDR_PAD: usize = 1024;
pub const SIFT_SCOPE_PACK_LEVEL: i32 = 19;
pub const SIFT_SCOPE_BULK_LEVEL: i32 = 3;
pub const SIFT_SCOPE_OPT_DIR_BLK: usize = 8192;

pub const SIFT_SCOPE_SUB_PLANES: u32 = 1u32 << 31;
pub const SIFT_SCOPE_SUB_L1_DELTA: u32 = 1u32 << 30;
pub const SIFT_SCOPE_SUB_FLAGS: u32 = SIFT_SCOPE_SUB_PLANES | SIFT_SCOPE_SUB_L1_DELTA;

pub const SIFT_SCOPE_OPT_VAR_BIT: u32 = 0x8000_0000;
pub const SIFT_SCOPE_OPT_RAW_BIT: u32 = 0x8000_0000;
pub const SIFT_SCOPE_EXTENT_BIT: u64 = 1u64 << 63;

pub const SIFT_SCOPE_STREAM_HOT_BASE: u32 = 0;
pub const SIFT_SCOPE_STREAM_COLD_BASE: u32 = SIFT_SCOPE_CTREE_MAX_CHUNKS as u32;
pub const SIFT_SCOPE_STREAM_DICT: u32 = (2 * SIFT_SCOPE_CTREE_MAX_CHUNKS) as u32;
pub const SIFT_SCOPE_STREAM_EM: u32 = SIFT_SCOPE_STREAM_DICT + 1;
pub const SIFT_SCOPE_STREAM_ROUTE: u32 = SIFT_SCOPE_STREAM_EM + 1;
pub const SIFT_SCOPE_STREAM_HOT_HDR: u32 = SIFT_SCOPE_STREAM_ROUTE + 1;
pub const SIFT_SCOPE_STREAM_COMPACT: u32 = SIFT_SCOPE_STREAM_HOT_HDR + 1;
pub const SIFT_SCOPE_STREAM_MONTHMAP: u32 = SIFT_SCOPE_STREAM_COMPACT + 1;
pub const SIFT_SCOPE_STREAM_DSET: u32 = SIFT_SCOPE_STREAM_MONTHMAP + 1;
pub const SIFT_SCOPE_STREAM_LAZY_GROUPS: u32 = SIFT_SCOPE_STREAM_DSET + 1;
pub const SIFT_SCOPE_STREAM_OPT_DIR: u32 = SIFT_SCOPE_STREAM_LAZY_GROUPS + 1;
pub const SIFT_SCOPE_STREAM_EM_RANGE: u32 = SIFT_SCOPE_STREAM_OPT_DIR + 1;

pub const SIFT_SCOPE_COW_VERSION: u32 = 2;
pub const SIFT_SCOPE_COW_PART_LIVE_DENOM: u64 = 2;
pub const SIFT_SCOPE_COW_DEAD_PCT: u64 = 25;

pub const EM_MEMBER_RANGE: u64 = 64;
pub const EM_ENTRY_WINDOW: usize = SIFT_SCOPE_CHUNK_BYTES / EM_ENTRY_SIZE;

/// Returns the required extent slot count for `SCT2` version `ver` and `nchunks`:
/// v4 = `2n + 3`, v5 = `2n + 5`, v6 (`OPT_SPLIT`) = `2n + 6`.
#[inline]
pub const fn extent_slots_for_version(ver: u16, nchunks: u16) -> u32 {
    let n = nchunks as u32;
    if ver >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
        2 * n + 6
    } else if ver >= SIFT_SCOPE_CTREE_VER {
        2 * n + 5
    } else {
        2 * n + 3
    }
}

/// 24-byte `ScopeChunkExtent` (`chunk_tree.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeChunkExtent {
    pub chunk_gen: u64,
    pub len: u64,
    pub header_blk: u32,
    pub extent_count: u32,
}

impl ScopeChunkExtent {
    pub const WIRE_SIZE: usize = 24;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.chunk_gen.to_le_bytes());
        out.extend_from_slice(&self.len.to_le_bytes());
        out.extend_from_slice(&self.header_blk.to_le_bytes());
        out.extend_from_slice(&self.extent_count.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated ScopeChunkExtent"));
        }
        Ok(Self {
            chunk_gen: le::u64_at(bytes, 0),
            len: le::u64_at(bytes, 8),
            header_blk: le::u32_at(bytes, 16),
            extent_count: le::u32_at(bytes, 20),
        })
    }
}

/// 48-byte `ScopeChunkDirEntry` (`chunk_tree.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeChunkDirEntry {
    pub hot: ScopeChunkExtent,
    pub cold: ScopeChunkExtent,
}

impl ScopeChunkDirEntry {
    pub const WIRE_SIZE: usize = 48;

    pub fn encode(self, out: &mut Vec<u8>) {
        self.hot.encode(out);
        self.cold.encode(out);
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated ScopeChunkDirEntry"));
        }
        Ok(Self {
            hot: ScopeChunkExtent::decode(&bytes[0..24])?,
            cold: ScopeChunkExtent::decode(&bytes[24..48])?,
        })
    }
}

/// 16-byte `ScopeSubChunk` (`chunk_tree.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeSubChunk {
    pub off: u64,
    pub len: u32,
    pub crc: u32,
}

impl ScopeSubChunk {
    pub const WIRE_SIZE: usize = 16;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.off.to_le_bytes());
        out.extend_from_slice(&self.len.to_le_bytes());
        out.extend_from_slice(&self.crc.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated ScopeSubChunk"));
        }
        Ok(Self {
            off: le::u64_at(bytes, 0),
            len: le::u32_at(bytes, 8),
            crc: le::u32_at(bytes, 12),
        })
    }

    #[inline]
    pub const fn packed_len(self) -> u32 {
        self.len & !SIFT_SCOPE_SUB_FLAGS
    }

    #[inline]
    pub const fn has_planes(self) -> bool {
        (self.len & SIFT_SCOPE_SUB_PLANES) != 0
    }

    #[inline]
    pub const fn has_l1_delta(self) -> bool {
        (self.len & SIFT_SCOPE_SUB_L1_DELTA) != 0
    }
}

/// 32-byte `ScopeOptSubEntry` (`chunk_tree.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeOptSubEntry {
    pub raw_off: u64,
    pub blob_off: u64,
    pub raw_len: u32,
    pub comp_len: u32,
    pub crc: u32,
    pub pad: u32,
}

impl ScopeOptSubEntry {
    pub const WIRE_SIZE: usize = 32;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.raw_off.to_le_bytes());
        out.extend_from_slice(&self.blob_off.to_le_bytes());
        out.extend_from_slice(&self.raw_len.to_le_bytes());
        out.extend_from_slice(&self.comp_len.to_le_bytes());
        out.extend_from_slice(&self.crc.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated ScopeOptSubEntry"));
        }
        Ok(Self {
            raw_off: le::u64_at(bytes, 0),
            blob_off: le::u64_at(bytes, 8),
            raw_len: le::u32_at(bytes, 16),
            comp_len: le::u32_at(bytes, 20),
            crc: le::u32_at(bytes, 24),
            pad: le::u32_at(bytes, 28),
        })
    }

    #[inline]
    pub const fn is_raw(self) -> bool {
        (self.comp_len & SIFT_SCOPE_OPT_RAW_BIT) != 0
    }

    #[inline]
    pub const fn stored_len(self) -> u32 {
        self.comp_len & !SIFT_SCOPE_OPT_RAW_BIT
    }
}

/// 80-byte `ScopeKeyRangeChunk` (`chunk_tree.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeKeyRangeChunk {
    pub key_lo: i64,
    pub key_hi: i64,
    pub hot_off: u64,
    pub cold_off: u64,
    pub key_first: u32,
    pub key_count: u32,
    pub l1_first: u32,
    pub l1_count: u32,
    pub l0_first: u32,
    pub l0_count: u32,
    pub hot_len: u32,
    pub hot_raw_len: u32,
    pub hot_crc: u32,
    pub cold_len: u32,
    pub cold_raw_len: u32,
    pub cold_crc: u32,
}

impl ScopeKeyRangeChunk {
    pub const WIRE_SIZE: usize = 80;

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.key_lo.to_le_bytes());
        out.extend_from_slice(&self.key_hi.to_le_bytes());
        out.extend_from_slice(&self.hot_off.to_le_bytes());
        out.extend_from_slice(&self.cold_off.to_le_bytes());
        out.extend_from_slice(&self.key_first.to_le_bytes());
        out.extend_from_slice(&self.key_count.to_le_bytes());
        out.extend_from_slice(&self.l1_first.to_le_bytes());
        out.extend_from_slice(&self.l1_count.to_le_bytes());
        out.extend_from_slice(&self.l0_first.to_le_bytes());
        out.extend_from_slice(&self.l0_count.to_le_bytes());
        out.extend_from_slice(&self.hot_len.to_le_bytes());
        out.extend_from_slice(&self.hot_raw_len.to_le_bytes());
        out.extend_from_slice(&self.hot_crc.to_le_bytes());
        out.extend_from_slice(&self.cold_len.to_le_bytes());
        out.extend_from_slice(&self.cold_raw_len.to_le_bytes());
        out.extend_from_slice(&self.cold_crc.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated ScopeKeyRangeChunk"));
        }
        Ok(Self {
            key_lo: le::i64_at(bytes, 0),
            key_hi: le::i64_at(bytes, 8),
            hot_off: le::u64_at(bytes, 16),
            cold_off: le::u64_at(bytes, 24),
            key_first: le::u32_at(bytes, 32),
            key_count: le::u32_at(bytes, 36),
            l1_first: le::u32_at(bytes, 40),
            l1_count: le::u32_at(bytes, 44),
            l0_first: le::u32_at(bytes, 48),
            l0_count: le::u32_at(bytes, 52),
            hot_len: le::u32_at(bytes, 56),
            hot_raw_len: le::u32_at(bytes, 60),
            hot_crc: le::u32_at(bytes, 64),
            cold_len: le::u32_at(bytes, 68),
            cold_raw_len: le::u32_at(bytes, 72),
            cold_crc: le::u32_at(bytes, 76),
        })
    }
}

/// 64-byte `ScopeChunkTreeHdr` (`"SCT2"` v4..v6, `chunk_tree.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeChunkTreeHdr {
    pub magic: u32,
    pub version: u16,
    pub nchunks: u16,
    pub hot_hdr_off: u32,
    pub hot_hdr_len: u32,
    pub hot_hdr_raw_len: u32,
    pub hot_hdr_crc: u32,
    pub cold_stream_off: u64,
    pub raw_total_len: u64,
    pub chunks_off: u64,
    pub reserved: [u64; 2],
}

impl ScopeChunkTreeHdr {
    pub const WIRE_SIZE: usize = 64;

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.nchunks.to_le_bytes());
        out.extend_from_slice(&self.hot_hdr_off.to_le_bytes());
        out.extend_from_slice(&self.hot_hdr_len.to_le_bytes());
        out.extend_from_slice(&self.hot_hdr_raw_len.to_le_bytes());
        out.extend_from_slice(&self.hot_hdr_crc.to_le_bytes());
        out.extend_from_slice(&self.cold_stream_off.to_le_bytes());
        out.extend_from_slice(&self.raw_total_len.to_le_bytes());
        out.extend_from_slice(&self.chunks_off.to_le_bytes());
        out.extend_from_slice(&self.reserved[0].to_le_bytes());
        out.extend_from_slice(&self.reserved[1].to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated ScopeChunkTreeHdr"));
        }
        Ok(Self {
            magic: le::u32_at(bytes, 0),
            version: le::u16_at(bytes, 4),
            nchunks: le::u16_at(bytes, 6),
            hot_hdr_off: le::u32_at(bytes, 8),
            hot_hdr_len: le::u32_at(bytes, 12),
            hot_hdr_raw_len: le::u32_at(bytes, 16),
            hot_hdr_crc: le::u32_at(bytes, 20),
            cold_stream_off: le::u64_at(bytes, 24),
            raw_total_len: le::u64_at(bytes, 32),
            chunks_off: le::u64_at(bytes, 40),
            reserved: [le::u64_at(bytes, 48), le::u64_at(bytes, 56)],
        })
    }
}

/// 32-byte `ScopePackedRange` (`chunk_tree.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopePackedRange {
    pub raw_off: u64,
    pub raw_len: u64,
    pub blob_off: u64,
    pub blob_len: u64,
}

impl ScopePackedRange {
    pub const WIRE_SIZE: usize = 32;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.raw_off.to_le_bytes());
        out.extend_from_slice(&self.raw_len.to_le_bytes());
        out.extend_from_slice(&self.blob_off.to_le_bytes());
        out.extend_from_slice(&self.blob_len.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated ScopePackedRange"));
        }
        Ok(Self {
            raw_off: le::u64_at(bytes, 0),
            raw_len: le::u64_at(bytes, 8),
            blob_off: le::u64_at(bytes, 16),
            blob_len: le::u64_at(bytes, 24),
        })
    }

    #[inline]
    pub const fn contains(self, off: u64) -> bool {
        self.raw_len > 0 && off >= self.raw_off && off < self.raw_off + self.raw_len
    }
}

/// 40-byte `ScopeEmSpan` (`chunk_tree.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeEmSpan {
    pub raw_off: u64,
    pub blob_off: u64,
    pub cube_base: u64,
    pub raw_len: u32,
    pub blob_len: u32,
    pub encoded_len: u32,
    pub entries: u32,
}

impl ScopeEmSpan {
    pub const WIRE_SIZE: usize = 40;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.raw_off.to_le_bytes());
        out.extend_from_slice(&self.blob_off.to_le_bytes());
        out.extend_from_slice(&self.cube_base.to_le_bytes());
        out.extend_from_slice(&self.raw_len.to_le_bytes());
        out.extend_from_slice(&self.blob_len.to_le_bytes());
        out.extend_from_slice(&self.encoded_len.to_le_bytes());
        out.extend_from_slice(&self.entries.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated ScopeEmSpan"));
        }
        Ok(Self {
            raw_off: le::u64_at(bytes, 0),
            blob_off: le::u64_at(bytes, 8),
            cube_base: le::u64_at(bytes, 16),
            raw_len: le::u32_at(bytes, 24),
            blob_len: le::u32_at(bytes, 28),
            encoded_len: le::u32_at(bytes, 32),
            entries: le::u32_at(bytes, 36),
        })
    }
}

/// 56-byte `ScopeCowSpan` (`chunk_cow.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeCowSpan {
    pub off: u64,
    pub len: u64,
    pub part_gen: u64,
    pub part_bytes: u64,
    pub header_blk: u32,
    pub crc: u32,
    pub tag: u16,
    pub pad: u16,
    pub part_off: u32,
    pub part_slot: u32,
    pub part_len: u32,
}

impl ScopeCowSpan {
    pub const WIRE_SIZE: usize = 56;

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.off.to_le_bytes());
        out.extend_from_slice(&self.len.to_le_bytes());
        out.extend_from_slice(&self.part_gen.to_le_bytes());
        out.extend_from_slice(&self.part_bytes.to_le_bytes());
        out.extend_from_slice(&self.header_blk.to_le_bytes());
        out.extend_from_slice(&self.crc.to_le_bytes());
        out.extend_from_slice(&self.tag.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
        out.extend_from_slice(&self.part_off.to_le_bytes());
        out.extend_from_slice(&self.part_slot.to_le_bytes());
        out.extend_from_slice(&self.part_len.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated ScopeCowSpan"));
        }
        Ok(Self {
            off: le::u64_at(bytes, 0),
            len: le::u64_at(bytes, 8),
            part_gen: le::u64_at(bytes, 16),
            part_bytes: le::u64_at(bytes, 24),
            header_blk: le::u32_at(bytes, 32),
            crc: le::u32_at(bytes, 36),
            tag: le::u16_at(bytes, 40),
            pad: le::u16_at(bytes, 42),
            part_off: le::u32_at(bytes, 44),
            part_slot: le::u32_at(bytes, 48),
            part_len: le::u32_at(bytes, 52),
        })
    }
}

/// Format 2.1–2.5 CoW chunk directory (`SEC_SCOPE_COW_DIR`, `version = 2`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeCowDir {
    pub len: u64,
    pub version: u32,
    pub spans: Vec<ScopeCowSpan>,
}

impl ScopeCowDir {
    pub const HDR_WIRE_SIZE: usize = 16;

    pub const fn wire_size(n: usize) -> usize {
        Self::HDR_WIRE_SIZE + n * ScopeCowSpan::WIRE_SIZE
    }

    /// Encodes `ScopeCowDir` matching `sift_scope_cow_encode` (16 B header + optional Zstd spans).
    pub fn encode(&self, host: Option<&dyn ScopeCodec>) -> Vec<u8> {
        let mut raw_spans = Vec::with_capacity(self.spans.len() * ScopeCowSpan::WIRE_SIZE);
        for s in &self.spans {
            s.encode(&mut raw_spans);
        }
        let mut out = Vec::with_capacity(Self::HDR_WIRE_SIZE + raw_spans.len());
        out.extend_from_slice(&self.len.to_le_bytes());
        out.extend_from_slice(&(self.spans.len() as u32).to_le_bytes());
        out.extend_from_slice(&SIFT_SCOPE_COW_VERSION.to_le_bytes());
        if let Some(comp) = compress::try_zstd_compress(host, SIFT_SCOPE_PACK_LEVEL, &raw_spans) {
            out.extend_from_slice(&comp);
        } else {
            out.extend_from_slice(&raw_spans);
        }
        out
    }

    /// Decodes and validates `ScopeCowDir` matching `sift_scope_cow_open`.
    pub fn decode(
        bytes: &[u8],
        root_gen: u64,
        root_blk: u32,
        local_data_len: u64,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<Self, SiftError> {
        if bytes.len() < Self::HDR_WIRE_SIZE {
            return Err(corrupt("truncated ScopeCowDir header"));
        }
        let len = le::u64_at(bytes, 0);
        let n = le::u32_at(bytes, 8) as usize;
        let version = le::u32_at(bytes, 12);
        if version != SIFT_SCOPE_COW_VERSION {
            return Err(corrupt(format!(
                "unsupported ScopeCowDir version {version}"
            )));
        }
        let raw_len = n
            .checked_mul(ScopeCowSpan::WIRE_SIZE)
            .ok_or_else(|| corrupt("ScopeCowDir span size overflow"))?;
        let payload = &bytes[Self::HDR_WIRE_SIZE..];
        if payload.len() > raw_len {
            return Err(corrupt("ScopeCowDir payload exceeds uncompressed size"));
        }
        let decoded_buf;
        let span_bytes = if payload.len() == raw_len {
            payload
        } else {
            let mut tmp = vec![0u8; raw_len];
            compress::zstd_decompress_exact(host, payload, &mut tmp)?;
            decoded_buf = tmp;
            &decoded_buf
        };
        let mut spans: Vec<ScopeCowSpan> = Vec::with_capacity(n);
        let mut end = 0u64;
        let mut nlocal = len;
        let min_tag = SiftSectionTag::SecScopeCowChunk as u16;
        let max_tag = SiftSectionTag::SecScopeCowMm as u16;
        for i in 0..n {
            let s = ScopeCowSpan::decode(
                &span_bytes[i * ScopeCowSpan::WIRE_SIZE..(i + 1) * ScopeCowSpan::WIRE_SIZE],
            )?;
            if s.off < end
                || s.len == 0
                || !range_within(s.off, s.len, len)
                || s.part_gen == 0
                || (root_gen != 0 && s.part_gen == root_gen)
                || (root_blk != u32::MAX && s.header_blk == root_blk)
                || s.header_blk == u32::MAX
                || s.tag < min_tag
                || s.tag > max_tag
                || (s.part_slot as usize) > i
            {
                return Err(corrupt("invalid ScopeCowSpan entry"));
            }
            if (s.part_slot as usize) < i {
                let first = &spans[s.part_slot as usize];
                if first.part_gen != s.part_gen
                    || first.header_blk != s.header_blk
                    || first.tag != s.tag
                    || first.part_len != s.part_len
                {
                    return Err(corrupt("ScopeCowSpan part_slot metadata mismatch"));
                }
            }
            end = s.off + s.len;
            nlocal = nlocal
                .checked_sub(s.len)
                .ok_or_else(|| corrupt("ScopeCowDir span lengths exceed total len"))?;
            spans.push(s);
        }
        if nlocal != local_data_len {
            return Err(corrupt(
                "ScopeCowDir local length does not match root stream length",
            ));
        }
        Ok(Self {
            len,
            version,
            spans,
        })
    }

    /// Binary search for the first span with `span.off + span.len > off`.
    pub fn span_index(&self, off: u64) -> usize {
        self.spans.partition_point(|s| s.off + s.len <= off)
    }

    /// Returns `true` if `[off, off + len)` is completely covered by contiguous
    /// spans of `tag` (`sift_scope_cow_has_range`).
    pub fn has_range(&self, off: u64, len: u64, tag: u16) -> bool {
        if self.spans.is_empty() || len == 0 || !range_within(off, len, self.len) {
            return false;
        }
        let mut pos = off;
        let mut i = self.span_index(off);
        while pos < off + len && i < self.spans.len() {
            let s = &self.spans[i];
            i += 1;
            if s.off != pos
                || s.len == 0
                || s.len > off + len - pos
                || s.tag != tag
                || s.part_gen == 0
            {
                return false;
            }
            pos += s.len;
        }
        pos == off + len
    }
}

// ---------------------------------------------------------------------------
// Entity-Month Chunk Packing & Delta-Varint Entry Codec (`chunk_em.c`)
// ---------------------------------------------------------------------------

#[inline]
fn member_range(member: i64) -> u64 {
    ((member as u64) ^ (1u64 << 63)) / EM_MEMBER_RANGE
}

/// Packs a single sub-chunk blob (`nsub: u32` + `ScopeSubChunk[]` + compressed/raw payloads).
pub(crate) fn pack_raw_subchunks(raw: &[u8], level: i32, host: Option<&dyn ScopeCodec>) -> Vec<u8> {
    let nsub = if raw.is_empty() {
        0u32
    } else {
        raw.len().div_ceil(SIFT_SCOPE_CHUNK_BYTES) as u32
    };
    let hdr_bytes = 4 + (nsub as usize) * ScopeSubChunk::WIRE_SIZE;
    let mut index = Vec::with_capacity(nsub as usize);
    let mut payload = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let end = (pos + SIFT_SCOPE_CHUNK_BYTES).min(raw.len());
        let slice = &raw[pos..end];
        let crc = crc32c(slice);
        let sub_off = (hdr_bytes + payload.len()) as u64;
        if let Some(comp) = compress::try_zstd_compress(host, level, slice) {
            payload.extend_from_slice(&comp);
            index.push(ScopeSubChunk {
                off: sub_off,
                len: comp.len() as u32,
                crc,
            });
        } else {
            payload.extend_from_slice(slice);
            index.push(ScopeSubChunk {
                off: sub_off,
                len: slice.len() as u32,
                crc,
            });
        }
        pos = end;
    }
    let mut out = Vec::with_capacity(hdr_bytes + payload.len());
    out.extend_from_slice(&nsub.to_le_bytes());
    for sc in index {
        sc.encode(&mut out);
    }
    out.extend_from_slice(&payload);
    out
}

/// Packs a `SEC_SCOPE_ENTITY_MONTH` (`EMN2`) section into `ScopeEmSpan`-indexed
/// member-bucketed spans with delta-varint entry encoding matching `sift_scope_em_pack`.
pub fn pack_em_section(
    raw_em: &[u8],
    host: Option<&dyn ScopeCodec>,
) -> Result<(Vec<u8>, Vec<ScopeEmSpan>), SiftError> {
    if raw_em.len() < EM_HEADER_SIZE {
        return Err(corrupt("truncated entity-month section for chunk_em pack"));
    }
    let hdr = SiftScopeEntityMonthHeader::decode(&raw_em[raw_em.len() - EM_HEADER_SIZE..])?;
    if hdr.magic != SIFT_ENT_MONTH_MAGIC {
        return Err(corrupt("invalid EMN2 magic in chunk_em pack"));
    }
    let mut entries = Vec::with_capacity(hdr.nentries as usize);
    for i in 0..hdr.nentries as usize {
        let at = hdr.entries_off as usize + i * EM_ENTRY_SIZE;
        entries.push(SiftScopeEntityMonthEntry::decode(
            &raw_em[at..at + EM_ENTRY_SIZE],
        )?);
    }

    let mut out = Vec::new();
    let mut spans = Vec::new();

    // 1. Cube spans grouped by member_range(entity_id).
    let mut cube_start = 0u64;
    let mut cubes_end = 0u64;
    let mut cur_bucket = 0u64;
    for (i, e) in entries.iter().enumerate() {
        let bucket = member_range(e.entity_id);
        if i > 0 && bucket != cur_bucket {
            emit_raw_em_range(
                raw_em,
                cube_start,
                hdr.cubes_off + e.cube_off,
                host,
                &mut out,
                &mut spans,
            );
            cube_start = hdr.cubes_off + e.cube_off;
        }
        cubes_end = hdr.cubes_off + e.cube_off + u64::from(e.cube_len);
        cur_bucket = bucket;
    }
    emit_raw_em_range(raw_em, cube_start, cubes_end, host, &mut out, &mut spans);
    emit_raw_em_range(
        raw_em,
        cubes_end.max(cube_start),
        hdr.entries_off,
        host,
        &mut out,
        &mut spans,
    );

    // 2. Entry spans: delta-varint encoded when part_slot == 0 and day_mask_len == 0,
    // otherwise raw ZSTD sub-chunks so part ownership / day_mask_len is preserved bit-for-bit.
    let mut i = 0usize;
    while i < entries.len() {
        let first = i;
        let first_e = entries[i];
        let cube_base = first_e.cube_off;
        let bucket = member_range(first_e.entity_id);
        let mut member = 0u64;
        let mut month = 0i64;
        let mut keep_raw = false;
        let mut encoded = Vec::new();
        while i < entries.len()
            && (i - first) < EM_ENTRY_WINDOW
            && member_range(entries[i].entity_id) == bucket
        {
            let e = entries[i];
            if e.part_slot != 0 || e.day_mask_len != 0 {
                keep_raw = true;
            }
            if !keep_raw {
                let month_base = if (e.entity_id as u64) == member {
                    month
                } else {
                    0
                };
                put_varint_vec(&mut encoded, (e.entity_id as u64).wrapping_sub(member));
                put_varint_vec(&mut encoded, zigzag(i64::from(e.month_id) - month_base));
                put_varint_vec(
                    &mut encoded,
                    (u64::from(e.cube_len) << 1) | u64::from(e.is_excl & 1),
                );
                member = e.entity_id as u64;
                month = i64::from(e.month_id);
            }
            i += 1;
        }
        let raw_off = hdr.entries_off + (first as u64) * (EM_ENTRY_SIZE as u64);
        let raw_len = ((i - first) * EM_ENTRY_SIZE) as u32;
        if keep_raw {
            emit_raw_em_range(
                raw_em,
                raw_off,
                raw_off + u64::from(raw_len),
                host,
                &mut out,
                &mut spans,
            );
        } else {
            let blob_off = out.len() as u64;
            let packed = pack_raw_subchunks(&encoded, SIFT_SCOPE_BULK_LEVEL, host);
            let blob_len = packed.len() as u32;
            out.extend_from_slice(&packed);
            spans.push(ScopeEmSpan {
                raw_off,
                blob_off,
                cube_base,
                raw_len,
                blob_len,
                encoded_len: encoded.len() as u32,
                entries: 1,
            });
        }
    }

    // 3. Trailing part_ids + EMN2 header.
    let entries_end = hdr.entries_off + u64::from(hdr.nentries) * (EM_ENTRY_SIZE as u64);
    emit_raw_em_range(
        raw_em,
        entries_end,
        raw_em.len() as u64,
        host,
        &mut out,
        &mut spans,
    );

    // Append span directory + count footer matching `finish_em_pack`.
    for s in &spans {
        s.encode(&mut out);
    }
    out.extend_from_slice(&(spans.len() as u32).to_le_bytes());
    Ok((out, spans))
}

fn emit_raw_em_range(
    raw_em: &[u8],
    lo: u64,
    hi: u64,
    host: Option<&dyn ScopeCodec>,
    out: &mut Vec<u8>,
    spans: &mut Vec<ScopeEmSpan>,
) {
    let mut cur = lo;
    let max_span = (16 * SIFT_SCOPE_CHUNK_BYTES) as u64;
    while cur < hi {
        let n = (hi - cur).min(max_span) as u32;
        let blob_off = out.len() as u64;
        let packed = pack_raw_subchunks(
            &raw_em[cur as usize..(cur as usize + n as usize)],
            SIFT_SCOPE_BULK_LEVEL,
            host,
        );
        let blob_len = packed.len() as u32;
        out.extend_from_slice(&packed);
        spans.push(ScopeEmSpan {
            raw_off: cur,
            blob_off,
            cube_base: 0,
            raw_len: n,
            blob_len,
            encoded_len: n,
            entries: 0,
        });
        cur += u64::from(n);
    }
}

/// Decodes a delta-varint `ScopeEmSpan` back into `SiftScopeEntityMonthEntry`
/// records (`sift_scope_em_decode`).
pub fn decode_em_span(
    span: &ScopeEmSpan,
    encoded: &[u8],
) -> Result<Vec<SiftScopeEntityMonthEntry>, SiftError> {
    if !(span.raw_len as usize).is_multiple_of(EM_ENTRY_SIZE)
        || encoded.len() != span.encoded_len as usize
    {
        return Err(corrupt("invalid ScopeEmSpan entry length"));
    }
    let n = (span.raw_len as usize) / EM_ENTRY_SIZE;
    let mut cur = WireCur::new(encoded);
    let mut out = Vec::with_capacity(n);
    let mut member = 0u64;
    let mut cube = span.cube_base;
    let mut month = 0i64;

    for _ in 0..n {
        let dm = cur.get_var();
        let dt = unzigzag(cur.get_var());
        let size_and_excl = cur.get_var();
        member = member.wrapping_add(dm);
        if dm != 0 {
            month = 0;
        }
        let next_month = month.checked_add(dt);
        let clen = size_and_excl >> 1;
        if cur.is_bad()
            || next_month.is_none_or(|m| m < i64::from(i32::MIN) || m > i64::from(i32::MAX))
            || clen > u64::from(u32::MAX)
            || clen > u64::MAX - cube
        {
            return Err(corrupt("corrupt delta-varint entity-month span"));
        }
        month = next_month.unwrap_or(0);
        out.push(SiftScopeEntityMonthEntry {
            entity_id: member as i64,
            month_id: month as i32,
            cube_len: clen as u32,
            cube_off: cube,
            is_excl: (size_and_excl & 1) as u8,
            day_mask_len: 0,
            part_slot: 0,
        });
        cube += clen;
    }
    if cur.is_bad() || !cur.at_end() {
        return Err(corrupt("trailing bytes in delta-varint entity-month span"));
    }
    Ok(out)
}
