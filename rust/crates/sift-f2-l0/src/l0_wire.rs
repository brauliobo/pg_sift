//! Format 2.0–2.5 L0 slab, sharded directory (`L0SD`), heap-reference (`SiftL0HeapRef`),
//! and batch header wire definitions matching `src/col/f2/l0/{slab,shard_dir,href,xlog}.h`.

use sift_f2_wire::page::{
    BLCKSZ, PageReader, PageWriter, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD, SiftPageType,
};
use sift_host::SiftError;

use crate::wire::{
    INVALID_BLOCK_NO, INVALID_FULL_XID, KeyBound, SIFT_BOUND_BYTES, fxid_is_valid, pack_tid,
    put_u16, put_u32, put_u64, read_u16, read_u32, read_u64, tid_block, tid_offset,
};

pub const SIFT_L0_SLAB_MAGIC: u32 = 0x4C30_5342; // "L0SB"
pub const SIFT_L0_SHARD_DIR_MAGIC: u32 = 0x4C30_5344; // "L0SD"

pub const SIFT_L0_SLAB_SEALED: u16 = 1 << 0;
pub const SIFT_L0_SLAB_SHARD_DIR: u16 = 1 << 1;
pub const SIFT_L0_SLAB_REV: u16 = 1 << 2;
pub const SIFT_L0_SLAB_HEAPREF: u16 = 1 << 3;
pub const SIFT_L0_SLAB_NOCRC_OPEN: u16 = 1 << 4;

pub const SIFT_L0_SLAB_MAX_PAGES: u32 = 512;
pub const SIFT_L0_SLAB_ADAPT_MAX_PAGES: u32 = 4096;
pub const SIFT_L0_SLAB_WATCHDOG_PAGES: u32 = 128;
pub const SIFT_L0_SLAB_FLUSH_ROWS: u32 = 4096;
pub const SIFT_L0_MICRO_MIN: usize = 256;
pub const SIFT_L0_FUSE_ROWS: usize = 16;
pub const SIFT_L0_COMPACT_ROWS: usize = 16;
pub const SIFT_L0_BATCH_ROW_COMPACT: u16 = 1;

pub const SIFT_L0_SLAB_HDR_SIZE: usize = 40;
pub const SIFT_L0_SLAB_ROOM: usize = SIFT_PAGE_PAYLOAD - SIFT_L0_SLAB_HDR_SIZE; // 8112
pub const SIFT_L0_BATCH_HDR_SIZE: usize = 96;
pub const SIFT_L0_COMPACT_HDR_SIZE: usize = 16;

pub const SIFT_L0_SHARD_ABS_MAX: usize = 8;
pub const SIFT_L0_SHARD_DIR_SIZE: usize = 152;
pub const SIFT_L0_DIR_HEAPREF: u16 = 1;
pub const SIFT_L0_DIR_PD_PAGES: u16 = 2;

pub const SIFT_L0_FLUSH_NONE: u32 = 0;
pub const SIFT_L0_FLUSH_ASYNC: u32 = 1;
pub const SIFT_L0_FLUSH_QUEUED: u32 = 2;
pub const SIFT_L0_FLUSH_NOW: u32 = 3;
pub const SIFT_L0_FLUSH_RUNNING: u32 = 4;

pub const SIFT_L0_HREF_MIDTXN: u16 = 1 << 0;
pub const SIFT_L0_HREF_UPDATE_NEW: u16 = 1 << 1;
pub const SIFT_L0_HREF_WIRE_SIZE: usize = 12;
pub const SIFT_L0_HEAPREF_CAP: usize = SIFT_L0_SLAB_ROOM / SIFT_L0_HREF_WIRE_SIZE; // 676
pub const SIFT_L0_HEAPREF_BATCH_MAX: usize = 4096;
pub const SIFT_L0_HEAPREF_MAX_PAGES: u32 = 16;
pub const SIFT_L0_HEAPREF_HARD_PAGES: u32 = 64;
pub const SIFT_L0_HEAPREF_HARD_ROWS: u32 = 8 * SIFT_L0_SLAB_FLUSH_ROWS; // 32768

pub const SIFT_XL_L0_APPEND_SIZE: usize = 40;

/// Wire 40-byte `SiftL0SlabPageData`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct L0SlabPageHeader {
    pub magic: u32,
    pub flags: u16,
    pub nbatches: u16,
    pub crc32c: u32,
    pub link_blk: u32,
    pub page_rows: u16,
    pub chain_pages: u16,
    pub chain_rows: u32,
    pub min_xid: u64,
    pub max_xid: u64,
}

