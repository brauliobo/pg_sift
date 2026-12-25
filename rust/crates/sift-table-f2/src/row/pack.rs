//! `SEC_ROW_PACK` (`RPK2` v1 & v2) 64-row LZ4 micro-row-store (`src/table/f2/row/pack.{h,c}`).
//!
//! Wire layout (100% bit-identical to C):
//! - `SiftRowPackHdr` (32 B)
//! - `SiftRowPackCol[ncols]` (16 B each)
//! - `meta_crc: u32` (v2 only: CRC32C of `hdr + cols`)
//! - 8-byte aligned `dir_off`: `SiftRowPackBlockEntry[nblocks]` (16 B in v1) or
//!   `SiftRowPackBlockEntryV2[nblocks]` (20 B in v2, with per-block CRC32C of
//!   `base (16 B) + stored block bytes`)
//! - 8-byte aligned `data_off`: 8-byte aligned compressed/raw 64-row blocks.
//!
//! Uncompressed block layout:
//! - `row_off[nrows + 1]: u32` (offset from start of block)
//! - For each row: `tid: u64`, `null_bm[(ncols + 7) / 8]`, `fixed_bytes: u16`,
//!   non-null fixed-width columns (int delta from `base` in `width` bytes; f64 8 B),
//!   non-null string columns (`len: u16` or `0xFFFF` external sentinel, then bytes).

use core::mem::{offset_of, size_of};
use sift_abi::align::align8;
use sift_abi::bytes::put_i64_at;
use sift_abi::bytes::put_u16_at;
use sift_abi::bytes::put_u32_at;
use sift_abi::bytes::put_u64_at;
use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;

use sift_f2_l0::{Cell, ColValues, RowBuf};
use sift_f2_wire::page::{Crc32cHasher, crc32c};
use sift_granule::ColKind;
use sift_host::{Host, SiftError};

/// Magic word of `SEC_ROW_PACK` (`"RPK2"`).
pub const SIFT_ROW_PACK_MAGIC: u32 = 0x5250_4B32;
pub const SIFT_ROW_PACK_VER_1: u16 = 1;
pub const SIFT_ROW_PACK_VER: u16 = 2;
pub const SIFT_ROW_PACK_ROWS: usize = 64;
pub const SIFT_ROW_PACK_INLINE_MAX: usize = 128;
pub const SIFT_ROW_PACK_EXT_SENTINEL: u16 = 0xFFFF;
pub const SIFT_ROW_PACK_SHARE_PERCENT: u64 = 40;
pub const SIFT_ROW_PACK_SAMPLE_BLOCKS: usize = 4;

pub const SIFT_RPACK_CODEC_RAW: u16 = 0;
pub const SIFT_RPACK_CODEC_LZ4: u16 = 1;
pub const SIFT_RPACK_CODEC_MASK: u16 = 0xF;

pub const SIFT_RPACK_FLAG_NONE: u16 = 0;
pub const SIFT_RPACK_FLAG_HAS_WIDE: u16 = 1 << 0;
const SIFT_RPACK_FLAGS_KNOWN: u16 = SIFT_RPACK_FLAG_HAS_WIDE;

const RPACK_KIND_INT: u8 = 0;
const RPACK_KIND_F8: u8 = 1;
const RPACK_KIND_STR: u8 = 2;

/// 32-byte `SiftRowPackHdr` wire header.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftRowPackHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub ncols: u16,
    pub rows_per_blk: u16,
    pub nblocks: u32,
    pub nrows: u32,
    pub dir_off: u32,
    pub data_off: u64,
}

const _: () = assert!(size_of::<SiftRowPackHdr>() == 32);
const _: () = assert!(offset_of!(SiftRowPackHdr, nblocks) == 12);
const _: () = assert!(offset_of!(SiftRowPackHdr, data_off) == 24);

/// 16-byte `SiftRowPackBlockEntry` (v1 directory entry & v2 base).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftRowPackBlockEntry {
    pub off_qwords: u32,
    pub comp_len: u32,
    pub raw_len: u32,
    pub nrows: u16,
    pub codec_flags: u16,
}

