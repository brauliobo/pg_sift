//! Column-delta pages (`SIFT_PT_COL_DELTA = 42`, `"CDLT"`), indexed directory
//! (`SIFT_PT_COL_DELTA_DIR = 47`, `"CDDR"` ver 1/2), pruned reads, snapshot overlay
//! (`ColDeltaPartMap`), and compaction record remap.
//!
//! Mirrors `src/core/f2/col_delta/*` and `src/table/f2/col_delta/ffi.h`.

mod chain;

pub use chain::read_col_delta_chain;
use core::mem::{offset_of, size_of};

use sift_codec::fib64;
use sift_f2_wire::page::{SIFT_PAGE_CRC_OFF, SIFT_PAGE_PAYLOAD};
use sift_host::{BlockNo, SiftError};

use crate::le;

// ---------------------------------------------------------------------------
// Wire constants & ABI assertions
// ---------------------------------------------------------------------------

pub(crate) const SIFT_COL_DELTA_MAGIC: u32 = 0x4344_4C54; // "CDLT"
pub(crate) const SIFT_COL_DELTA_VERSION: u16 = 1;
pub(crate) const SIFT_COL_DELTA_HDR_SIZE: usize = 64;
pub(crate) const SIFT_COL_DELTA_ENTRY_HDR_SIZE: usize = 32;
pub(crate) const SIFT_COL_DELTA_COL_HDR_SIZE: usize = 4;
pub(crate) const SIFT_COL_DELTA_MAX_PAYLOAD: usize = 3840;
pub(crate) const SIFT_COL_DELTA_MAX_REC_BYTES: usize = 4096;
pub const SIFT_CD_ATT_TID_REMAP: i16 = 0;

pub(crate) const SIFT_CDPG_SEALED: u16 = 1 << 0;
pub(crate) const SIFT_CDPG_DIRTY_TIME0: u16 = 1 << 1;
pub(crate) const SIFT_CDPG_DIRTY_TIME1: u16 = 1 << 2;
pub(crate) const SIFT_CDPG_LEAVES: u16 = 1 << 3;
pub(crate) const SIFT_CDPG_DIRTY_SCOPE: u16 = 1 << 4;
pub(crate) const SIFT_CDPG_CHAIN_MASK: u16 = 1 << 5;
pub(crate) const SIFT_CDPG_KNOWN: u16 = SIFT_CDPG_SEALED
    | SIFT_CDPG_DIRTY_TIME0
    | SIFT_CDPG_DIRTY_TIME1
    | SIFT_CDPG_LEAVES
    | SIFT_CDPG_DIRTY_SCOPE
    | SIFT_CDPG_CHAIN_MASK;

pub(crate) const SIFT_CDENT_FLAG_SUBXID: u8 = 1 << 0;
pub(crate) const SIFT_CDENT_FLAG_NOOP: u8 = 1 << 1;
pub(crate) const SIFT_CDENT_FLAG_HAS_TIME0: u8 = 1 << 2;
pub(crate) const SIFT_CDENT_FLAG_HAS_TIME1: u8 = 1 << 3;
pub(crate) const SIFT_CDENT_FLAG_LEAF_ADDR: u8 = 1 << 4;
pub(crate) const SIFT_CDENT_FLAG_TAG_BYTE: u8 = 1 << 5;
pub(crate) const SIFT_CDENT_FLAG_DIRTY_SCOPE: u8 = 1 << 6;
pub(crate) const SIFT_CDENT_KNOWN: u8 = SIFT_CDENT_FLAG_SUBXID
    | SIFT_CDENT_FLAG_NOOP
    | SIFT_CDENT_FLAG_HAS_TIME0
    | SIFT_CDENT_FLAG_HAS_TIME1
    | SIFT_CDENT_FLAG_LEAF_ADDR
    | SIFT_CDENT_FLAG_TAG_BYTE
    | SIFT_CDENT_FLAG_DIRTY_SCOPE;

pub(crate) const SIFT_CDCOL_IS_NULL: u8 = 1 << 0;
pub(crate) const SIFT_CDCOL_KIND_SHIFT: u8 = 1;
pub(crate) const SIFT_CDCOL_KIND_MASK: u8 = 0x03 << SIFT_CDCOL_KIND_SHIFT;
pub(crate) const SIFT_CDCOL_HAS_TAG: u8 = 1 << 3;
pub(crate) const SIFT_CDCOL_KEY_ABSENT: u8 = 1 << 4;
pub(crate) const SIFT_CDCOL_GROUP_REPLACE: u8 = 1 << 5;
pub(crate) const SIFT_CDCOL_FLAGS_KNOWN: u8 = SIFT_CDCOL_IS_NULL
    | SIFT_CDCOL_KIND_MASK
    | SIFT_CDCOL_HAS_TAG
    | SIFT_CDCOL_KEY_ABSENT
    | SIFT_CDCOL_GROUP_REPLACE;