impl L0SlabPageHeader {
    pub fn encode(&self, dst: &mut [u8]) {
        put_u32(dst, 0, self.magic);
        put_u16(dst, 4, self.flags);
        put_u16(dst, 6, self.nbatches);
        put_u32(dst, 8, self.crc32c);
        put_u32(dst, 12, self.link_blk);
        put_u16(dst, 16, self.page_rows);
        put_u16(dst, 18, self.chain_pages);
        put_u32(dst, 20, self.chain_rows);
        put_u64(dst, 24, self.min_xid);
        put_u64(dst, 32, self.max_xid);
    }

    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < SIFT_L0_SLAB_HDR_SIZE {
            return Err(corrupt("L0 slab page header truncated"));
        }
        Ok(Self {
            magic: read_u32(buf, 0)?,
            flags: read_u16(buf, 4)?,
            nbatches: read_u16(buf, 6)?,
            crc32c: read_u32(buf, 8)?,
            link_blk: read_u32(buf, 12)?,
            page_rows: read_u16(buf, 16)?,
            chain_pages: read_u16(buf, 18)?,
            chain_rows: read_u32(buf, 20)?,
            min_xid: read_u64(buf, 24)?,
            max_xid: read_u64(buf, 32)?,
        })
    }

    #[inline]
    pub const fn is_sealed(&self) -> bool {
        (self.flags & SIFT_L0_SLAB_SEALED) != 0
    }

    #[inline]
    pub const fn is_dir(&self) -> bool {
        (self.flags & SIFT_L0_SLAB_SHARD_DIR) != 0
    }

    #[inline]
    pub const fn is_heapref(&self) -> bool {
        (self.flags & SIFT_L0_SLAB_HEAPREF) != 0
    }

    #[inline]
    pub fn widen_xid(&mut self, fxid: u64) {
        if !fxid_is_valid(fxid) {
            return;
        }
        if !fxid_is_valid(self.min_xid) || fxid < self.min_xid {
            self.min_xid = fxid;
        }
        if !fxid_is_valid(self.max_xid) || fxid > self.max_xid {
            self.max_xid = fxid;
        }
    }
}

/// Wire 96-byte `SiftL0BatchHeader` (compact batches serialize only the first 16 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct L0BatchHeader {
    pub nrows: u16,
    pub flags: u16,
    pub bytes: u32,
    pub xmin: u32,
    pub cmin: u32,
    pub key_lo: KeyBound,
    pub key_hi: KeyBound,
}

impl L0BatchHeader {
    #[inline]
    pub const fn is_compact(&self) -> bool {
        (self.flags & SIFT_L0_BATCH_ROW_COMPACT) != 0
    }

    #[inline]
    pub const fn header_size(&self) -> usize {
        if self.is_compact() {
            SIFT_L0_COMPACT_HDR_SIZE
        } else {
            SIFT_L0_BATCH_HDR_SIZE
        }
    }

    pub fn encode_compact(&self, dst: &mut [u8]) {
        put_u16(dst, 0, self.nrows);
        put_u16(dst, 2, self.flags);
        put_u32(dst, 4, self.bytes);
        put_u32(dst, 8, self.xmin);
        put_u32(dst, 12, self.cmin);
    }

    pub fn encode_full(&self, dst: &mut [u8]) {
        self.encode_compact(dst);
        dst[16..16 + SIFT_BOUND_BYTES].copy_from_slice(&self.key_lo.bytes);
        dst[56..56 + SIFT_BOUND_BYTES].copy_from_slice(&self.key_hi.bytes);
    }

    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < SIFT_L0_COMPACT_HDR_SIZE {
            return Err(corrupt("L0 batch header truncated"));
        }
        let nrows = read_u16(buf, 0)?;
        let flags = read_u16(buf, 2)?;
        let bytes = read_u32(buf, 4)?;
        let xmin = read_u32(buf, 8)?;
        let cmin = read_u32(buf, 12)?;
        let compact = (flags & SIFT_L0_BATCH_ROW_COMPACT) != 0;
        let hdr_len = if compact {
            SIFT_L0_COMPACT_HDR_SIZE
        } else {
            SIFT_L0_BATCH_HDR_SIZE
        };
        if (bytes as usize) <= hdr_len || (bytes & 7) != 0 || (bytes as usize) > buf.len() {
            return Err(corrupt("L0 batch record bytes invalid or out of bounds"));
        }
        let mut key_lo = KeyBound::ZERO;
        let mut key_hi = KeyBound::ZERO;
        if !compact {
            key_lo.bytes.copy_from_slice(&buf[16..56]);
            key_hi.bytes.copy_from_slice(&buf[56..96]);
        }
        Ok(Self {
            nrows,
            flags,
            bytes,
            xmin,
            cmin,
            key_lo,
            key_hi,
        })
    }
}

/// Wire 152-byte `SiftL0ShardDirData` (`"L0SD"`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct L0ShardDirData {
    pub dir_magic: u32,
    pub nshards: u16,
    pub dir_flags: u16,
    pub dir_gen: u64,
    pub draining_slab_blk: u32,
    pub pad: u32,
    pub slab_tail: [u32; SIFT_L0_SHARD_ABS_MAX],
    pub slab_pages: [u16; SIFT_L0_SHARD_ABS_MAX],
    pub slab_rows: [u32; SIFT_L0_SHARD_ABS_MAX],
    pub pd_tail: [u32; SIFT_L0_SHARD_ABS_MAX],
    pub pd_pages: [u16; SIFT_L0_SHARD_ABS_MAX],
}