const _: () = assert!(size_of::<SiftRowPackBlockEntry>() == 16);
const _: () = assert!(offset_of!(SiftRowPackBlockEntry, raw_len) == 8);
const _: () = assert!(offset_of!(SiftRowPackBlockEntry, codec_flags) == 14);

/// 20-byte `SiftRowPackBlockEntryV2` (v2 directory entry with CRC32C).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftRowPackBlockEntryV2 {
    pub base: SiftRowPackBlockEntry,
    pub crc32c: u32,
}

const _: () = assert!(size_of::<SiftRowPackBlockEntryV2>() == 20);

/// 16-byte `SiftRowPackCol` column descriptor.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftRowPackCol {
    pub kind: u8,
    pub width: u8,
    pub pad16: u16,
    pub pad32: u32,
    pub base: i64,
}

const _: () = assert!(size_of::<SiftRowPackCol>() == 16);

impl SiftRowPackHdr {
    pub fn encode(&self, dst: &mut [u8]) {
        put_u32_at(dst, 0, self.magic);
        put_u16_at(dst, 4, self.version);
        put_u16_at(dst, 6, self.flags);
        put_u16_at(dst, 8, self.ncols);
        put_u16_at(dst, 10, self.rows_per_blk);
        put_u32_at(dst, 12, self.nblocks);
        put_u32_at(dst, 16, self.nrows);
        put_u32_at(dst, 20, self.dir_off);
        put_u64_at(dst, 24, self.data_off);
    }

    pub fn decode(src: &[u8]) -> Result<Self, SiftError> {
        if src.len() < 32 {
            return Err(crate::corrupt_data("RPK2 header truncated"));
        }
        Ok(Self {
            magic: u32_at(src, 0),
            version: u16_at(src, 4),
            flags: u16_at(src, 6),
            ncols: u16_at(src, 8),
            rows_per_blk: u16_at(src, 10),
            nblocks: u32_at(src, 12),
            nrows: u32_at(src, 16),
            dir_off: u32_at(src, 20),
            data_off: u64_at(src, 24),
        })
    }
}

impl SiftRowPackCol {
    pub fn encode(&self, dst: &mut [u8]) {
        dst[0] = self.kind;
        dst[1] = self.width;
        put_u16_at(dst, 2, self.pad16);
        put_u32_at(dst, 4, self.pad32);
        put_i64_at(dst, 8, self.base);
    }

    pub fn decode(src: &[u8]) -> Result<Self, SiftError> {
        if src.len() < 16 {
            return Err(crate::corrupt_data("RPK2 column descriptor truncated"));
        }
        Ok(Self {
            kind: src[0],
            width: src[1],
            pad16: u16_at(src, 2),
            pad32: u32_at(src, 4),
            base: sift_abi::bytes::i64_at(src, 8),
        })
    }

    fn is_valid(self) -> bool {
        if self.pad16 != 0 || self.pad32 != 0 {
            return false;
        }
        match self.kind {
            RPACK_KIND_INT => matches!(self.width, 1 | 2 | 4 | 8),
            RPACK_KIND_F8 => self.width == 8,
            RPACK_KIND_STR => self.width == 0,
            _ => false,
        }
    }
}

impl SiftRowPackBlockEntry {
    pub fn encode_bytes(&self) -> [u8; 16] {
        let mut dst = [0u8; 16];
        put_u32_at(&mut dst, 0, self.off_qwords);
        put_u32_at(&mut dst, 4, self.comp_len);
        put_u32_at(&mut dst, 8, self.raw_len);
        put_u16_at(&mut dst, 12, self.nrows);
        put_u16_at(&mut dst, 14, self.codec_flags);
        dst
    }

    pub fn decode(src: &[u8]) -> Result<Self, SiftError> {
        if src.len() < 16 {
            return Err(crate::corrupt_data("RPK2 block entry truncated"));
        }
        Ok(Self {
            off_qwords: u32_at(src, 0),
            comp_len: u32_at(src, 4),
            raw_len: u32_at(src, 8),
            nrows: u16_at(src, 12),
            codec_flags: u16_at(src, 14),
        })
    }
}

/// Decompressed 64-row block (`SiftRowPackBlk`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RowPackBlock {
    pub nrows: u32,
    pub cols: Vec<SiftRowPackCol>,
    pub raw: Vec<u8>,
}

