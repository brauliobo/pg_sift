#![forbid(unsafe_code)]

//! Format 1 core on-disk wire structures, page types, bounds, and byte cursors
//! (`dir_substrate` layer — strictly independent of `tomb` and F1 columnar modules).

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{
    BlockNo, ExtentRange, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD, SIFT_PAGE_SPECIAL_OFFSET,
    SiftError,
};

/// F1 metapage magic (`"SIFT"`).
pub const SIFT_MAGIC: u32 = 0x5349_4654;
/// Format major 1.
pub const SIFT_FORMAT_MAJOR: u16 = 1;
/// Latest Format 1 minor supported by this crate (`1.11`).
pub const SIFT_FORMAT_MINOR: u16 = 11;
pub const SIFT_FORMAT_MINOR_BASE: u16 = 2;
pub const SIFT_FORMAT_MINOR_VERS: u16 = 3;
pub const SIFT_FORMAT_MINOR_CONFIG: u16 = 5;
pub const SIFT_FORMAT_MINOR_DIRCHAIN: u16 = 7;
pub const SIFT_FORMAT_MINOR_WBUFKEY: u16 = 7;
pub const SIFT_FORMAT_MINOR_BM25_F21: u16 = 10;
pub const SIFT_FORMAT_MINOR_PJDIR_CRC: u16 = 11;

/// Fixed block numbers and lock targets (`src/core/f1/page.h`).
pub const SIFT_METAPAGE_BLKNO: u32 = 0;
pub const SIFT_DIRECTORY_BLKNO: u32 = 1;
pub const SIFT_FIRST_DATA_BLKNO: u32 = 2;
pub const SIFT_MAINT_LOCK_BLKNO: u32 = 0;
pub const SIFT_ACTIVE_LOCK_BLKNO: u32 = 2;
pub const SIFT_WORKER_LOCK_BLKNO: u32 = 3;
pub const SIFT_TOMB_LOCK_BLKNO: u32 = 4;
pub const SIFT_LOAD_LOCK_BLKNO: u32 = 5;
pub const SIFT_KEYSTORE_MERGE_LOCK_BLKNO: u32 = 6;
pub const SIFT_MERGE_WORKER_LOCK_BLKNO: u32 = 7;

/// Metapage flags (`src/core/f1/page.h`, `src/core/sift.h`, `src/col/api/format.h`).
pub const SIFT_META_FAILURES_MASK: u32 = 0x0000_00FF;
pub const SIFT_META_LONG_WORDS: u32 = 0x0000_0100;
pub const SIFT_META_BM25_64BIT: u32 = 0x0000_0800;
pub const SIFT_COL_META_FLAG: u32 = 0x0001_0000;
pub const SIFT_TBL_META_FLAG: u32 = 0x0002_0000;
pub const SIFT_META_QUARANTINED: u32 = 0x0004_0000;
pub const SIFT_KEYSTORE_META_FLAG: u32 = 0x0004_0000;

/// Metapage sizing constants.
pub const SIFT_MAINT_ERRMSG_LEN: usize = 192;
pub const SIFT_TSCONFIG_BYTES: usize = 128;
pub const SIFT_META_STAMPS: usize = 12;
pub const SIFT_META_SCOPES: usize = 4;
pub const SIFT_META_READS: usize = 3;
pub const SIFT_READ_WBUF: usize = 0;
pub const SIFT_READ_MARKS: usize = 1;
pub const SIFT_READ_SCANS: usize = 2;

/// Offset of `maint_failed_at` in `SiftMetaPageData`.
pub const SIFT_META_BASE_SIZE: usize = 64;
/// Exact serialized byte size of `SiftMetaPageData` with extended tail.
pub const SIFT_META_FULL_SIZE: usize = 704;

/// Superblock & scoring-block geometry (`src/core/sift.h`).
pub const SIFT_SB_SHIFT: u32 = 8;
pub const SIFT_SB_PAGES: usize = 1 << SIFT_SB_SHIFT;
pub const SIFT_BLK_SHIFT: u32 = 4;
pub const SIFT_BLK_PAGES: usize = 1 << SIFT_BLK_SHIFT;
pub const SIFT_BLKS_PER_SB: usize = SIFT_SB_PAGES / SIFT_BLK_PAGES;
pub const SIFT_PAGEMASK_WORDS: usize = SIFT_SB_PAGES.div_ceil(64);
pub use sift_abi::format::SIFT_OFFMASK_WORDS;
pub const SIFT_MAX_FIELDS: usize = 14;
pub const SIFT_LANES: usize = 8;
pub const SIFT_SIMD_ALIGN: usize = 64;
pub const MAX_HEAP_TUPLES_PER_PAGE: u16 = 291;