impl Default for L0ShardDirData {
    fn default() -> Self {
        Self {
            dir_magic: SIFT_L0_SHARD_DIR_MAGIC,
            nshards: 0,
            dir_flags: SIFT_L0_DIR_PD_PAGES,
            dir_gen: 0,
            draining_slab_blk: INVALID_BLOCK_NO,
            pad: 0,
            slab_tail: [INVALID_BLOCK_NO; SIFT_L0_SHARD_ABS_MAX],
            slab_pages: [0; SIFT_L0_SHARD_ABS_MAX],
            slab_rows: [0; SIFT_L0_SHARD_ABS_MAX],
            pd_tail: [INVALID_BLOCK_NO; SIFT_L0_SHARD_ABS_MAX],
            pd_pages: [0; SIFT_L0_SHARD_ABS_MAX],
        }
    }
}

impl L0ShardDirData {
    pub fn fresh(nshards: u16, dir_gen: u64, draining: u32, dir_flags: u16) -> Self {
        Self {
            dir_magic: SIFT_L0_SHARD_DIR_MAGIC,
            nshards,
            dir_flags: dir_flags | SIFT_L0_DIR_PD_PAGES,
            dir_gen,
            draining_slab_blk: draining,
            ..Self::default()
        }
    }

    #[inline]
    pub const fn is_heapref(&self) -> bool {
        (self.dir_flags & SIFT_L0_DIR_HEAPREF) != 0
    }

    pub fn encode(&self) -> [u8; SIFT_L0_SHARD_DIR_SIZE] {
        let mut buf = [0u8; SIFT_L0_SHARD_DIR_SIZE];
        put_u32(&mut buf, 0, self.dir_magic);
        put_u16(&mut buf, 4, self.nshards);
        put_u16(&mut buf, 6, self.dir_flags);
        put_u64(&mut buf, 8, self.dir_gen);
        put_u32(&mut buf, 16, self.draining_slab_blk);
        put_u32(&mut buf, 20, self.pad);
        for s in 0..SIFT_L0_SHARD_ABS_MAX {
            put_u32(&mut buf, 24 + s * 4, self.slab_tail[s]);
            put_u16(&mut buf, 56 + s * 2, self.slab_pages[s]);
            put_u32(&mut buf, 72 + s * 4, self.slab_rows[s]);
            put_u32(&mut buf, 104 + s * 4, self.pd_tail[s]);
            put_u16(&mut buf, 136 + s * 2, self.pd_pages[s]);
        }
        buf
    }

    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < SIFT_L0_SHARD_DIR_SIZE {
            return Err(corrupt("L0SD shard directory payload truncated"));
        }
        let dir_magic = read_u32(buf, 0)?;
        let nshards = read_u16(buf, 4)?;
        if dir_magic != SIFT_L0_SHARD_DIR_MAGIC || usize::from(nshards) > SIFT_L0_SHARD_ABS_MAX {
            return Err(corrupt("L0SD shard directory bad magic or nshards"));
        }
        let mut d = Self {
            dir_magic,
            nshards,
            dir_flags: read_u16(buf, 6)?,
            dir_gen: read_u64(buf, 8)?,
            draining_slab_blk: read_u32(buf, 16)?,
            pad: read_u32(buf, 20)?,
            ..Self::default()
        };
        for s in 0..SIFT_L0_SHARD_ABS_MAX {
            d.slab_tail[s] = read_u32(buf, 24 + s * 4)?;
            d.slab_pages[s] = read_u16(buf, 56 + s * 2)?;
            d.slab_rows[s] = read_u32(buf, 72 + s * 4)?;
            d.pd_tail[s] = read_u32(buf, 104 + s * 4)?;
            d.pd_pages[s] = read_u16(buf, 136 + s * 2)?;
        }
        Ok(d)
    }
}

/// Wire 12-byte `SiftL0HeapRef` (`ItemPointerData` + `flags` + `xmin`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct L0HeapRef {
    pub block: u32,
    pub offset: u16,
    pub flags: u16,
    pub xmin: u32,
}

impl L0HeapRef {
    #[inline]
    pub const fn new(tid: u64, flags: u16, xmin: u32) -> Self {
        Self {
            block: tid_block(tid),
            offset: tid_offset(tid),
            flags,
            xmin,
        }
    }

    #[inline]
    pub const fn tid(self) -> u64 {
        pack_tid(self.block, self.offset)
    }

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.offset != 0 && (self.flags & !(SIFT_L0_HREF_MIDTXN | SIFT_L0_HREF_UPDATE_NEW)) == 0
    }

    pub fn encode(self, dst: &mut [u8]) {
        put_u16(dst, 0, (self.block >> 16) as u16);
        put_u16(dst, 2, (self.block & 0xFFFF) as u16);
        put_u16(dst, 4, self.offset);
        put_u16(dst, 6, self.flags);
        put_u32(dst, 8, self.xmin);
    }

    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        let hi = u32::from(read_u16(buf, 0)?);
        let lo = u32::from(read_u16(buf, 2)?);
        Ok(Self {
            block: (hi << 16) | lo,
            offset: read_u16(buf, 4)?,
            flags: read_u16(buf, 6)?,
            xmin: read_u32(buf, 8)?,
        })
    }
}

/// Outcome of an L0 append attempt (`SiftL0Append`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum L0AppendOutcome {
    Appended,
    NoRoom,
    Moved,
}