/// Result of reading one cell from a [`RowPackRow`].
#[derive(Clone, Debug, PartialEq)]
pub enum RowPackCell {
    Null,
    Value(Cell),
    /// String exceeded 128 bytes or carried a non-zero tag (fetch from `SEC_GRANULES`).
    External,
}

/// Pre-indexed single row extracted from a [`RowPackBlock`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RowPackRow {
    pub tid: u64,
    pub cols: Vec<SiftRowPackCol>,
    pub row_bytes: Vec<u8>,
    /// Offset into `row_bytes` for each column (`u32::MAX` == NULL).
    pub offsets: Vec<u32>,
}

const RPACK_NO_VALUE: u32 = u32::MAX;

#[inline]
const fn null_bytes(ncols: usize) -> usize {
    ncols.div_ceil(8)
}

#[inline]
pub(crate) const fn width_of(range: u64) -> u8 {
    if range <= u8::MAX as u64 {
        1
    } else if range <= u16::MAX as u64 {
        2
    } else if range <= u32::MAX as u64 {
        4
    } else {
        8
    }
}

fn block_crc(entry: &SiftRowPackBlockEntry, stored: &[u8]) -> u32 {
    let mut h = Crc32cHasher::new();
    h.update(&entry.encode_bytes());
    h.update(stored);
    h.finalize()
}

fn kind_to_u8(k: ColKind) -> u8 {
    match k {
        ColKind::Int => RPACK_KIND_INT,
        ColKind::F8 => RPACK_KIND_F8,
        ColKind::Str => RPACK_KIND_STR,
    }
}

/// Builds a `SEC_ROW_PACK` v2 section from `rb` using the default 40% share cap.
pub fn build_row_pack<H: Host>(
    host: &H,
    rb: &RowBuf,
    granules_len: u64,
) -> Result<Option<Vec<u8>>, SiftError> {
    build_row_pack_with_share(host, rb, granules_len, SIFT_ROW_PACK_SHARE_PERCENT)
}