/// Directory and chain capacities (`src/core/f1/page.h`).
pub const SIFT_SEG_ENTRY_SIZE: usize = 56;
pub const SIFT_DIR_HDR_SIZE: usize = 8;
pub const SIFT_DIR_FLAT_MAX: usize = 128;
pub const SIFT_DIR_POLICY_MAX: usize = 1024;
pub use sift_abi::format::MAX_DIRECTORY_SEGMENTS as SIFT_DIR_WIDE_MAX;
pub const SIFT_DIR_CHAINED: u16 = 0x0001;
pub const SIFT_CHAIN_REF_SIZE: usize = 64;
pub const SIFT_CHAIN_ROOT_HDR_SIZE: usize = 16;
pub const SIFT_CHAIN_LEAF_HDR_SIZE: usize = 8;
pub const SIFT_CHAIN_LEVELS_MAX: u32 = 2;
pub const SIFT_CHAIN_ROOT_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_CHAIN_ROOT_HDR_SIZE) / SIFT_CHAIN_REF_SIZE;
pub const SIFT_CHAIN_LEAF_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_CHAIN_LEAF_HDR_SIZE) / SIFT_SEG_ENTRY_SIZE;

/// Segment header constants.
pub const SIFT_NSECTIONS: usize = 4;
pub const SIFT_SEC_DOCMAP: usize = 0;
pub const SIFT_SEC_POSTINGS: usize = 1;
pub const SIFT_SEC_DICT: usize = 2;
pub const SIFT_SEC_DICTIDX: usize = 3;
pub const SIFT_SEG_HEADER_BASE_SIZE: usize = 132;
pub const SIFT_EXTENT_SIZE: usize = 8;
pub const SIFT_MAX_EXTENTS: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_SEG_HEADER_BASE_SIZE) / SIFT_EXTENT_SIZE;

/// Segment entry flags (`src/core/f1/page.h`).
pub const SIFT_SEG_DIRTY: u16 = 0x0001;
pub const SIFT_SEG_POSITIONS: u16 = 0x0002;
pub const SIFT_SEG_ROOTS: u16 = 0x0004;
pub const SIFT_SEG_SCOPE: u16 = 0x0008;
pub const SIFT_SEG_BYTID: u16 = 0x0010;
pub const SIFT_SEG_BYKEY: u16 = 0x0020;
pub const SIFT_SEG_XPENDING: u16 = 0x0040;
pub const SIFT_SEG_CUTREC: u16 = 0x0080;
pub const SIFT_TBL_SEG_WBUF: u16 = 0x0100;
pub const SIFT_TBL_SEG_TOMB: u16 = 0x0200;
pub const SIFT_SEG_VERS: u16 = 0x0400;
pub const SIFT_SEG_KEYED: u16 = 0x0800;
pub const SIFT_SEG_LSTATS: u16 = 0x1000;
pub const SIFT_SEG_NET: u16 = 0x2000;
pub const SIFT_SEG_XSTAMP: u16 = 0x4000;
pub const SIFT_SEG_UNIT: u16 = 0x8000;

/// Write buffer & lane wire constants.
pub const SIFT_LANE_DATA_SIZE: usize = 12;
pub const SIFT_WBUF_HEADER_SIZE: usize = 104;
pub const SIFT_WBUF_SUMMARY_MAGIC: u32 = 0x5357_4253;
pub const SIFT_WBUF_SUMMARY_OFF: usize = 104;
pub const SIFT_WBUF_SUMMARY_SIZE: usize = 24;
pub const SIFT_WBUF_SUMMARY_SEALED: u32 = 1;
pub const SIFT_WBUF_PAGE_HDR_SIZE: usize = 48;
pub const SIFT_WBUF_DOC_SIZE: usize = 16;
pub const SIFT_LANE_PAGE_HEAD_SIZE: usize = 8;

pub const SIFT_WBUFPAGE_SEALED: u16 = 0x0001;
pub const SIFT_WBUFPAGE_SPANS: u16 = 0x0002;
pub const SIFT_WBUFPAGE_WIDE: u16 = 0x0004;
pub const SIFT_WBUFPAGE_KEYS: u16 = 0x0008;
pub const SIFT_WBUFPAGE_KEYUNK: u16 = 0x0010;
pub const SIFT_WBUFPAGE_DELETED: u16 = 0x0020;
pub const SIFT_WBUFPAGE_PJDIR: u16 = 0x0040;
pub const SIFT_WBUFPAGE_LEAF_SHIFT: u32 = 8;
pub const SIFT_WBUFPAGE_LEAF_MASK: u16 = 0xFF00;