/// `CDDR` (`SIFT_PT_COL_DELTA_DIR`) constants.
pub(crate) const SIFT_CDDIR_MAGIC: u32 = 0x4344_4452; // "CDDR"
pub(crate) const SIFT_CDDIR_VER_BASE: u16 = 1;
pub(crate) const SIFT_CDDIR_VER_V2: u16 = 2;
pub(crate) const SIFT_CDDIR_CHAIN_MASK: u16 = 1;
pub(crate) const SIFT_CDDIR_HDR_SIZE: usize = 48;
pub(crate) const SIFT_CDDIR_ENTRY_SIZE: usize = 32;
pub(crate) const SIFT_CDDIR_MAX_ENTRIES: usize = 250;

pub(crate) const SIFT_CDD_FLAG_TID_ONLY: u16 = 1 << 0;
pub(crate) const SIFT_CDD_FLAG_HAS_BATCH: u16 = 1 << 1;
pub(crate) const SIFT_CDD_FLAG_HAS_BLOB: u16 = 1 << 2;
pub(crate) const SIFT_CDD_FLAGS_KNOWN: u16 =
    SIFT_CDD_FLAG_TID_ONLY | SIFT_CDD_FLAG_HAS_BATCH | SIFT_CDD_FLAG_HAS_BLOB;

// ---------------------------------------------------------------------------
// Bloom helpers matching `src/core/f2/ffi.h`
// ---------------------------------------------------------------------------

#[inline]
pub const fn cd_att_bit(attnum: i16) -> u64 {
    1u64 << ((attnum as u32) & 63)
}

#[inline]
pub const fn cd_tid_bit(tid: u64) -> u64 {
    1u64 << (fib64(tid >> 16) >> 58)
}

// ---------------------------------------------------------------------------
// Wire structs: CDLT & CDDR
// ---------------------------------------------------------------------------

/// 64-byte `SIFT_PT_COL_DELTA` (`CDLT`) page header.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftColDeltaPageData {
    pub magic: u32,
    pub flags: u16,
    pub nentries: u16,
    pub crc32c: u32,
    pub prev_blk: u32,
    pub version: u16,
    pub chain_pages: u16,
    pub chain_mask: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub part_gen_bloom: u64,
    pub attnum_bloom: u64,
    pub tid_bloom: u64,
}

impl Default for SiftColDeltaPageData {
    fn default() -> Self {
        Self {
            magic: SIFT_COL_DELTA_MAGIC,
            flags: SIFT_CDPG_CHAIN_MASK,
            nentries: 0,
            crc32c: 0,
            prev_blk: BlockNo::INVALID.as_u32(),
            version: SIFT_COL_DELTA_VERSION,
            chain_pages: 1,
            chain_mask: 0,
            min_xid: 0,
            max_xid: 0,
            part_gen_bloom: 0,
            attnum_bloom: 0,
            tid_bloom: 0,
        }
    }
}

le::impl_wire_codec!(SiftColDeltaPageData, SIFT_COL_DELTA_HDR_SIZE, {
    magic,
    flags,
    nentries,
    crc32c,
    prev_blk,
    version,
    chain_pages,
    chain_mask,
    min_xid,
    max_xid,
    part_gen_bloom,
    attnum_bloom,
    tid_bloom,
});

/// 32-byte column-delta entry header (`SiftColDeltaEntryHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftColDeltaEntryHdr {
    pub part_gen: u64,
    pub granule_id: u32,
    pub tid_blk: u32,
    pub tid_off: u16,
    pub row_ordinal: u16,
    pub rec_bytes: u16,
    pub ncols: u8,
    pub flags: u8,
    pub xmin: u32,
    pub cid: u32,
}

impl SiftColDeltaEntryHdr {
    #[inline]
    pub const fn tid(&self) -> u64 {
        ((self.tid_blk as u64) << 16) | (self.tid_off as u64)
    }
}

le::impl_wire_codec!(infallible_encode SiftColDeltaEntryHdr, SIFT_COL_DELTA_ENTRY_HDR_SIZE, {
    part_gen,
    granule_id,
    tid_blk,
    tid_off,
    row_ordinal,
    rec_bytes,
    ncols,
    flags,
    xmin,
    cid,
});

/// 4-byte column header inside a delta record (`SiftColDeltaColHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftColDeltaColHdr {
    pub attnum: i16,
    pub flags: u8,
    pub pad: u8,
}