/// Aggregated row/page totals under an `L0SD` directory (`SiftL0Totals`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct L0Totals {
    pub rows: u64,
    pub pages: u32,
    pub pd_pages: u32,
}

/// Formats an empty reverse-linked L0 batch slab page (`sift_l0_slab_format`).
pub fn format_batch_slab_page(
    page: &mut [u8; BLCKSZ],
    generation: u64,
    part_id: u32,
    prev_blk: u32,
    chain_pages: u16,
    chain_rows: u32,
) -> Result<(), SiftError> {
    format_slab_page_with_flags(
        page,
        generation,
        part_id,
        prev_blk,
        chain_pages,
        chain_rows,
        SIFT_L0_SLAB_REV | SIFT_L0_SLAB_NOCRC_OPEN,
    )
}

pub(crate) fn format_slab_page_with_flags(
    page: &mut [u8; BLCKSZ],
    generation: u64,
    part_id: u32,
    prev_blk: u32,
    chain_pages: u16,
    chain_rows: u32,
    flags: u16,
) -> Result<(), SiftError> {
    let mut pw = PageWriter::init(page, SiftPageType::L0Slab, generation, part_id);
    let hdr = L0SlabPageHeader {
        magic: SIFT_L0_SLAB_MAGIC,
        flags,
        nbatches: 0,
        crc32c: 0,
        link_blk: prev_blk,
        page_rows: 0,
        chain_pages,
        chain_rows,
        min_xid: INVALID_FULL_XID,
        max_xid: INVALID_FULL_XID,
    };
    let mut hbuf = [0u8; SIFT_L0_SLAB_HDR_SIZE];
    hdr.encode(&mut hbuf);
    pw.write_payload_at(0, &hbuf)
}

/// Appends one pre-encoded batch record onto an open L0 slab page (`sift_l0_slab_add`).
pub fn append_batch_to_slab_page(
    page: &mut [u8; BLCKSZ],
    batch: &[u8],
    fxid: u64,
) -> Result<(), SiftError> {
    let bh = L0BatchHeader::decode(batch)?;
    let mut pw = PageWriter::from_existing(page)?;
    let used = usize::from(pw.header().pd_lower) - SIFT_PAGE_DATA_OFFSET;
    if used < SIFT_L0_SLAB_HDR_SIZE || used + batch.len() > SIFT_PAGE_PAYLOAD {
        return Err(SiftError::InvalidParam {
            msg: "batch does not fit in L0 slab page".to_owned(),
        });
    }
    let mut hdr = L0SlabPageHeader::decode(&pw.as_bytes()[24..24 + SIFT_L0_SLAB_HDR_SIZE])?;
    if (hdr.flags & SIFT_L0_SLAB_NOCRC_OPEN) == 0 || hdr.is_sealed() {
        return Err(SiftError::Invariant {
            msg: "cannot append to sealed L0 slab page".to_owned(),
        });
    }
    pw.write_payload_at(used, batch)?;
    hdr.nbatches = hdr.nbatches.saturating_add(1);
    hdr.page_rows = hdr.page_rows.saturating_add(bh.nrows);
    hdr.chain_rows = hdr.chain_rows.saturating_add(u32::from(bh.nrows));
    hdr.widen_xid(fxid);
    let mut hbuf = [0u8; SIFT_L0_SLAB_HDR_SIZE];
    hdr.encode(&mut hbuf);
    pw.write_payload_at(0, &hbuf)
}

/// Seals an L0 slab page, clearing `NOCRC_OPEN`, setting `SEALED`, and writing CRC32C.
pub fn seal_slab_page(page: &mut [u8; BLCKSZ]) -> Result<u32, SiftError> {
    let mut pw = PageWriter::from_existing(page)?;
    let mut hdr = L0SlabPageHeader::decode(&pw.as_bytes()[24..24 + SIFT_L0_SLAB_HDR_SIZE])?;
    hdr.flags = (hdr.flags | SIFT_L0_SLAB_SEALED) & !SIFT_L0_SLAB_NOCRC_OPEN;
    let mut hbuf = [0u8; SIFT_L0_SLAB_HDR_SIZE];
    hdr.encode(&mut hbuf);
    pw.write_payload_at(0, &hbuf)?;
    pw.seal()
}

/// Validates an L0 slab page checksum matching `sift_l0_slab_sum_ok`.
pub fn l0_slab_sum_ok(page: &[u8; BLCKSZ], allow_dir: bool) -> bool {
    let Ok(pr) = PageReader::open(page) else {
        return false;
    };
    let Ok(hdr) = L0SlabPageHeader::decode(pr.payload()) else {
        return false;
    };
    if hdr.magic != SIFT_L0_SLAB_MAGIC {
        return false;
    }
    if hdr.is_dir() && !allow_dir {
        return false;
    }
    if hdr.is_sealed() {
        (hdr.flags & SIFT_L0_SLAB_NOCRC_OPEN) == 0 && pr.sum_ok()
    } else if (hdr.flags & SIFT_L0_SLAB_NOCRC_OPEN) != 0 || hdr.is_dir() {
        hdr.crc32c == 0 || pr.sum_ok()
    } else {
        pr.sum_ok()
    }
}