/// Free extent & free list page constants.
pub const SIFT_FREE_EXTENT_SIZE: usize = 16;
pub const SIFT_FREELIST_HDR_SIZE: usize = 8;
pub const SIFT_FREELIST_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_FREELIST_HDR_SIZE) / SIFT_FREE_EXTENT_SIZE;

pub use sift_abi::format::SIFT_BOUND_BYTES;
pub const SIFT_BOUND_TID_MAX: u64 = (1u64 << 48) - 1;

/// Heap document key: `block << 16 | offset` (48 bits).
pub type SiftKey = u64;

#[inline]
pub const fn sift_key_make(blkno: u32, offset: u16) -> SiftKey {
    ((blkno as u64) << 16) | (offset as u64)
}

#[inline]
pub const fn sift_key_block(key: SiftKey) -> u32 {
    (key >> 16) as u32
}

#[inline]
pub const fn sift_key_offset(key: SiftKey) -> u16 {
    (key & 0xFFFF) as u16
}

#[inline]
pub const fn sift_block_sb(blk: u32) -> u32 {
    blk >> SIFT_SB_SHIFT
}

/// Format 1 page types (`src/core/page.h`).
#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SiftPageType {
    Meta = 1,
    Directory = 2,
    SegHeader = 3,
    Data = 4,
    Live = 5,
    WbufHeader = 6,
    WbufData = 7,
    FreeList = 8,
    Free = 9,
    DirRoot = 10,
    DirLeaf = 11,
}

impl SiftPageType {
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            1 => Some(Self::Meta),
            2 => Some(Self::Directory),
            3 => Some(Self::SegHeader),
            4 => Some(Self::Data),
            5 => Some(Self::Live),
            6 => Some(Self::WbufHeader),
            7 => Some(Self::WbufData),
            8 => Some(Self::FreeList),
            9 => Some(Self::Free),
            10 => Some(Self::DirRoot),
            11 => Some(Self::DirLeaf),
            _ => None,
        }
    }
}

/// Segment entry kind (`src/core/f1/page.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SiftSegKind {
    Immutable = 1,
    WbufOpen = 2,
    WbufSealed = 3,
    Tomb = 4,
    ValRun = 5,
}

impl SiftSegKind {
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Immutable),
            2 => Some(Self::WbufOpen),
            3 => Some(Self::WbufSealed),
            4 => Some(Self::Tomb),
            5 => Some(Self::ValRun),
            _ => None,
        }
    }
}

/// Helper to build a `SiftError::CorruptIndex`.
#[inline]
pub fn corrupt_index(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_index(msg)
}

/// Helper to build a `SiftError::CorruptData`.
#[inline]
pub fn corrupt_data(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_data(msg)
}

/// Reads the Sift opaque header `(page_type, flags, part_id, generation)` from an 8 KiB page.
pub fn read_page_opaque(page: &[u8; SIFT_RS_BLCKSZ]) -> (u16, u16, u32, u64) {
    let sp = SIFT_PAGE_SPECIAL_OFFSET as usize;
    let ty = u16::from_le_bytes([page[sp], page[sp + 1]]);
    let flags = u16::from_le_bytes([page[sp + 2], page[sp + 3]]);
    let part_id = u32::from_le_bytes([page[sp + 4], page[sp + 5], page[sp + 6], page[sp + 7]]);
    let generation = u64::from_le_bytes([
        page[sp + 8],
        page[sp + 9],
        page[sp + 10],
        page[sp + 11],
        page[sp + 12],
        page[sp + 13],
        page[sp + 14],
        page[sp + 15],
    ]);
    (ty, flags, part_id, generation)
}

/// Reads payload used bytes (`pd_lower - SIFT_PAGE_DATA_OFFSET`) after validating layout.
pub fn page_used_bytes(page: &[u8; SIFT_RS_BLCKSZ]) -> Result<usize, SiftError> {
    let lower = u16::from_le_bytes([page[12], page[13]]);
    let upper = u16::from_le_bytes([page[14], page[15]]);
    let special = u16::from_le_bytes([page[16], page[17]]);
    if special != SIFT_PAGE_SPECIAL_OFFSET
        || lower < SIFT_PAGE_DATA_OFFSET
        || lower > upper
        || upper > special
    {
        return Err(corrupt_index(format!(
            "invalid Sift page layout (pd_lower={lower}, pd_upper={upper}, pd_special={special})"
        )));
    }
    Ok((lower - SIFT_PAGE_DATA_OFFSET) as usize)
}