/// 48-byte `SIFT_PT_COL_DELTA_DIR` (`CDDR` ver 1/2) header.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftColDeltaDirHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub part_id: u32,
    pub nentries: u32,
    pub total_delta_pages: u32,
    pub next_dir_blk: u32,
    pub chain_mask: u32,
    pub min_xid: u64,
    pub max_xid: u64,
}

le::impl_wire_codec!(SiftColDeltaDirHdr, SIFT_CDDIR_HDR_SIZE, {
    magic,
    version,
    flags,
    crc32c,
    part_id,
    nentries,
    total_delta_pages,
    next_dir_blk,
    chain_mask,
    min_xid,
    max_xid,
});

impl SiftColDeltaDirHdr {
    #[inline]
    pub fn decode_le(b: &[u8]) -> Self {
        Self::decode(b).expect("SiftColDeltaDirHdr slice >= 48 bytes")
    }

    #[inline]
    pub fn encode_le(self, b: &mut [u8]) {
        self.encode(b)
            .expect("SiftColDeltaDirHdr slice >= 48 bytes");
    }
}

/// 32-byte `CDDR` directory entry (`SiftColDeltaDirEntry`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftColDeltaDirEntry {
    pub blkno: u32,
    pub nrecs: u16,
    pub flags: u16,
    pub part_gen: u64,
    pub granule_lo: u32,
    pub granule_hi: u32,
    pub attnum_bloom: u64,
}

le::impl_wire_codec!(SiftColDeltaDirEntry, SIFT_CDDIR_ENTRY_SIZE, {
    blkno,
    nrecs,
    flags,
    part_gen,
    granule_lo,
    granule_hi,
    attnum_bloom,
});

impl SiftColDeltaDirEntry {
    #[inline]
    pub fn decode_le(b: &[u8]) -> Self {
        Self::decode(b).expect("SiftColDeltaDirEntry slice >= 32 bytes")
    }
}

const _: () = assert!(size_of::<SiftColDeltaPageData>() == SIFT_COL_DELTA_HDR_SIZE);
const _: () = assert!(offset_of!(SiftColDeltaPageData, crc32c) == SIFT_PAGE_CRC_OFF);
const _: () = assert!(offset_of!(SiftColDeltaPageData, min_xid) == 24);
const _: () = assert!(size_of::<SiftColDeltaEntryHdr>() == SIFT_COL_DELTA_ENTRY_HDR_SIZE);
const _: () = assert!(offset_of!(SiftColDeltaEntryHdr, xmin) == 24);
const _: () = assert!(size_of::<SiftColDeltaColHdr>() == SIFT_COL_DELTA_COL_HDR_SIZE);
const _: () = assert!(size_of::<SiftColDeltaDirHdr>() == SIFT_CDDIR_HDR_SIZE);
const _: () = assert!(offset_of!(SiftColDeltaDirHdr, crc32c) == SIFT_PAGE_CRC_OFF);
const _: () = assert!(offset_of!(SiftColDeltaDirHdr, min_xid) == 32);
const _: () = assert!(size_of::<SiftColDeltaDirEntry>() == SIFT_CDDIR_ENTRY_SIZE);
const _: () = assert!(offset_of!(SiftColDeltaDirEntry, part_gen) == 8);
const _: () = assert!(offset_of!(SiftColDeltaDirEntry, attnum_bloom) == 24);
const _: () = assert!(
    SIFT_CDDIR_HDR_SIZE + SIFT_CDDIR_MAX_ENTRIES * SIFT_CDDIR_ENTRY_SIZE <= SIFT_PAGE_PAYLOAD
);

// ---------------------------------------------------------------------------
// Decoded column values & records
// ---------------------------------------------------------------------------

/// Typed column-delta cell value (mirrors `SiftCellKind` in `SiftColDeltaColHdr`).
#[derive(Clone, Debug, PartialEq)]
pub enum ColDeltaValue {
    Null,
    Int(i64),
    Float(f64),
    Bytes(Vec<u8>),
}

/// One column patch inside a column-delta record.
#[derive(Clone, Debug, PartialEq)]
pub struct ColDeltaPatch {
    pub attnum: i16,
    pub value: ColDeltaValue,
    pub tag: u8,
    pub key_absent: bool,
    pub group_replace: bool,
}

/// Decoded column-delta record (`SiftColDeltaEntryHdr` + column patches).
#[derive(Clone, Debug, PartialEq)]
pub struct ColDeltaRecord {
    pub hdr: SiftColDeltaEntryHdr,
    pub cols: Vec<ColDeltaPatch>,
}