/// Formats an `L0SD` directory page (`dir_format`).
pub fn format_dir_page(
    page: &mut [u8; BLCKSZ],
    generation: u64,
    part_id: u32,
    dir: &L0ShardDirData,
    floor_fxid: u64,
) -> Result<(), SiftError> {
    let mut pw = PageWriter::init(page, SiftPageType::L0Slab, generation, part_id);
    let hdr = L0SlabPageHeader {
        magic: SIFT_L0_SLAB_MAGIC,
        flags: SIFT_L0_SLAB_SHARD_DIR,
        nbatches: 0,
        crc32c: 0,
        link_blk: INVALID_BLOCK_NO,
        page_rows: 0,
        chain_pages: 1,
        chain_rows: 0,
        min_xid: floor_fxid,
        max_xid: INVALID_FULL_XID,
    };
    let mut hbuf = [0u8; SIFT_L0_SLAB_HDR_SIZE];
    hdr.encode(&mut hbuf);
    pw.write_payload_at(0, &hbuf)?;
    pw.write_payload_at(SIFT_L0_SLAB_HDR_SIZE, &dir.encode())
}

/// Reads an `L0SD` directory struct from a page (`SIFT_L0_DIR`).
pub fn read_dir_from_page(
    page: &[u8; BLCKSZ],
) -> Result<(L0SlabPageHeader, L0ShardDirData), SiftError> {
    let pr = PageReader::open(page)?;
    let pay = pr.payload();
    let hdr = L0SlabPageHeader::decode(pay)?;
    if hdr.magic != SIFT_L0_SLAB_MAGIC || !hdr.is_dir() {
        return Err(corrupt("page is not an L0SD shard directory"));
    }
    let dir = L0ShardDirData::decode(&pay[SIFT_L0_SLAB_HDR_SIZE..])?;
    Ok((hdr, dir))
}

/// Summary of a validated L0 slab page header + PG header metadata.
#[derive(Copy, Clone, Debug)]
pub struct SlabPageSummary {
    pub hdr: L0SlabPageHeader,
    pub lsn: u64,
    pub used: u32,
}

/// Reads PostgreSQL `PageGetLSN` from an 8 KiB page buffer.
#[inline]
pub fn slab_page_lsn(page: &[u8; BLCKSZ]) -> u64 {
    let hi = u32::from_le_bytes([page[0], page[1], page[2], page[3]]);
    let lo = u32::from_le_bytes([page[4], page[5], page[6], page[7]]);
    (u64::from(hi) << 32) | u64::from(lo)
}

/// Validates an L0 slab page (opaque type/part_id, magic, checksum, and optional
/// minimum payload size) and returns its decoded summary (`r3_check_slab`).
pub fn inspect_slab_page(
    page: &[u8; BLCKSZ],
    blk: u32,
    part_id: u32,
    require_hdr_used: bool,
) -> Result<SlabPageSummary, SiftError> {
    let pr = PageReader::open(page)?;
    pr.expect(SiftPageType::L0Slab, 0, part_id)?;
    let pay = pr.payload();
    let used = pay.len() as u32;
    let hdr = L0SlabPageHeader::decode(pay)?;
    if hdr.magic != SIFT_L0_SLAB_MAGIC
        || !l0_slab_sum_ok(page, false)
        || (require_hdr_used && (used as usize) < SIFT_L0_SLAB_HDR_SIZE)
    {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blk}: the slab of partition {part_id} is damaged."),
            detail: String::new(),
        });
    }
    Ok(SlabPageSummary {
        hdr,
        lsn: slab_page_lsn(page),
        used,
    })
}

/// Validates an L0 heap-reference slab page and extracts
/// `(lsn, page_rows, max_xid, next_blk, tid_min, tid_max)` (`sift_r3_l0c_slab_tid_bounds_try`).
pub fn inspect_href_page_tids(
    page: &[u8; BLCKSZ],
    blk: u32,
    part_id: u32,
) -> Result<(u64, u16, u64, u32, u64, u64), SiftError> {
    let pr = PageReader::open(page)?;
    pr.expect(SiftPageType::L0Slab, 0, part_id)?;
    let pay = pr.payload();
    let hdr = L0SlabPageHeader::decode(pay)?;
    if hdr.magic != SIFT_L0_SLAB_MAGIC || usize::from(hdr.page_rows) > SIFT_L0_HEAPREF_CAP {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {blk}: the reference page of partition {part_id} holds {} references.",
                hdr.page_rows
            ),
            detail: String::new(),
        });
    }
    if !l0_slab_sum_ok(page, false) {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {blk}: the reference page of partition {part_id} fails its checksum."
            ),
            detail: String::new(),
        });
    }
    let mut tmin = u64::MAX;
    let mut tmax = 0u64;
    let refs_raw = &page[24 + SIFT_L0_SLAB_HDR_SIZE..];
    for i in 0..usize::from(hdr.page_rows) {
        let off = i * SIFT_L0_HREF_WIRE_SIZE;
        let hr = L0HeapRef::decode(&refs_raw[off..off + SIFT_L0_HREF_WIRE_SIZE])?;
        let t = hr.tid();
        if t < tmin {
            tmin = t;
        }
        if t > tmax {
            tmax = t;
        }
    }
    Ok((
        slab_page_lsn(page),
        hdr.page_rows,
        hdr.max_xid,
        hdr.link_blk,
        tmin,
        tmax,
    ))
}