/// Returns the written payload slice of a validated Sift page.
pub fn page_payload(page: &[u8; SIFT_RS_BLCKSZ]) -> Result<&[u8], SiftError> {
    let used = page_used_bytes(page)?;
    let start = SIFT_PAGE_DATA_OFFSET as usize;
    Ok(&page[start..start + used])
}

/// Returns a mutable slice over the full `SIFT_PAGE_PAYLOAD` data area.
#[inline]
pub fn page_data_mut(page: &mut [u8; SIFT_RS_BLCKSZ]) -> &mut [u8] {
    let start = SIFT_PAGE_DATA_OFFSET as usize;
    &mut page[start..start + SIFT_PAGE_PAYLOAD]
}

/// Validates page layout, page type, `flags == 0`, `part_id == 0`, and expected `generation`.
pub fn check_f1_page(
    blkno: BlockNo,
    page: &[u8; SIFT_RS_BLCKSZ],
    expected_type: SiftPageType,
    expected_gen: u64,
) -> Result<usize, SiftError> {
    let used = page_used_bytes(page)?;
    let (ty, flags, part_id, generation) = read_page_opaque(page);
    if ty != expected_type as u16 || flags != 0 || part_id != 0 || generation != expected_gen {
        return Err(corrupt_index(format!(
            "block {}: expected page type {:?} generation {}, found type {} flags {} part_id {} generation {}",
            blkno.as_u32(),
            expected_type,
            expected_gen,
            ty,
            flags,
            part_id,
            generation
        )));
    }
    Ok(used)
}

pub use crate::wire_cursor::{
    WireCursor, fnv1a_32, put_varint_u64, put_varint_u128, put_zigzag_i64, put_zigzag_i128,
    unzigzag_i128, zigzag_i128,
};

/// Metapage stamp entry (`SiftMetaStamp`, 16 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftMetaStamp {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}

/// Metapage read-cost counter (`SiftMetaReads`, 16 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftMetaReads {
    pub generation: u64,
    pub paid: u64,
}

/// Format 1 metapage (`SiftMetaPageData`, Block 0).
#[derive(Clone, Debug, PartialEq)]
pub struct SiftMetaPage {
    pub magic: u32,
    pub format_major: u16,
    pub format_minor: u16,
    pub k1: f32,
    pub b: f32,
    pub analyzer_hash: u32,
    pub flags: u32,
    pub next_gen: u64,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub freelist_head: u32,
    pub high_water: u32,
    pub maint_requested_at: i64,
    pub maint_failed_at: i64,
    pub maint_errcode: u32,
    pub maint_errmsg: [u8; SIFT_MAINT_ERRMSG_LEN],
    pub analyzer_config: [u8; SIFT_TSCONFIG_BYTES],
    pub scope_floor: [SiftMetaStamp; SIFT_META_STAMPS],
    pub scope_paid: [u64; SIFT_META_SCOPES],
    pub reads: [SiftMetaReads; SIFT_META_READS],
    pub maint_ok_at: i64,
    pub last_shrink: i64,
    pub failures_total: u32,
    pub maint_ok_ms: u32,
    pub maint_ok_job: u16,
    pub shrink_blocked: u16,
    pub inserted: u32,
}

impl Default for SiftMetaPage {
    fn default() -> Self {
        Self {
            magic: SIFT_MAGIC,
            format_major: SIFT_FORMAT_MAJOR,
            format_minor: SIFT_FORMAT_MINOR_BASE,
            k1: 1.2,
            b: 0.75,
            analyzer_hash: 0,
            flags: 0,
            next_gen: 1,
            ndocs: 0,
            sum_dl: 0,
            freelist_head: BlockNo::INVALID.as_u32(),
            high_water: SIFT_FIRST_DATA_BLKNO,
            maint_requested_at: 0,
            maint_failed_at: 0,
            maint_errcode: 0,
            maint_errmsg: [0u8; SIFT_MAINT_ERRMSG_LEN],
            analyzer_config: [0u8; SIFT_TSCONFIG_BYTES],
            scope_floor: [SiftMetaStamp::default(); SIFT_META_STAMPS],
            scope_paid: [0u64; SIFT_META_SCOPES],
            reads: [SiftMetaReads::default(); SIFT_META_READS],
            maint_ok_at: 0,
            last_shrink: 0,
            failures_total: 0,
            maint_ok_ms: 0,
            maint_ok_job: 0,
            shrink_blocked: 0,
            inserted: 0,
        }
    }
}