impl ColDeltaRecord {
    /// Encodes this record as an 8-byte aligned wire byte vector.
    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        let mut payload_len = 0usize;
        for c in &self.cols {
            payload_len += SIFT_COL_DELTA_COL_HDR_SIZE;
            match &c.value {
                ColDeltaValue::Null => {}
                ColDeltaValue::Int(_) | ColDeltaValue::Float(_) => payload_len += 8,
                ColDeltaValue::Bytes(b) => {
                    if b.len() > u16::MAX as usize {
                        return Err(SiftError::invalid("ColDelta bytes column exceeds u16::MAX"));
                    }
                    payload_len += 2 + b.len();
                }
            }
        }
        if payload_len > SIFT_COL_DELTA_MAX_PAYLOAD {
            return Err(SiftError::limit(
                "ColDelta record payload exceeds 3840 bytes",
                "Route wide updates to L0 slabs.",
            ));
        }
        let rec_bytes = (SIFT_COL_DELTA_ENTRY_HDR_SIZE + payload_len + 7) & !7;
        if rec_bytes > SIFT_COL_DELTA_MAX_REC_BYTES {
            return Err(SiftError::limit(
                "ColDelta record exceeds 4096 bytes",
                "Route wide updates to L0 slabs.",
            ));
        }

        let mut buf = vec![0u8; rec_bytes];
        let mut hdr = self.hdr;
        hdr.rec_bytes = rec_bytes as u16;
        hdr.ncols = self.cols.len() as u8;
        if self.cols.iter().any(|c| c.tag != 0) {
            hdr.flags |= SIFT_CDENT_FLAG_TAG_BYTE;
        }
        hdr.encode(&mut buf[..SIFT_COL_DELTA_ENTRY_HDR_SIZE]);

        let mut off = SIFT_COL_DELTA_ENTRY_HDR_SIZE;
        for c in &self.cols {
            let (kind_bits, is_null) = match &c.value {
                ColDeltaValue::Null => (0u8, true),
                ColDeltaValue::Int(_) => (0u8, false),
                ColDeltaValue::Float(_) => (1u8, false),
                ColDeltaValue::Bytes(_) => (2u8, false),
            };
            let mut flags =
                (kind_bits << SIFT_CDCOL_KIND_SHIFT) | if is_null { SIFT_CDCOL_IS_NULL } else { 0 };
            if c.tag != 0 {
                flags |= SIFT_CDCOL_HAS_TAG;
            }
            if c.key_absent {
                flags |= SIFT_CDCOL_KEY_ABSENT;
            }
            if c.group_replace {
                flags |= SIFT_CDCOL_GROUP_REPLACE;
            }
            le::put_i16_at(&mut buf, off, c.attnum);
            buf[off + 2] = flags;
            buf[off + 3] = c.tag;
            off += SIFT_COL_DELTA_COL_HDR_SIZE;
            match &c.value {
                ColDeltaValue::Null => {}
                ColDeltaValue::Int(v) => {
                    le::put_i64_at(&mut buf, off, *v);
                    off += 8;
                }
                ColDeltaValue::Float(f) => {
                    le::put_u64_at(&mut buf, off, f.to_bits());
                    off += 8;
                }
                ColDeltaValue::Bytes(b) => {
                    le::put_u16_at(&mut buf, off, b.len() as u16);
                    off += 2;
                    buf[off..off + b.len()].copy_from_slice(b);
                    off += b.len();
                }
            }
        }
        Ok(buf)
    }

    /// Decodes one record from `bytes`, returning `(record, consumed_bytes)`.
    pub fn decode(bytes: &[u8]) -> Result<(Self, usize), SiftError> {
        let hdr = SiftColDeltaEntryHdr::decode(bytes)?;
        let rec_bytes = usize::from(hdr.rec_bytes);
        if rec_bytes < SIFT_COL_DELTA_ENTRY_HDR_SIZE
            || (rec_bytes & 7) != 0
            || rec_bytes > SIFT_COL_DELTA_MAX_REC_BYTES
            || rec_bytes > bytes.len()
            || (hdr.flags & !SIFT_CDENT_KNOWN) != 0
        {
            return Err(SiftError::corrupt_index(format!(
                "ColDelta record header invalid (rec_bytes={rec_bytes})."
            )));
        }
        let mut cols = Vec::with_capacity(usize::from(hdr.ncols));
        let mut off = SIFT_COL_DELTA_ENTRY_HDR_SIZE;
        for _ in 0..hdr.ncols {
            if off + SIFT_COL_DELTA_COL_HDR_SIZE > rec_bytes {
                return Err(SiftError::corrupt_index(
                    "ColDelta column header truncated.",
                ));
            }
            let attnum = le::i16_at(bytes, off);
            let flags = bytes[off + 2];
            let pad = bytes[off + 3];
            off += SIFT_COL_DELTA_COL_HDR_SIZE;
            if (flags & !SIFT_CDCOL_FLAGS_KNOWN) != 0 {
                return Err(SiftError::corrupt_index(format!(
                    "ColDelta column flags 0x{flags:02x} invalid."
                )));
            }
            let kind = (flags & SIFT_CDCOL_KIND_MASK) >> SIFT_CDCOL_KIND_SHIFT;
            let value = if (flags & SIFT_CDCOL_IS_NULL) != 0 {
                ColDeltaValue::Null
            } else {
                decode_col_delta_value(&bytes[..rec_bytes], &mut off, kind)?
            };
            cols.push(ColDeltaPatch {
                attnum,
                value,
                tag: if (flags & SIFT_CDCOL_HAS_TAG) != 0 {
                    pad
                } else {
                    0
                },
                key_absent: (flags & SIFT_CDCOL_KEY_ABSENT) != 0,
                group_replace: (flags & SIFT_CDCOL_GROUP_REPLACE) != 0,
            });
        }
        Ok((Self { hdr, cols }, rec_bytes))
    }
}