/// Accumulates one L0 slab page into a chain stamp (`r3_tb_page` / `sift_l0_slab_stamp`).
#[inline]
pub fn slab_stamp_accumulate(
    lsn: &mut u64,
    pages: &mut u32,
    count: &mut u64,
    max_xid: &mut u64,
    page_lsn: u64,
    is_slab_non_dir: bool,
    page_rows: u16,
    page_max_xid: u64,
) {
    *lsn = lsn.wrapping_add(page_lsn);
    *pages = pages.saturating_add(1);
    if !is_slab_non_dir {
        return;
    }
    *count = count.saturating_add(u64::from(page_rows));
    if *max_xid == INVALID_FULL_XID || page_max_xid > *max_xid {
        *max_xid = page_max_xid;
    }
}

/// Returns `true` when an unsealed slab chain has room for `add_pages` more pages.
#[inline]
pub const fn slab_chain_has_room(sealed: bool, pages: i32, add_pages: i32, max_pages: u32) -> bool {
    !sealed && (pages.saturating_add(add_pages) as u32) <= max_pages
}

/// Returns `true` when an L0 slab append should trigger watchdog/proactive flush.
#[inline]
pub const fn slab_watchdog_due(rows: u32, pages: i32, sealed: bool, flush_rows_lim: u32) -> bool {
    rows >= flush_rows_lim / 2 || pages >= SIFT_L0_SLAB_WATCHDOG_PAGES as i32 || sealed
}

/// Returns free space in bytes (`pd_upper - pd_lower`) of a raw 8 KiB PG page.
#[inline]
pub fn raw_page_free(pg: &[u8; BLCKSZ]) -> u32 {
    let lower = u16::from_le_bytes([pg[12], pg[13]]);
    let upper = u16::from_le_bytes([pg[14], pg[15]]);
    u32::from(upper.saturating_sub(lower))
}

/// Zeroes payload area `[24, pd_special)` and sets `pd_lower = 24`.
#[inline]
pub fn raw_page_reset_body(pg: &mut [u8; BLCKSZ]) {
    let special = usize::from(u16::from_le_bytes([pg[16], pg[17]])).min(BLCKSZ);
    if special > 24 {
        pg[24..special].fill(0);
    }
    pg[12..14].copy_from_slice(&24u16.to_le_bytes());
}

/// Formats an open sharded batch slab page (`r3_slab_fmt` in `l0/href_pg_ext.c`).
pub fn shard_slab_format_raw(pg: &mut [u8; BLCKSZ], prev: u32, chain_pages: u16, chain_rows: u32) {
    raw_page_reset_body(pg);
    let lower = (24 + SIFT_L0_SLAB_HDR_SIZE) as u16;
    pg[12..14].copy_from_slice(&lower.to_le_bytes());
    let hdr = L0SlabPageHeader {
        magic: SIFT_L0_SLAB_MAGIC,
        flags: SIFT_L0_SLAB_REV | SIFT_L0_SLAB_NOCRC_OPEN,
        nbatches: 0,
        crc32c: 0,
        link_blk: prev,
        page_rows: 0,
        chain_pages,
        chain_rows,
        min_xid: INVALID_FULL_XID,
        max_xid: INVALID_FULL_XID,
    };
    hdr.encode(&mut pg[24..24 + SIFT_L0_SLAB_HDR_SIZE]);
}

/// Appends one pre-encoded batch record `rec` to an open sharded slab page
/// (`r3_place_pages` non-href branch).
pub fn shard_slab_add_batch_raw(pg: &mut [u8; BLCKSZ], rec: &[u8], fxid: u64) {
    let lower = usize::from(u16::from_le_bytes([pg[12], pg[13]]));
    if lower + rec.len() > BLCKSZ || rec.len() < 8 {
        return;
    }
    pg[lower..lower + rec.len()].copy_from_slice(rec);
    let new_lower = (lower + rec.len()) as u16;
    pg[12..14].copy_from_slice(&new_lower.to_le_bytes());
    let nrows = u16::from_le_bytes([rec[0], rec[1]]);
    let pay = &mut pg[24..24 + SIFT_L0_SLAB_HDR_SIZE];
    if let Ok(mut hdr) = L0SlabPageHeader::decode(pay) {
        hdr.nbatches = hdr.nbatches.saturating_add(1);
        hdr.page_rows = hdr.page_rows.saturating_add(nrows);
        hdr.chain_rows = hdr.chain_rows.saturating_add(u32::from(nrows));
        if hdr.min_xid == INVALID_FULL_XID || fxid < hdr.min_xid {
            hdr.min_xid = fxid;
        }
        if hdr.max_xid == INVALID_FULL_XID || fxid > hdr.max_xid {
            hdr.max_xid = fxid;
        }
        hdr.encode(pay);
    }
}