/// Builds a `SEC_ROW_PACK` v2 section from `rb`, returning `None` if the schema
/// is ineligible (element groups, non-string exceptions) or exceeds `share_percent`
/// of `granules_len` (when `granules_len > 0`).
pub fn build_row_pack_with_share<H: Host>(
    host: &H,
    rb: &RowBuf,
    granules_len: u64,
    share_percent: u64,
) -> Result<Option<Vec<u8>>, SiftError> {
    let nrows = rb.len();
    let ncols = rb.cols.len();
    if nrows == 0 || ncols == 0 || ncols > usize::from(u16::MAX) {
        return Ok(None);
    }
    if !rb.groups.is_empty() {
        return Ok(None);
    }

    let mut cols = Vec::with_capacity(ncols);
    for col in &rb.cols {
        let kind = col.values.kind();
        if kind != ColKind::Str && col.has_tags && col.tags.iter().any(|&v| v != 0) {
            return Ok(None);
        }
        let mut pc = SiftRowPackCol {
            kind: kind_to_u8(kind),
            width: if kind == ColKind::F8 { 8 } else { 0 },
            pad16: 0,
            pad32: 0,
            base: 0,
        };
        if let ColValues::Int(vals) = &col.values {
            let mut lo = i64::MAX;
            let mut hi = i64::MIN;
            for (r, &v) in vals.iter().enumerate() {
                if !col.isnull[r] {
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
            }
            if lo <= hi {
                pc.base = lo;
                pc.width = width_of((hi as u64).wrapping_sub(lo as u64));
            } else {
                pc.base = 0;
                pc.width = 1;
            }
        }
        cols.push(pc);
    }

    let nblocks = nrows.div_ceil(SIFT_ROW_PACK_ROWS);
    let meta_len = 32 + ncols * 16;
    let dir_off = align8(meta_len + 4);
    let data_off = align8(dir_off + nblocks * 20);
    let mut out = vec![0u8; data_off];
    let mut entries = Vec::with_capacity(nblocks);
    let mut has_wide = false;
    let mut sampled_bytes = 0u64;
    let sample_blocks = SIFT_ROW_PACK_SAMPLE_BLOCKS.min(nblocks);
    let nbm = null_bytes(ncols);
    let mut null_bm = vec![0u8; nbm];
    let mut raw = Vec::new();

    for b in 0..nblocks {
        let from = b * SIFT_ROW_PACK_ROWS;
        let n = SIFT_ROW_PACK_ROWS.min(nrows - from);
        raw.clear();
        raw.resize((n + 1) * 4, 0);
        let mut row_offs = Vec::with_capacity(n + 1);

        for i in 0..n {
            let r = from + i;
            row_offs.push(raw.len() as u32);
            null_bm.fill(0);
            for (c, col) in rb.cols.iter().enumerate() {
                let is_null = col.isnull[r] && (!col.has_tags || col.tags[r] == 0);
                if is_null {
                    null_bm[c / 8] |= 1u8 << (c % 8);
                }
            }
            raw.extend_from_slice(&rb.tid[r].to_le_bytes());
            raw.extend_from_slice(&null_bm);
            let fixed_at = raw.len();
            raw.extend_from_slice(&0u16.to_le_bytes());
            for (c, col) in rb.cols.iter().enumerate() {
                let kind = col.values.kind();
                if kind == ColKind::Str || (null_bm[c / 8] & (1u8 << (c % 8))) != 0 {
                    continue;
                }
                match &col.values {
                    ColValues::F8(fv) => raw.extend_from_slice(&fv[r].to_bits().to_le_bytes()),
                    ColValues::Int(iv) => {
                        let delta = (iv[r] as u64).wrapping_sub(cols[c].base as u64);
                        raw.extend_from_slice(&delta.to_le_bytes()[..usize::from(cols[c].width)]);
                    }
                    ColValues::Str(_) => {}
                }
            }
            let fixed_bytes = (raw.len() - fixed_at - 2) as u16;
            put_u16_at(&mut raw, fixed_at, fixed_bytes);
            for (c, col) in rb.cols.iter().enumerate() {
                let kind = col.values.kind();
                if kind != ColKind::Str || (null_bm[c / 8] & (1u8 << (c % 8))) != 0 {
                    continue;
                }
                if let ColValues::Str(vals) = &col.values {
                    let has_tag = col.has_tags && col.tags[r] != 0;
                    let bytes = &vals[r];
                    if has_tag || bytes.len() > SIFT_ROW_PACK_INLINE_MAX {
                        has_wide = true;
                        raw.extend_from_slice(&SIFT_ROW_PACK_EXT_SENTINEL.to_le_bytes());
                    } else {
                        raw.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
                        raw.extend_from_slice(bytes);
                    }
                }
            }
        }
        row_offs.push(raw.len() as u32);
        for (i, &off) in row_offs.iter().enumerate() {
            put_u32_at(&mut raw, i * 4, off);
        }

        let off_qwords = ((out.len() - data_off) / 8) as u32;
        let mut base = SiftRowPackBlockEntry {
            off_qwords,
            comp_len: raw.len() as u32,
            raw_len: raw.len() as u32,
            nrows: n as u16,
            codec_flags: SIFT_RPACK_CODEC_RAW,
        };
        let cap = raw.len().saturating_add(raw.len() / 255).saturating_add(16);
        let mut comp = vec![0u8; cap];
        let stored: &[u8] = match host.lz4_compress(&raw, &mut comp) {
            Ok(clen) if clen > 0 && clen < raw.len() => {
                base.comp_len = clen as u32;
                base.codec_flags = SIFT_RPACK_CODEC_LZ4;
                &comp[..clen]
            }
            _ => &raw,
        };
        let crc = block_crc(&base, stored);
        out.extend_from_slice(stored);
        let pad = align8(out.len()) - out.len();
        out.resize(out.len() + pad, 0);
        entries.push(SiftRowPackBlockEntryV2 { base, crc32c: crc });

        if b < SIFT_ROW_PACK_SAMPLE_BLOCKS {
            sampled_bytes = sampled_bytes.saturating_add(u64::from(base.comp_len));
        }
        if granules_len > 0 && b + 1 == sample_blocks {
            let est = (sampled_bytes as f64) * (nblocks as f64) / (sample_blocks as f64) * 100.0;
            if est > (granules_len as f64) * (share_percent as f64) {
                return Ok(None);
            }
        }
    }

    let hdr = SiftRowPackHdr {
        magic: SIFT_ROW_PACK_MAGIC,
        version: SIFT_ROW_PACK_VER,
        flags: if has_wide {
            SIFT_RPACK_FLAG_HAS_WIDE
        } else {
            SIFT_RPACK_FLAG_NONE
        },
        ncols: ncols as u16,
        rows_per_blk: SIFT_ROW_PACK_ROWS as u16,
        nblocks: nblocks as u32,
        nrows: nrows as u32,
        dir_off: dir_off as u32,
        data_off: data_off as u64,
    };
    hdr.encode(&mut out[..32]);
    for (i, col) in cols.iter().enumerate() {
        col.encode(&mut out[32 + i * 16..32 + (i + 1) * 16]);
    }
    let meta_crc = crc32c(&out[..meta_len]);
    put_u32_at(&mut out, meta_len, meta_crc);
    for (i, e) in entries.iter().enumerate() {
        let pos = dir_off + i * 20;
        out[pos..pos + 16].copy_from_slice(&e.base.encode_bytes());
        put_u32_at(&mut out, pos + 16, e.crc32c);
    }

    Ok(Some(out))
}

fn decode_meta(section: &[u8]) -> Result<(SiftRowPackHdr, Vec<SiftRowPackCol>), SiftError> {
    let hdr = SiftRowPackHdr::decode(section)?;
    if hdr.magic != SIFT_ROW_PACK_MAGIC {
        return Err(crate::corrupt_data("RPK2 magic mismatch"));
    }
    if hdr.version != SIFT_ROW_PACK_VER_1 && hdr.version != SIFT_ROW_PACK_VER {
        return Err(crate::corrupt_data(format!(
            "unsupported RPK2 version {}",
            hdr.version
        )));
    }
    if (hdr.flags & !SIFT_RPACK_FLAGS_KNOWN) != 0
        || hdr.ncols == 0
        || usize::from(hdr.rows_per_blk) != SIFT_ROW_PACK_ROWS
    {
        return Err(crate::corrupt_data("invalid RPK2 header fields"));
    }
    let meta_len = 32usize + usize::from(hdr.ncols) * 16;
    if section.len() < meta_len {
        return Err(crate::corrupt_data("RPK2 column array truncated"));
    }
    if hdr.version >= SIFT_ROW_PACK_VER {
        if section.len() < meta_len + 4 {
            return Err(crate::corrupt_data("RPK2 meta CRC truncated"));
        }
        let stored_crc = u32_at(section, meta_len);
        if crc32c(&section[..meta_len]) != stored_crc {
            return Err(crate::corrupt_data("RPK2 header CRC32C mismatch"));
        }
    }
    let mut cols = Vec::with_capacity(usize::from(hdr.ncols));
    for i in 0..usize::from(hdr.ncols) {
        let c = SiftRowPackCol::decode(&section[32 + i * 16..32 + (i + 1) * 16])?;
        if !c.is_valid() {
            return Err(crate::corrupt_data("invalid RPK2 column descriptor"));
        }
        cols.push(c);
    }
    Ok((hdr, cols))
}

/// Reads and verifies one 64-row block from a `SEC_ROW_PACK` v1 or v2 section.
pub fn read_row_pack_block<H: Host>(
    host: &H,
    section: &[u8],
    blk: u32,
) -> Result<RowPackBlock, SiftError> {
    let (hdr, cols) = decode_meta(section)?;
    if blk >= hdr.nblocks {
        return Err(crate::corrupt_data(format!(
            "RPK2 block {blk} >= nblocks {}",
            hdr.nblocks
        )));
    }
    let ent_size = if hdr.version >= SIFT_ROW_PACK_VER {
        20usize
    } else {
        16usize
    };
    let ent_off = hdr.dir_off as usize + (blk as usize) * ent_size;
    if ent_off + ent_size > section.len() {
        return Err(crate::corrupt_data("RPK2 block directory entry truncated"));
    }
    let base = SiftRowPackBlockEntry::decode(&section[ent_off..ent_off + 16])?;
    if base.nrows == 0 || usize::from(base.nrows) > SIFT_ROW_PACK_ROWS {
        return Err(crate::corrupt_data("RPK2 block nrows out of range"));
    }
    let codec = base.codec_flags & SIFT_RPACK_CODEC_MASK;
    if (base.codec_flags & !SIFT_RPACK_CODEC_MASK) != 0
        || (codec != SIFT_RPACK_CODEC_RAW && codec != SIFT_RPACK_CODEC_LZ4)
    {
        return Err(crate::corrupt_data("RPK2 invalid codec_flags"));
    }
    let data_start = (hdr.data_off as usize)
        .checked_add((base.off_qwords as usize).saturating_mul(8))
        .ok_or_else(|| crate::corrupt_data("RPK2 data_off overflow"))?;
    let data_end = data_start
        .checked_add(base.comp_len as usize)
        .ok_or_else(|| crate::corrupt_data("RPK2 comp_len overflow"))?;
    if data_end > section.len() {
        return Err(crate::corrupt_data("RPK2 block payload out of bounds"));
    }
    let stored = &section[data_start..data_end];
    if hdr.version >= SIFT_ROW_PACK_VER {
        let expected_crc = u32_at(section, ent_off + 16);
        if block_crc(&base, stored) != expected_crc {
            return Err(crate::corrupt_data(format!(
                "RPK2 block {blk} CRC32C mismatch"
            )));
        }
    }

    let raw = if codec == SIFT_RPACK_CODEC_LZ4 {
        let mut dst = vec![0u8; base.raw_len as usize];
        host.lz4_decompress(stored, &mut dst)?;
        dst
    } else {
        if base.comp_len != base.raw_len {
            return Err(crate::corrupt_data("RPK2 raw block comp_len != raw_len"));
        }
        stored.to_vec()
    };

    let off_table_bytes = (usize::from(base.nrows) + 1) * 4;
    if raw.len() < off_table_bytes {
        return Err(crate::corrupt_data("RPK2 decompressed block truncated"));
    }
    let mut prev = off_table_bytes as u32;
    for i in 0..=usize::from(base.nrows) {
        let cur = u32_at(&raw, i * 4);
        if cur < prev || (cur as usize) > raw.len() {
            return Err(crate::corrupt_data("RPK2 row offset table non-monotonic"));
        }
        prev = cur;
    }

    Ok(RowPackBlock {
        nrows: u32::from(base.nrows),
        cols,
        raw,
    })
}

/// Verifies every block and row count of a `SEC_ROW_PACK` section (`sift_row_pack_check`).
pub fn verify_row_pack<H: Host>(
    host: &H,
    section: &[u8],
    expected_nrows: u64,
) -> Result<(), SiftError> {
    let (hdr, _) = decode_meta(section)?;
    if u64::from(hdr.nrows) != expected_nrows {
        return Err(crate::corrupt_data(format!(
            "RPK2 nrows {} != part nrows {expected_nrows}",
            hdr.nrows
        )));
    }
    let mut total = 0u64;
    for b in 0..hdr.nblocks {
        let blk = read_row_pack_block(host, section, b)?;
        total += u64::from(blk.nrows);
        for r in 0..blk.nrows {
            let _ = blk.extract_row(r)?;
        }
    }
    if total != expected_nrows {
        return Err(crate::corrupt_data(
            "RPK2 block row sum mismatch with part nrows",
        ));
    }
    Ok(())
}

impl RowPackBlock {
    /// Returns true if `row` within this block holds `tid` (`sift_row_pack_holds`).
    pub fn holds_tid(&self, row: u32, tid: u64) -> bool {
        if row >= self.nrows {
            return false;
        }
        let off = u32_at(&self.raw, (row as usize) * 4) as usize;
        if off + 8 > self.raw.len() {
            return false;
        }
        u64_at(&self.raw, off) == tid
    }

    /// Extracts and indexes `row` within this block (`sift_row_pack_row`).
    pub fn extract_row(&self, row: u32) -> Result<RowPackRow, SiftError> {
        if row >= self.nrows {
            return Err(crate::corrupt_data("RPK2 row index out of range"));
        }
        let start = u32_at(&self.raw, (row as usize) * 4) as usize;
        let end = u32_at(&self.raw, ((row as usize) + 1) * 4) as usize;
        let slice = self
            .raw
            .get(start..end)
            .ok_or_else(|| crate::corrupt_data("RPK2 row slice out of bounds"))?;

        let ncols = self.cols.len();
        let nbm = null_bytes(ncols);
        if slice.len() < 8 + nbm + 2 {
            return Err(crate::corrupt_data("RPK2 row header truncated"));
        }
        let tid = u64_at(slice, 0);
        let null_bm = &slice[8..8 + nbm];
        let fixed_bytes = usize::from(u16_at(slice, 8 + nbm));
        let fixed_start = 8 + nbm + 2;
        let str_start = fixed_start + fixed_bytes;
        if str_start > slice.len() {
            return Err(crate::corrupt_data("RPK2 row fixed_bytes out of bounds"));
        }

        let mut offsets = vec![RPACK_NO_VALUE; ncols];
        let mut pos = fixed_start;
        for (c, col) in self.cols.iter().enumerate() {
            if col.kind == RPACK_KIND_STR || (null_bm[c / 8] & (1u8 << (c % 8))) != 0 {
                continue;
            }
            let w = usize::from(col.width);
            if pos + w > str_start {
                return Err(crate::corrupt_data("RPK2 fixed column truncated"));
            }
            offsets[c] = pos as u32;
            pos += w;
        }
        if pos != str_start {
            return Err(crate::corrupt_data("RPK2 fixed section size mismatch"));
        }

        pos = str_start;
        for (c, col) in self.cols.iter().enumerate() {
            if col.kind != RPACK_KIND_STR || (null_bm[c / 8] & (1u8 << (c % 8))) != 0 {
                continue;
            }
            if pos + 2 > slice.len() {
                return Err(crate::corrupt_data("RPK2 string length truncated"));
            }
            offsets[c] = pos as u32;
            let len = u16_at(slice, pos);
            pos += 2;
            if len != SIFT_ROW_PACK_EXT_SENTINEL {
                let n = usize::from(len);
                if pos + n > slice.len() {
                    return Err(crate::corrupt_data("RPK2 string payload truncated"));
                }
                pos += n;
            }
        }
        if pos != slice.len() {
            return Err(crate::corrupt_data("RPK2 trailing bytes in row"));
        }

        Ok(RowPackRow {
            tid,
            cols: self.cols.clone(),
            row_bytes: slice.to_vec(),
            offsets,
        })
    }
}

impl RowPackRow {
    /// Decodes column `col` of this row (`sift_row_pack_cell`).
    pub fn cell(&self, col: usize) -> Result<RowPackCell, SiftError> {
        let Some(&off) = self.offsets.get(col) else {
            return Err(crate::invalid(format!("RPK2 column {col} out of range")));
        };
        if off == RPACK_NO_VALUE {
            return Ok(RowPackCell::Null);
        }
        let off = off as usize;
        let desc = self.cols[col];
        match desc.kind {
            RPACK_KIND_INT => {
                let mut raw_bytes = [0u8; 8];
                let w = usize::from(desc.width);
                raw_bytes[..w].copy_from_slice(&self.row_bytes[off..off + w]);
                let delta = u64::from_le_bytes(raw_bytes);
                let val = (desc.base as u64).wrapping_add(delta) as i64;
                Ok(RowPackCell::Value(Cell::int(val)))
            }
            RPACK_KIND_F8 => {
                let bits = u64_at(&self.row_bytes, off);
                Ok(RowPackCell::Value(Cell::f8(f64::from_bits(bits))))
            }
            RPACK_KIND_STR => {
                let len = u16_at(&self.row_bytes, off);
                if len == SIFT_ROW_PACK_EXT_SENTINEL {
                    Ok(RowPackCell::External)
                } else {
                    let s = &self.row_bytes[off + 2..off + 2 + usize::from(len)];
                    Ok(RowPackCell::Value(Cell::bytes(s.to_vec())))
                }
            }
            _ => Err(crate::corrupt_data("RPK2 unknown column kind")),
        }
    }
}