impl SiftMetaPage {
    /// Returns true if any byte past `SIFT_META_BASE_SIZE` is non-zero.
    pub fn is_extended(&self) -> bool {
        self.maint_failed_at != 0
            || self.maint_errcode != 0
            || self.maint_errmsg.iter().any(|&b| b != 0)
            || self.analyzer_config.iter().any(|&b| b != 0)
            || self
                .scope_floor
                .iter()
                .any(|s| s.lineage != 0 || s.xmin != 0 || s.reserved != 0)
            || self.scope_paid.iter().any(|&v| v != 0)
            || self.reads.iter().any(|r| r.generation != 0 || r.paid != 0)
            || self.maint_ok_at != 0
            || self.last_shrink != 0
            || self.failures_total != 0
            || self.maint_ok_ms != 0
            || self.maint_ok_job != 0
            || self.shrink_blocked != 0
            || self.inserted != 0
    }

    pub fn encoded_len(&self) -> usize {
        if self.is_extended() {
            SIFT_META_FULL_SIZE
        } else {
            SIFT_META_BASE_SIZE
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let len = self.encoded_len();
        let mut out = Vec::with_capacity(len);
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.format_major.to_le_bytes());
        out.extend_from_slice(&self.format_minor.to_le_bytes());
        out.extend_from_slice(&self.k1.to_bits().to_le_bytes());
        out.extend_from_slice(&self.b.to_bits().to_le_bytes());
        out.extend_from_slice(&self.analyzer_hash.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.next_gen.to_le_bytes());
        out.extend_from_slice(&self.ndocs.to_le_bytes());
        out.extend_from_slice(&self.sum_dl.to_le_bytes());
        out.extend_from_slice(&self.freelist_head.to_le_bytes());
        out.extend_from_slice(&self.high_water.to_le_bytes());
        out.extend_from_slice(&self.maint_requested_at.to_le_bytes());
        debug_assert_eq!(out.len(), SIFT_META_BASE_SIZE);
        if len == SIFT_META_BASE_SIZE {
            return out;
        }
        out.extend_from_slice(&self.maint_failed_at.to_le_bytes());
        out.extend_from_slice(&self.maint_errcode.to_le_bytes());
        out.extend_from_slice(&self.maint_errmsg);
        out.extend_from_slice(&self.analyzer_config);
        // 4 bytes alignment padding before 8-byte aligned scope_floor (64 + 8 + 4 + 192 + 128 = 396 -> 400)
        out.extend_from_slice(&[0u8; 4]);
        for st in &self.scope_floor {
            out.extend_from_slice(&st.lineage.to_le_bytes());
            out.extend_from_slice(&st.xmin.to_le_bytes());
            out.extend_from_slice(&st.reserved.to_le_bytes());
        }
        for &p in &self.scope_paid {
            out.extend_from_slice(&p.to_le_bytes());
        }
        for r in &self.reads {
            out.extend_from_slice(&r.generation.to_le_bytes());
            out.extend_from_slice(&r.paid.to_le_bytes());
        }
        out.extend_from_slice(&self.maint_ok_at.to_le_bytes());
        out.extend_from_slice(&self.last_shrink.to_le_bytes());
        out.extend_from_slice(&self.failures_total.to_le_bytes());
        out.extend_from_slice(&self.maint_ok_ms.to_le_bytes());
        out.extend_from_slice(&self.maint_ok_job.to_le_bytes());
        out.extend_from_slice(&self.shrink_blocked.to_le_bytes());
        out.extend_from_slice(&self.inserted.to_le_bytes());
        debug_assert_eq!(out.len(), SIFT_META_FULL_SIZE);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < SIFT_META_BASE_SIZE {
            return Err(corrupt_index(format!(
                "metapage payload too short: {} bytes",
                bytes.len()
            )));
        }
        let mut c = WireCursor::new(bytes);
        let magic = c.read_u32()?;
        let format_major = c.read_u16()?;
        let format_minor = c.read_u16()?;
        if magic != SIFT_MAGIC || format_major != SIFT_FORMAT_MAJOR {
            return Err(corrupt_index(format!(
                "invalid F1 metapage magic=0x{magic:08x} major={format_major}"
            )));
        }
        if format_minor > SIFT_FORMAT_MINOR {
            return Err(SiftError::unsupported(
                format!("unsupported F1 format minor {format_minor}"),
                "Upgrade pg_sift to a release supporting this format minor.",
            ));
        }
        let mut m = Self {
            magic,
            format_major,
            format_minor,
            k1: c.read_f32()?,
            b: c.read_f32()?,
            analyzer_hash: c.read_u32()?,
            flags: c.read_u32()?,
            next_gen: c.read_u64()?,
            ndocs: c.read_u64()?,
            sum_dl: c.read_u64()?,
            freelist_head: c.read_u32()?,
            high_water: c.read_u32()?,
            maint_requested_at: c.read_i64()?,
            ..Self::default()
        };
        if bytes.len() >= SIFT_META_FULL_SIZE {
            m.maint_failed_at = c.read_i64()?;
            m.maint_errcode = c.read_u32()?;
            m.maint_errmsg
                .copy_from_slice(c.read_bytes(SIFT_MAINT_ERRMSG_LEN)?);
            m.analyzer_config
                .copy_from_slice(c.read_bytes(SIFT_TSCONFIG_BYTES)?);
            let _pad = c.read_bytes(4)?;
            for st in &mut m.scope_floor {
                st.lineage = c.read_u64()?;
                st.xmin = c.read_u32()?;
                st.reserved = c.read_u32()?;
            }
            for p in &mut m.scope_paid {
                *p = c.read_u64()?;
            }
            for r in &mut m.reads {
                r.generation = c.read_u64()?;
                r.paid = c.read_u64()?;
            }
            m.maint_ok_at = c.read_i64()?;
            m.last_shrink = c.read_i64()?;
            m.failures_total = c.read_u32()?;
            m.maint_ok_ms = c.read_u32()?;
            m.maint_ok_job = c.read_u16()?;
            m.shrink_blocked = c.read_u16()?;
            m.inserted = c.read_u32()?;
        }
        Ok(m)
    }
}