/// Formats an open sharded pending-delete page (`r3_pd_fmt` in `l0/href_pg_ext.c`).
pub fn shard_pd_format_raw(pg: &mut [u8; BLCKSZ], prev: u32, chain_pages: u16) {
    use crate::pend_del::{
        SIFT_PEND_DEL_HDR_SIZE, SIFT_PEND_DEL_MAGIC, SIFT_PEND_DEL_PLAIN, SIFT_PEND_DEL_REV,
        SIFT_PEND_DEL_SHARD_DIR, pd_set_chain_pages,
    };
    raw_page_reset_body(pg);
    let lower = (24 + SIFT_PEND_DEL_HDR_SIZE) as u16;
    pg[12..14].copy_from_slice(&lower.to_le_bytes());
    let flags = pd_set_chain_pages(
        SIFT_PEND_DEL_REV | SIFT_PEND_DEL_SHARD_DIR | SIFT_PEND_DEL_PLAIN,
        chain_pages,
    );
    let pay = &mut pg[24..24 + SIFT_PEND_DEL_HDR_SIZE];
    pay[0..4].copy_from_slice(&SIFT_PEND_DEL_MAGIC.to_le_bytes());
    pay[4..6].copy_from_slice(&flags.to_le_bytes());
    pay[6..8].copy_from_slice(&0u16.to_le_bytes());
    pay[8..12].copy_from_slice(&prev.to_le_bytes());
    pay[12..16].copy_from_slice(&0u32.to_le_bytes());
    pay[16..24].copy_from_slice(&INVALID_FULL_XID.to_le_bytes());
    pay[24..32].copy_from_slice(&INVALID_FULL_XID.to_le_bytes());
}

/// Appends raw 16-byte `SiftPendDelRec` entries to an open sharded pending-delete
/// page and widens `min_xid`/`max_xid` (`r3_pd_add`).
pub fn shard_pd_add_raw(
    pg: &mut [u8; BLCKSZ],
    dels_raw: &[u8],
    ndels: u32,
    mut xid_to_fxid: impl FnMut(u32) -> u64,
) {
    use crate::pend_del::{SIFT_PD_TID_SUCC, SIFT_PEND_DEL_REC_SIZE};
    use crate::wire::xid_is_normal;
    let bytes = (ndels as usize) * SIFT_PEND_DEL_REC_SIZE;
    let lower = usize::from(u16::from_le_bytes([pg[12], pg[13]]));
    if bytes > dels_raw.len() || lower + bytes > BLCKSZ {
        return;
    }
    pg[lower..lower + bytes].copy_from_slice(&dels_raw[..bytes]);
    let new_lower = (lower + bytes) as u16;
    pg[12..14].copy_from_slice(&new_lower.to_le_bytes());

    let nrecs = u16::from_le_bytes([pg[30], pg[31]]).saturating_add(ndels as u16);
    pg[30..32].copy_from_slice(&nrecs.to_le_bytes());
    let mut lo = u64::from_le_bytes([
        pg[40], pg[41], pg[42], pg[43], pg[44], pg[45], pg[46], pg[47],
    ]);
    let mut hi = u64::from_le_bytes([
        pg[48], pg[49], pg[50], pg[51], pg[52], pg[53], pg[54], pg[55],
    ]);
    for i in 0..ndels as usize {
        let off = i * SIFT_PEND_DEL_REC_SIZE;
        let (Ok(tid), Ok(xmax)) = (read_u64(dels_raw, off), read_u32(dels_raw, off + 8)) else {
            break;
        };
        if (tid & SIFT_PD_TID_SUCC) == 0 && xid_is_normal(xmax) {
            let fx = xid_to_fxid(xmax);
            if lo == INVALID_FULL_XID || fx < lo {
                lo = fx;
            }
            if hi == INVALID_FULL_XID || fx > hi {
                hi = fx;
            }
        }
    }
    pg[40..48].copy_from_slice(&lo.to_le_bytes());
    pg[48..56].copy_from_slice(&hi.to_le_bytes());
}

/// Computes desired flush state (`SIFT_L0_FLUSH_*`) from directory totals (`r3_note_flush_dir`).
#[inline]
pub fn shard_dir_flush_want(
    nshards: usize,
    slab_rows: &[u32],
    slab_pages: &[u16],
    pd_pages: &[u16],
    limit: u32,
    flush_rows_lim: u32,
) -> u32 {
    let mut rows = 0u64;
    let mut pages = 0u32;
    let flush_now = if limit != 0 {
        limit
    } else {
        SIFT_L0_SLAB_WATCHDOG_PAGES
    };
    let flush_async = 512u32.min(flush_now / 4);
    for s in 0..nshards
        .min(slab_rows.len())
        .min(slab_pages.len())
        .min(pd_pages.len())
    {
        rows += u64::from(slab_rows[s]);
        pages += u32::from(slab_pages[s]) + u32::from(pd_pages[s]);
    }
    if pages >= flush_now {
        SIFT_L0_FLUSH_NOW
    } else if rows >= 2 * u64::from(flush_rows_lim) || pages >= flush_async {
        SIFT_L0_FLUSH_ASYNC
    } else {
        SIFT_L0_FLUSH_NONE
    }
}