fn take_checked<'a>(
    rec: &'a [u8],
    off: &mut usize,
    n: usize,
    what: &str,
) -> Result<&'a [u8], SiftError> {
    if *off + n > rec.len() {
        return Err(SiftError::corrupt_index(format!(
            "ColDelta {what} truncated."
        )));
    }
    let slice = &rec[*off..*off + n];
    *off += n;
    Ok(slice)
}

fn decode_col_delta_value(
    rec: &[u8],
    off: &mut usize,
    kind: u8,
) -> Result<ColDeltaValue, SiftError> {
    match kind {
        0 => Ok(ColDeltaValue::Int(le::i64_at(
            take_checked(rec, off, 8, "int value")?,
            0,
        ))),
        1 => Ok(ColDeltaValue::Float(f64::from_bits(le::u64_at(
            take_checked(rec, off, 8, "float value")?,
            0,
        )))),
        2 => {
            let len = usize::from(le::u16_at(take_checked(rec, off, 2, "string length")?, 0));
            Ok(ColDeltaValue::Bytes(
                take_checked(rec, off, len, "string bytes")?.to_vec(),
            ))
        }
        _ => Err(SiftError::corrupt_index(format!(
            "ColDelta unknown cell kind {kind}."
        ))),
    }
}

// ---------------------------------------------------------------------------
// Snapshot overlay (`ColDeltaPartMap`) & compaction remap
// ---------------------------------------------------------------------------

/// ZigZag-encodes a signed 64-bit delta into unsigned space (`col_delta_types.rs:zigzag`).
#[inline]
pub const fn zigzag_i64(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

/// ZigZag-decodes an unsigned 64-bit value back into signed space (`col_delta_types.rs:unzigzag`).
#[inline]
pub const fn unzigzag_u64(v: u64) -> i64 {
    ((v >> 1) as i64) ^ (-((v & 1) as i64))
}

/// Encoded LEB128 varint byte length for `v`.
#[inline]
pub const fn varint_len_u64(mut v: u64) -> u32 {
    let mut n = 1u32;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

/// Writes LEB128 varint `v` into `dst[*pos..]`, advancing `*pos`.
#[inline]
pub fn put_varint_u64(mut v: u64, dst: &mut [u8], pos: &mut usize) {
    while v >= 0x80 {
        dst[*pos] = ((v as u8) & 0x7F) | 0x80;
        *pos += 1;
        v >>= 7;
    }
    dst[*pos] = v as u8;
    *pos += 1;
}

/// Decodes a bounded LEB128 `u64` varint from `src`, returning `(bytes_consumed, value)`.
pub fn decode_varint_u64(src: &[u8]) -> Option<(usize, u64)> {
    let mut val = 0u64;
    let mut shift = 0u32;
    for (idx, &b) in src.iter().enumerate() {
        if shift == 63 && b > 1 {
            return None;
        }
        val |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Some((idx + 1, val));
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
    None
}

/// Decodes a bounded LEB128 `u32` varint from `src`, returning `(bytes_consumed, value)`.
pub fn decode_varint_u32(src: &[u8]) -> Option<(usize, u64)> {
    let (n, v) = decode_varint_u64(src)?;
    if v > u64::from(u32::MAX) {
        return None;
    }
    Some((n, v))
}