/// Segment directory entry (`SiftSegEntry`, exactly 56 bytes, zero padding).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftSegEntry {
    pub generation: u64,
    pub kind: u8,
    pub format: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub reserved: u32,
    pub pad: u32,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub bytes: u64,
}

impl SiftSegEntry {
    #[inline]
    pub const fn seg_kind(&self) -> Option<SiftSegKind> {
        SiftSegKind::from_u8(self.kind)
    }

    #[inline]
    pub const fn is_wbuf(&self) -> bool {
        self.kind == SiftSegKind::WbufOpen as u8 || self.kind == SiftSegKind::WbufSealed as u8
    }

    #[inline]
    pub const fn is_scope(&self) -> bool {
        self.kind == SiftSegKind::Immutable as u8 && (self.flags & SIFT_SEG_SCOPE) != 0
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.generation.to_le_bytes());
        out.push(self.kind);
        out.push(self.format);
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.header_blk.to_le_bytes());
        out.extend_from_slice(&self.sb_lo.to_le_bytes());
        out.extend_from_slice(&self.sb_hi.to_le_bytes());
        out.extend_from_slice(&self.reserved.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
        out.extend_from_slice(&self.ndocs.to_le_bytes());
        out.extend_from_slice(&self.sum_dl.to_le_bytes());
        out.extend_from_slice(&self.bytes.to_le_bytes());
    }

    pub fn decode(c: &mut WireCursor<'_>) -> Result<Self, SiftError> {
        Ok(Self {
            generation: c.read_u64()?,
            kind: c.read_u8()?,
            format: c.read_u8()?,
            flags: c.read_u16()?,
            header_blk: c.read_u32()?,
            sb_lo: c.read_u32()?,
            sb_hi: c.read_u32()?,
            reserved: c.read_u32()?,
            pad: c.read_u32()?,
            ndocs: c.read_u64()?,
            sum_dl: c.read_u64()?,
            bytes: c.read_u64()?,
        })
    }
}

/// Chained directory reference (`SiftChainRef`, exactly 64 bytes).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftChainRef {
    pub blk: u32,
    pub n: u16,
    pub at: u16,
    pub generation: u64,
    pub lineage: u64,
    pub lo: [u8; SIFT_BOUND_BYTES],
}

impl Default for SiftChainRef {
    fn default() -> Self {
        Self {
            blk: BlockNo::INVALID.as_u32(),
            n: 0,
            at: 0,
            generation: 0,
            lineage: 0,
            lo: [0u8; SIFT_BOUND_BYTES],
        }
    }
}