/// Maps `SIFT_PART_F21_*` + header version to `SiftPartDesc.section_flags` bits
/// (`sift_part_desc_f21_flags` in `src/col/f2/part/format.h`).
#[inline]
pub const fn part_desc_f21_flags(hdr_version: u16, fmt21_flags: u32) -> u32 {
    const VER_2_1: u16 = 2;
    const VER_2_3: u16 = 3;
    const VER_2_4: u16 = 4;
    const F21_WIDE: u32 = 1;
    const F21_DYN_JSONB: u32 = 2;
    const F21_COPART_HYBRID: u32 = 4;
    const DESC_F21_FORMAT21: u32 = 1 << 8;
    const DESC_F21_WIDE: u32 = 1 << 9;
    const DESC_F21_DYN_JSONB: u32 = 1 << 10;
    const DESC_F21_COPART_HYBRID: u32 = 1 << 11;
    const DESC_FORMAT23: u32 = 1 << 12;
    const DESC_FORMAT24: u32 = 1 << 15;
    let mut out = 0u32;
    if hdr_version >= VER_2_1 {
        out |= DESC_F21_FORMAT21;
    }
    if hdr_version >= VER_2_3 {
        out |= DESC_FORMAT23;
    }
    if hdr_version >= VER_2_4 {
        out |= DESC_FORMAT24;
    }
    if (fmt21_flags & F21_WIDE) != 0 {
        out |= DESC_F21_WIDE;
    }
    if (fmt21_flags & F21_DYN_JSONB) != 0 {
        out |= DESC_F21_DYN_JSONB;
    }
    if (fmt21_flags & F21_COPART_HYBRID) != 0 {
        out |= DESC_F21_COPART_HYBRID;
    }
    out
}

/// Effective soft/hard row and page ceilings for heap-ref L0 chains (`r3_href_eff_limits`).
#[inline]
pub const fn href_eff_limits(flush_rows_lim: u32) -> (u32, u32, u32) {
    const SLAB_FLUSH_DEFAULT: u32 = 4096;
    const HREF_MAX_PAGES: u32 = 16;
    const HREF_HARD_PAGES: u32 = 64;
    const HREF_HARD_ROWS: u32 = 8 * SLAB_FLUSH_DEFAULT;
    if flush_rows_lim < SLAB_FLUSH_DEFAULT {
        (flush_rows_lim, flush_rows_lim, HREF_MAX_PAGES)
    } else {
        (flush_rows_lim, HREF_HARD_ROWS, HREF_HARD_PAGES)
    }
}

/// Returns whether an 8 KiB L0 slab or shard-directory page holds heap references.
#[inline]
pub fn slab_page_is_href(page: &[u8; BLCKSZ]) -> bool {
    let hdr_off = sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;
    let Ok(hdr) = L0SlabPageHeader::decode(&page[hdr_off..]) else {
        return false;
    };
    if hdr.is_dir() {
        L0ShardDirData::decode(&page[hdr_off + SIFT_L0_SLAB_HDR_SIZE..])
            .is_ok_and(|d| d.is_heapref())
    } else {
        hdr.is_heapref()
    }
}

/// Checks whether a heap-ref L0 tail page can accept `n` more refs (`r3_href_page_takes`).
#[inline]
pub fn href_page_takes(page: &[u8; BLCKSZ], n: u32, in_place: bool, flush_rows_lim: u32) -> bool {
    const MICRO_MIN: u32 = 256;
    const HREF_MAX_PAGES: u32 = 16;
    const HREF_CAP: u32 = 676;
    let Ok(hdr) = L0SlabPageHeader::decode(&page[sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET..])
    else {
        return false;
    };
    if hdr.is_dir() {
        return false;
    }
    let (soft_rows, hard_rows, hard_pages) = href_eff_limits(flush_rows_lim);
    let oltp = n < MICRO_MIN;
    let row_lim = if oltp { hard_rows } else { soft_rows };
    let page_lim = if oltp { hard_pages } else { HREF_MAX_PAGES };
    if (hdr.flags & SIFT_L0_SLAB_HEAPREF) == 0 {
        return false;
    }
    if (hdr.flags & SIFT_L0_SLAB_SEALED) != 0 && (in_place || !(oltp && hard_rows > soft_rows)) {
        return false;
    }
    if !(hdr.chain_rows < row_lim
        && u32::from(hdr.chain_pages) < page_lim
        && hdr.chain_rows.saturating_add(n) <= page_lim.saturating_mul(HREF_CAP))
    {
        return false;
    }
    !in_place || HREF_CAP.saturating_sub(u32::from(hdr.page_rows)) >= n
}

/// Maps hot group-commit status (`SIFT_L0_GC_*` / `SIFT_L0_HOT_*`) to `SiftL0Append` (`sift_l0_hot_result`).
#[inline]
pub const fn l0_hot_result(hot: u32) -> Option<i32> {
    match hot {
        0 => Some(0), // SIFT_L0_GC_APPLIED -> SIFT_L0_APPENDED
        5 => Some(2), // SIFT_L0_HOT_MOVED -> SIFT_L0_MOVED
        3 => Some(1), // SIFT_L0_OTHER_KIND -> SIFT_L0_NO_ROOM
        _ => None,
    }
}

#[inline]
fn corrupt(msg: &str) -> SiftError {
    SiftError::corrupt_index(format!("sift l0: {msg}"))
}