impl SiftChainRef {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.blk.to_le_bytes());
        out.extend_from_slice(&self.n.to_le_bytes());
        out.extend_from_slice(&self.at.to_le_bytes());
        out.extend_from_slice(&self.generation.to_le_bytes());
        out.extend_from_slice(&self.lineage.to_le_bytes());
        out.extend_from_slice(&self.lo);
    }

    pub fn decode(c: &mut WireCursor<'_>) -> Result<Self, SiftError> {
        Ok(Self {
            blk: c.read_u32()?,
            n: c.read_u16()?,
            at: c.read_u16()?,
            generation: c.read_u64()?,
            lineage: c.read_u64()?,
            lo: c.read_array()?,
        })
    }
}

/// Section offset/length pair (`SiftSectionRef`, 16 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftSectionRef {
    pub off: u64,
    pub len: u64,
}

/// Immutable segment header page (`SiftSegHeaderData`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SiftSegHeader {
    pub generation: u64,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub nterms: u64,
    pub avgdl_ref: f32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub live_first: u32,
    pub live_npages: u32,
    pub dictroot_n: u32,
    pub dictroot_off: u64,
    pub sections: [SiftSectionRef; SIFT_NSECTIONS],
    pub extents: Vec<ExtentRange>,
    /// Optional trailing mirror bytes (`MRR1`) after `extents[]`.
    pub extra: Vec<u8>,
}

impl SiftSegHeader {
    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        if self.extents.len() > SIFT_MAX_EXTENTS {
            return Err(SiftError::limit(
                format!(
                    "segment has {} extents (max {SIFT_MAX_EXTENTS})",
                    self.extents.len()
                ),
                "Merge segments to reduce fragmentation.",
            ));
        }
        let total =
            SIFT_SEG_HEADER_BASE_SIZE + self.extents.len() * SIFT_EXTENT_SIZE + self.extra.len();
        if total > SIFT_PAGE_PAYLOAD {
            return Err(SiftError::limit(
                format!("segment header ({total} bytes) exceeds page payload"),
                "Reduce mirror size or merge segment extents.",
            ));
        }
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&self.generation.to_le_bytes());
        out.extend_from_slice(&self.ndocs.to_le_bytes());
        out.extend_from_slice(&self.sum_dl.to_le_bytes());
        out.extend_from_slice(&self.nterms.to_le_bytes());
        out.extend_from_slice(&self.avgdl_ref.to_bits().to_le_bytes());
        out.extend_from_slice(&self.sb_lo.to_le_bytes());
        out.extend_from_slice(&self.sb_hi.to_le_bytes());
        out.extend_from_slice(&self.live_first.to_le_bytes());
        out.extend_from_slice(&self.live_npages.to_le_bytes());
        out.extend_from_slice(&self.dictroot_n.to_le_bytes());
        out.extend_from_slice(&self.dictroot_off.to_le_bytes());
        for sec in &self.sections {
            out.extend_from_slice(&sec.off.to_le_bytes());
            out.extend_from_slice(&sec.len.to_le_bytes());
        }
        out.extend_from_slice(&(self.extents.len() as u32).to_le_bytes());
        // 4-byte padding so `SiftExtent` array starts at offset 136 (matching C layout: 64 + 64 + 4 + 4? Let's verify exact C offset!).
        // Wait: generation(8)+ndocs(8)+sum_dl(8)+nterms(8)=32; avgdl_ref(4)+sb_lo(4)+sb_hi(4)+live_first(4)+live_npages(4)+dictroot_n(4)=24 -> 56;
        // dictroot_off(8)->64; sections[4]*16=64 -> 128; nextents(4) -> 132; extents[0] is struct{u32,u32} (4-byte aligned!) -> 132!
        // Let's keep exact C offset: 132!
        for ext in &self.extents {
            out.extend_from_slice(&ext.start.as_u32().to_le_bytes());
            out.extend_from_slice(&ext.nblocks.to_le_bytes());
        }
        out.extend_from_slice(&self.extra);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < 132 {
            return Err(corrupt_index("segment header truncated"));
        }
        let mut c = WireCursor::new(bytes);
        let generation = c.read_u64()?;
        let ndocs = c.read_u64()?;
        let sum_dl = c.read_u64()?;
        let nterms = c.read_u64()?;
        let avgdl_ref = c.read_f32()?;
        let sb_lo = c.read_u32()?;
        let sb_hi = c.read_u32()?;
        let live_first = c.read_u32()?;
        let live_npages = c.read_u32()?;
        let dictroot_n = c.read_u32()?;
        let dictroot_off = c.read_u64()?;
        let mut sections = [SiftSectionRef::default(); SIFT_NSECTIONS];
        for sec in &mut sections {
            sec.off = c.read_u64()?;
            sec.len = c.read_u64()?;
        }
        let nextents = c.read_u32()? as usize;
        if nextents > SIFT_MAX_EXTENTS || c.remaining() < nextents * SIFT_EXTENT_SIZE {
            return Err(corrupt_index(format!(
                "segment header has invalid nextents={nextents} for {} remaining bytes",
                c.remaining()
            )));
        }
        let mut extents = Vec::with_capacity(nextents);
        for _ in 0..nextents {
            let start = BlockNo::new(c.read_u32()?);
            let nblocks = c.read_u32()?;
            extents.push(
                ExtentRange::new(start, nblocks)
                    .map_err(|_| corrupt_index("invalid extent in segment header"))?,
            );
        }
        let extra = bytes[c.pos()..].to_vec();
        Ok(Self {
            generation,
            ndocs,
            sum_dl,
            nterms,
            avgdl_ref,
            sb_lo,
            sb_hi,
            live_first,
            live_npages,
            dictroot_n,
            dictroot_off,
            sections,
            extents,
            extra,
        })
    }
}

/// One lane descriptor (`SiftLaneData`, 12 bytes).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftLaneData {
    pub head: u32,
    pub tail: u32,
    pub npages: u32,
}

impl Default for SiftLaneData {
    fn default() -> Self {
        Self {
            head: BlockNo::INVALID.as_u32(),
            tail: BlockNo::INVALID.as_u32(),
            npages: 0,
        }
    }
}

/// Write buffer header (`SiftWbufHeaderData`, 104 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftWbufHeader {
    pub generation: u64,
    pub lanes: [SiftLaneData; SIFT_LANES],
}

impl SiftWbufHeader {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.generation.to_le_bytes());
        for lane in &self.lanes {
            out.extend_from_slice(&lane.head.to_le_bytes());
            out.extend_from_slice(&lane.tail.to_le_bytes());
            out.extend_from_slice(&lane.npages.to_le_bytes());
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < SIFT_WBUF_HEADER_SIZE {
            return Err(corrupt_index("wbuf header truncated"));
        }
        let mut c = WireCursor::new(bytes);
        let generation = c.read_u64()?;
        let mut lanes = [SiftLaneData::default(); SIFT_LANES];
        for lane in &mut lanes {
            lane.head = c.read_u32()?;
            lane.tail = c.read_u32()?;
            lane.npages = c.read_u32()?;
        }
        Ok(Self { generation, lanes })
    }
}

/// Lane data page common prefix (`SiftLanePageHead`, 8 bytes).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftLanePageHead {
    pub next: u32,
    pub nrecs: u16,
    pub flags: u16,
}

impl Default for SiftLanePageHead {
    fn default() -> Self {
        Self {
            next: BlockNo::INVALID.as_u32(),
            nrecs: 0,
            flags: 0,
        }
    }
}

impl SiftLanePageHead {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.next.to_le_bytes());
        out.extend_from_slice(&self.nrecs.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut c = WireCursor::new(bytes);
        Ok(Self {
            next: c.read_u32()?,
            nrecs: c.read_u16()?,
            flags: c.read_u16()?,
        })
    }
}

/// Free extent record (`SiftFreeExtent`, 16 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftFreeExtent {
    pub start: u32,
    pub nblocks: u32,
    /// `0` means invalid/immediately reusable (`InvalidFullTransactionId`).
    pub safexid: u64,
}

impl SiftFreeExtent {
    #[inline]
    pub const fn end(self) -> u32 {
        self.start.saturating_add(self.nblocks)
    }

    #[inline]
    pub const fn is_reusable(self, horizon_xid: u64) -> bool {
        self.safexid == 0 || self.safexid <= horizon_xid
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.start.to_le_bytes());
        out.extend_from_slice(&self.nblocks.to_le_bytes());
        out.extend_from_slice(&self.safexid.to_le_bytes());
    }

    pub fn decode(c: &mut WireCursor<'_>) -> Result<Self, SiftError> {
        Ok(Self {
            start: c.read_u32()?,
            nblocks: c.read_u32()?,
            safexid: c.read_u64()?,
        })
    }
}

pub use crate::bound::{SiftBound, SiftComp, SiftKeyRange, SiftRange, range_span};

pub use sift_abi::align::{align4, align8};
