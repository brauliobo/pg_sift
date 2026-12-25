//! PostgreSQL/Sift Format 2 page envelope, CRC32C, safe `PageReader`/`PageWriter`,
//! and pre-commit `validate_f2_page()` invariants matching `src/core/page.h`,
//! `src/core/xlog.h`, and `src/core/f2/meta.c`.

use sift_host::SiftError;

use crate::le;

/// PostgreSQL block size required by Sift (8192 bytes).
pub use sift_abi::pg::BLCKSZ;
/// Standard PostgreSQL page layout version (`PG_PAGE_LAYOUT_VERSION`).
pub const PG_PAGE_LAYOUT_VERSION: u16 = 4;
/// Encoded `pd_pagesize_version` for 8192-byte pages (`(BLCKSZ & 0xFF00) | 4`).
pub const PG_PAGESIZE_VERSION: u16 = ((BLCKSZ as u16) & 0xFF00) | PG_PAGE_LAYOUT_VERSION;

/// Block number of the relation metapage.
pub const SIFT_METAPAGE_BLKNO: u32 = 0;
/// Block number of the FSM allocator root page.
pub const SIFT_FSM_BLKNO: u32 = 1;
/// Format 2 page lock floor (non-block lock namespace above F1 locks 0..6).
pub const SIFT_F2_LOCK_FLOOR: u32 = 0xFFFF_6000;
/// Sentinel matching any partition ID during `PageReader::expect`.
pub const SIFT_PART_ID_ANY: u32 = u32::MAX;
/// Maximum pages registered in one PostgreSQL GenericXLog transaction.
pub const MAX_GENERIC_XLOG_PAGES: usize = 4;

/// Byte offset where page payload begins (`MAXALIGN(SizeOfPageHeaderData) == 24`).
pub const SIFT_PAGE_DATA_OFFSET: usize = 24;
/// Size of `SiftPageOpaque` (`MAXALIGN(sizeof(SiftPageOpaqueData)) == 16`).
pub const SIFT_PAGE_OPAQUE_SIZE: usize = 16;
/// Byte offset where `SiftPageOpaque` starts (`8192 - 16 == 8176`).
pub const SIFT_PAGE_SPECIAL_OFFSET: usize = BLCKSZ - SIFT_PAGE_OPAQUE_SIZE;
/// Usable payload bytes per page (`8192 - 24 - 16 == 8152`).
pub use sift_host::SIFT_PAGE_PAYLOAD;

/// Standard Format 2 page CRC32C offset within payload (`SIFT_PAGE_CRC_OFF`).
pub const SIFT_PAGE_CRC_OFF: usize = 8;
/// Standard Format 2 page CRC32C start offset within payload (`SIFT_PAGE_CRC_FROM`).
pub const SIFT_PAGE_CRC_FROM: usize = 12;

/// Page index holding logical byte offset `b` (`SIFT_PAYLOAD_PAGE`).
#[inline]
pub const fn payload_page(b: u64) -> u64 {
    b / (SIFT_PAGE_PAYLOAD as u64)
}

/// Byte offset within the page holding logical byte offset `b` (`SIFT_PAYLOAD_OFF`).
#[inline]
pub const fn payload_off(b: u64) -> usize {
    (b % (SIFT_PAGE_PAYLOAD as u64)) as usize
}

/// Number of pages required to store `n` logical bytes (`SIFT_PAYLOAD_PAGES`).
#[inline]
pub const fn payload_pages(n: u64) -> u64 {
    if n == 0 {
        0
    } else {
        n.div_ceil(SIFT_PAGE_PAYLOAD as u64)
    }
}

/// Total logical bytes carried by `np` pages (`SIFT_PAYLOAD_BYTES`).
#[inline]
pub const fn payload_bytes(np: u64) -> u64 {
    np * (SIFT_PAGE_PAYLOAD as u64)
}

/// Incremental Castagnoli CRC32C hasher matching PostgreSQL `INIT_CRC32C`/`COMP_CRC32C`/`FIN_CRC32C`.
///
/// Delegates to `sift_simd::agg::crc32c_update` (runtime-dispatched SSE4.2 / ARMv8 CRC / slice-by-8).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Crc32cHasher {
    state: u32,
}

impl Crc32cHasher {
    #[inline]
    pub const fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    #[inline]
    pub fn update(&mut self, bytes: &[u8]) {
        self.state = sift_simd::agg::crc32c_update(self.state, bytes);
    }

    #[inline]
    pub const fn finalize(self) -> u32 {
        self.state ^ 0xFFFF_FFFF
    }
}

impl Default for Crc32cHasher {
    fn default() -> Self {
        Self::new()
    }
}

/// Computes PostgreSQL-compatible Castagnoli CRC32C (`sift_crc32c`).
#[inline]
pub fn crc32c(data: &[u8]) -> u32 {
    sift_simd::agg::crc32c(data)
}

/// On-disk page type enum mirroring `enum SiftPageType` in `src/core/page.h`.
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
    Freelist = 8,
    Free = 9,
    DirRoot = 10,
    DirLeaf = 11,
    // Format major 2 page types (Meta, Data, Free are shared with F1)
    PartDir = 32,
    PartList = 33,
    PartHdr = 34,
    ExtList = 35,
    Delvec = 36,
    L0Slab = 37,
    PendDel = 38,
    FsmMeta = 39,
    FsmPage = 40,
    ScopeDir = 41,
    ColDelta = 42,
    PackedPart = 43,
    // 44 is retired (was SIFT_PT_PROJDIR)
    TierDir = 45,
    KeyJrnl = 46,
    ColDeltaDir = 47,
    FsmSlabs = 48,
    PartTail = 49,
    DerivedLink = 50,
    PackOwners = 51,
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
            8 => Some(Self::Freelist),
            9 => Some(Self::Free),
            10 => Some(Self::DirRoot),
            11 => Some(Self::DirLeaf),
            32 => Some(Self::PartDir),
            33 => Some(Self::PartList),
            34 => Some(Self::PartHdr),
            35 => Some(Self::ExtList),
            36 => Some(Self::Delvec),
            37 => Some(Self::L0Slab),
            38 => Some(Self::PendDel),
            39 => Some(Self::FsmMeta),
            40 => Some(Self::FsmPage),
            41 => Some(Self::ScopeDir),
            42 => Some(Self::ColDelta),
            43 => Some(Self::PackedPart),
            45 => Some(Self::TierDir),
            46 => Some(Self::KeyJrnl),
            47 => Some(Self::ColDeltaDir),
            48 => Some(Self::FsmSlabs),
            49 => Some(Self::PartTail),
            50 => Some(Self::DerivedLink),
            51 => Some(Self::PackOwners),
            _ => None,
        }
    }

    /// Mirrors `page_is_recycled_by_gen` in `src/core/f2/meta.c`.
    #[inline]
    pub const fn is_recycled_by_gen(self) -> bool {
        matches!(
            self,
            Self::PartDir
                | Self::L0Slab
                | Self::PendDel
                | Self::ColDelta
                | Self::ColDeltaDir
                | Self::PartTail
        )
    }
}

/// Decoded 24-byte PostgreSQL `PageHeaderData`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PgPageHeader {
    pub pd_lsn_xlogid: u32,
    pub pd_lsn_xrecoff: u32,
    pub pd_checksum: u16,
    pub pd_flags: u16,
    pub pd_lower: u16,
    pub pd_upper: u16,
    pub pd_special: u16,
    pub pd_pagesize_version: u16,
    pub pd_prune_xid: u32,
}

impl PgPageHeader {
    pub const WIRE_SIZE: usize = 24;

    pub fn decode(page: &[u8; BLCKSZ]) -> Self {
        Self {
            pd_lsn_xlogid: le::u32_at(page, 0),
            pd_lsn_xrecoff: le::u32_at(page, 4),
            pd_checksum: le::u16_at(page, 8),
            pd_flags: le::u16_at(page, 10),
            pd_lower: le::u16_at(page, 12),
            pd_upper: le::u16_at(page, 14),
            pd_special: le::u16_at(page, 16),
            pd_pagesize_version: le::u16_at(page, 18),
            pd_prune_xid: le::u32_at(page, 20),
        }
    }

    pub fn encode(&self, page: &mut [u8; BLCKSZ]) {
        le::put_u32_at(page, 0, self.pd_lsn_xlogid);
        le::put_u32_at(page, 4, self.pd_lsn_xrecoff);
        le::put_u16_at(page, 8, self.pd_checksum);
        le::put_u16_at(page, 10, self.pd_flags);
        le::put_u16_at(page, 12, self.pd_lower);
        le::put_u16_at(page, 14, self.pd_upper);
        le::put_u16_at(page, 16, self.pd_special);
        le::put_u16_at(page, 18, self.pd_pagesize_version);
        le::put_u32_at(page, 20, self.pd_prune_xid);
    }

    /// Combined 64-bit PostgreSQL LSN (`((uint64) xlogid << 32) | xrecoff`).
    #[inline]
    pub const fn lsn(&self) -> u64 {
        ((self.pd_lsn_xlogid as u64) << 32) | (self.pd_lsn_xrecoff as u64)
    }
}

/// 16-byte page special space mirroring `SiftPageOpaqueData` in `src/core/page.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPageOpaque {
    pub page_type: u16,
    pub flags: u16,
    pub part_id: u32,
    pub generation: u64,
}

impl SiftPageOpaque {
    pub const WIRE_SIZE: usize = 16;

    pub fn decode(page: &[u8; BLCKSZ]) -> Self {
        let base = SIFT_PAGE_SPECIAL_OFFSET;
        Self {
            page_type: le::u16_at(page, base),
            flags: le::u16_at(page, base + 2),
            part_id: le::u32_at(page, base + 4),
            generation: le::u64_at(page, base + 8),
        }
    }

    pub fn encode(&self, page: &mut [u8; BLCKSZ]) {
        let base = SIFT_PAGE_SPECIAL_OFFSET;
        le::put_u16_at(page, base, self.page_type);
        le::put_u16_at(page, base + 2, self.flags);
        le::put_u32_at(page, base + 4, self.part_id);
        le::put_u64_at(page, base + 8, self.generation);
    }

    #[inline]
    pub const fn kind(&self) -> Option<SiftPageType> {
        SiftPageType::from_u16(self.page_type)
    }
}

/// Pre-commit GenericXLog page validation violations matching `src/core/xlog.h`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PageViolation {
    /// Full-image page fails `sift_page_layout_ok` (bad `pd_special`, `pd_lower`, `pd_upper`, or non-FSM trailer).
    InvalidLayout,
    /// `pd_special` changed or does not equal `BLCKSZ - 16`, or `pd_upper > pd_special`,
    /// or `pd_upper` changed on a non-`SIFT_PT_FSM_META` page.
    SpecialOrUpperChanged,
    /// `pd_lower < SIFT_PAGE_DATA_OFFSET` or `pd_lower > pd_upper`.
    LowerOutOfBounds,
    /// One or more bytes inside `[pd_special, BLCKSZ)` changed on a delta update.
    SpecialSpaceChanged,
    /// Non-zero byte written inside `[pd_lower, pd_upper)` which GenericXLog will not carry.
    NonZeroPastLower { offset: usize },
}

impl PageViolation {
    pub const fn message(self) -> &'static str {
        match self {
            Self::InvalidLayout => "the page built is not laid out as a page of the index",
            Self::SpecialOrUpperChanged => "the page header's pd_special or pd_upper changed",
            Self::LowerOutOfBounds => "pd_lower lies outside the payload of the page",
            Self::SpecialSpaceChanged => "a byte of the special space changed",
            Self::NonZeroPastLower { .. } => {
                "a byte past pd_lower was written, which the log does not carry"
            }
        }
    }
}

impl From<PageViolation> for SiftError {
    fn from(v: PageViolation) -> Self {
        Self::Invariant {
            msg: v.message().to_owned(),
        }
    }
}

/// Pure-Rust equivalent of `sift_page_layout_ok()` in `src/core/page.h`.
pub fn page_layout_ok(page: &[u8; BLCKSZ]) -> bool {
    let hdr = PgPageHeader::decode(page);
    let special = SIFT_PAGE_SPECIAL_OFFSET as u16;
    let data_off = SIFT_PAGE_DATA_OFFSET as u16;
    if hdr.pd_special != special
        || hdr.pd_lower < data_off
        || hdr.pd_lower > hdr.pd_upper
        || hdr.pd_upper > hdr.pd_special
    {
        return false;
    }
    if hdr.pd_upper != hdr.pd_special {
        let opaque = SiftPageOpaque::decode(page);
        if opaque.page_type != SiftPageType::FsmMeta as u16 {
            return false;
        }
    }
    true
}

/// Pure-Rust equivalent of `sift_page_write_violation()` in `src/core/xlog.h`.
pub fn page_write_violation(
    before: &[u8; BLCKSZ],
    after: &[u8; BLCKSZ],
) -> Result<(), PageViolation> {
    let b = PgPageHeader::decode(before);
    let a = PgPageHeader::decode(after);
    let special = SIFT_PAGE_SPECIAL_OFFSET as u16;
    let data_off = SIFT_PAGE_DATA_OFFSET as u16;

    if a.pd_special != b.pd_special
        || a.pd_special != special
        || a.pd_upper > a.pd_special
        || (a.pd_upper != b.pd_upper
            && SiftPageOpaque::decode(after).page_type != SiftPageType::FsmMeta as u16)
    {
        return Err(PageViolation::SpecialOrUpperChanged);
    }
    if a.pd_lower < data_off || a.pd_lower > a.pd_upper {
        return Err(PageViolation::LowerOutOfBounds);
    }
    let sp = usize::from(a.pd_special);
    if before[sp..BLCKSZ] != after[sp..BLCKSZ] {
        return Err(PageViolation::SpecialSpaceChanged);
    }
    let lo = usize::from(a.pd_lower);
    let hi = usize::from(a.pd_upper);
    if before[lo..hi] != after[lo..hi] {
        for i in lo..hi {
            if after[i] != before[i] && after[i] != 0 {
                return Err(PageViolation::NonZeroPastLower { offset: i });
            }
        }
    }
    Ok(())
}

/// Pre-commit validator for `XlogTx::commit()` guarding every Format 2 disk write.
///
/// - `before = None`: full-image page (`GENERIC_XLOG_FULL_IMAGE`); validates `page_layout_ok`.
/// - `before = Some(orig)`: delta update; validates `page_write_violation(orig, after)`.
pub fn validate_f2_page(
    before: Option<&[u8; BLCKSZ]>,
    after: &[u8; BLCKSZ],
) -> Result<(), PageViolation> {
    match before {
        None => {
            if page_layout_ok(after) {
                Ok(())
            } else {
                Err(PageViolation::InvalidLayout)
            }
        }
        Some(orig) => page_write_violation(orig, after),
    }
}

/// Computes `page_payload_crc` matching `src/core/f2/meta.c`:
/// CRC32C over `[24 + 12 .. pd_lower)` followed by `[pd_upper .. pd_special)`.
pub fn page_payload_crc(page: &[u8; BLCKSZ]) -> Option<u32> {
    if !page_layout_ok(page) {
        return None;
    }
    let hdr = PgPageHeader::decode(page);
    let used = usize::from(hdr.pd_lower) - SIFT_PAGE_DATA_OFFSET;
    if used < SIFT_PAGE_CRC_FROM {
        return None;
    }
    let start = SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_FROM;
    let lower = usize::from(hdr.pd_lower);
    let upper = usize::from(hdr.pd_upper);
    let special = usize::from(hdr.pd_special);

    let mut hasher = Crc32cHasher::new();
    hasher.update(&page[start..lower]);
    hasher.update(&page[upper..special]);
    Some(hasher.finalize())
}

/// Safe, bounds-checked read-only view over an 8 KiB Format 2 page.
#[derive(Copy, Clone, Debug)]
pub struct PageReader<'a> {
    page: &'a [u8; BLCKSZ],
    hdr: PgPageHeader,
    opaque: SiftPageOpaque,
}

impl<'a> PageReader<'a> {
    /// Opens a page after verifying `page_layout_ok`.
    pub fn open(page: &'a [u8; BLCKSZ]) -> Result<Self, SiftError> {
        if !page_layout_ok(page) {
            return Err(SiftError::CorruptIndex {
                msg: "invalid Format 2 page layout".to_owned(),
                detail: "page header pd_lower/pd_upper/pd_special failed layout check".to_owned(),
            });
        }
        Ok(Self {
            page,
            hdr: PgPageHeader::decode(page),
            opaque: SiftPageOpaque::decode(page),
        })
    }

    /// Opens a page from a dynamic byte slice, requiring exact `BLCKSZ` length.
    pub fn open_slice(bytes: &'a [u8]) -> Result<Self, SiftError> {
        let arr: &'a [u8; BLCKSZ] = bytes.try_into().map_err(|_| SiftError::CorruptIndex {
            msg: "invalid Format 2 page size".to_owned(),
            detail: format!("expected {BLCKSZ} bytes, found {}", bytes.len()),
        })?;
        Self::open(arr)
    }

    #[inline]
    pub const fn as_bytes(&self) -> &'a [u8; BLCKSZ] {
        self.page
    }

    #[inline]
    pub const fn header(&self) -> PgPageHeader {
        self.hdr
    }

    #[inline]
    pub const fn opaque(&self) -> SiftPageOpaque {
        self.opaque
    }

    #[inline]
    pub const fn lsn(&self) -> u64 {
        self.hdr.lsn()
    }

    #[inline]
    pub fn page_type(&self) -> Option<SiftPageType> {
        self.opaque.kind()
    }

    /// Number of used payload bytes (`pd_lower - SIFT_PAGE_DATA_OFFSET`).
    #[inline]
    pub const fn used(&self) -> usize {
        (self.hdr.pd_lower as usize) - SIFT_PAGE_DATA_OFFSET
    }

    /// Used payload slice `[SIFT_PAGE_DATA_OFFSET .. pd_lower)`.
    #[inline]
    pub fn payload(&self) -> &'a [u8] {
        &self.page[SIFT_PAGE_DATA_OFFSET..usize::from(self.hdr.pd_lower)]
    }

    /// Full payload area `[SIFT_PAGE_DATA_OFFSET .. pd_upper)`.
    #[inline]
    pub fn payload_capacity(&self) -> &'a [u8] {
        &self.page[SIFT_PAGE_DATA_OFFSET..usize::from(self.hdr.pd_upper)]
    }

    /// Trailer slice `[pd_upper .. pd_special)` (non-empty only on `SIFT_PT_FSM_META`).
    #[inline]
    pub fn trailer(&self) -> &'a [u8] {
        &self.page[usize::from(self.hdr.pd_upper)..usize::from(self.hdr.pd_special)]
    }

    /// Verifies the standard Format 2 page CRC32C at `SIFT_PAGE_CRC_OFF` (`sift_page_sum_ok`).
    pub fn sum_ok(&self) -> bool {
        let payload = self.payload();
        if payload.len() < SIFT_PAGE_CRC_FROM {
            return false;
        }
        let stored = le::u32_at(payload, SIFT_PAGE_CRC_OFF);
        page_payload_crc(self.page) == Some(stored)
    }

    /// Verifies standard Format 2 page checksum, returning `Err(CorruptIndex)` on mismatch.
    pub fn verify_sum(&self) -> Result<(), SiftError> {
        if self.sum_ok() {
            Ok(())
        } else {
            Err(SiftError::CorruptIndex {
                msg: "Format 2 page CRC32C mismatch".to_owned(),
                detail: format!(
                    "page type {} gen {} used {}",
                    self.opaque.page_type,
                    self.opaque.generation,
                    self.used()
                ),
            })
        }
    }

    /// Validates page type, generation, partition ID, and zero flags (`sift_page_expect`).
    pub fn expect(
        &self,
        expected_type: SiftPageType,
        expected_gen: u64,
        expected_part_id: u32,
    ) -> Result<(), SiftError> {
        let o = self.opaque;
        let bad_type = o.page_type != expected_type as u16;
        let bad_part = expected_part_id != SIFT_PART_ID_ANY && o.part_id != expected_part_id;
        let bad_gen = (expected_gen != 0 && o.generation != expected_gen)
            || (expected_gen == 0 && o.generation == 0 && expected_type.is_recycled_by_gen());
        let bad_flags = o.flags != 0;

        if bad_type || bad_part || bad_gen || bad_flags {
            return Err(SiftError::CorruptIndex {
                msg: "Format 2 page opaque header mismatch".to_owned(),
                detail: format!(
                    "expected type {} part {} gen {}, found type {} part {} gen {} flags {}",
                    expected_type as u16,
                    expected_part_id,
                    expected_gen,
                    o.page_type,
                    o.part_id,
                    o.generation,
                    o.flags
                ),
            });
        }
        Ok(())
    }
}

/// Safe, bounds-checked writer for constructing or updating an 8 KiB Format 2 page.
#[derive(Debug)]
pub struct PageWriter<'a> {
    page: &'a mut [u8; BLCKSZ],
}

impl<'a> PageWriter<'a> {
    /// Zeroes `page` and initializes a fresh Format 2 page (`sift_page_init_part`).
    pub fn init(
        page: &'a mut [u8; BLCKSZ],
        page_type: SiftPageType,
        generation: u64,
        part_id: u32,
    ) -> Self {
        page.fill(0);
        let hdr = PgPageHeader {
            pd_lsn_xlogid: 0,
            pd_lsn_xrecoff: 0,
            pd_checksum: 0,
            pd_flags: 0,
            pd_lower: SIFT_PAGE_DATA_OFFSET as u16,
            pd_upper: SIFT_PAGE_SPECIAL_OFFSET as u16,
            pd_special: SIFT_PAGE_SPECIAL_OFFSET as u16,
            pd_pagesize_version: PG_PAGESIZE_VERSION,
            pd_prune_xid: 0,
        };
        hdr.encode(page);
        let opaque = SiftPageOpaque {
            page_type: page_type as u16,
            flags: 0,
            part_id,
            generation,
        };
        opaque.encode(page);
        Self { page }
    }

    /// Wraps an already-initialized Format 2 page after validating its layout.
    pub fn from_existing(page: &'a mut [u8; BLCKSZ]) -> Result<Self, SiftError> {
        if !page_layout_ok(page) {
            return Err(SiftError::CorruptIndex {
                msg: "cannot open PageWriter on invalid page layout".to_owned(),
                detail: String::new(),
            });
        }
        Ok(Self { page })
    }

    #[inline]
    pub fn header(&self) -> PgPageHeader {
        PgPageHeader::decode(self.page)
    }

    #[inline]
    pub fn opaque(&self) -> SiftPageOpaque {
        SiftPageOpaque::decode(self.page)
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8; BLCKSZ] {
        self.page
    }

    /// Maximum payload bytes available before `pd_upper`.
    #[inline]
    pub fn max_payload(&self) -> usize {
        usize::from(self.header().pd_upper) - SIFT_PAGE_DATA_OFFSET
    }

    /// Mutable access to the entire writable payload space `[SIFT_PAGE_DATA_OFFSET .. pd_upper)`.
    #[inline]
    pub fn payload_area_mut(&mut self) -> &mut [u8] {
        let upper = usize::from(self.header().pd_upper);
        &mut self.page[SIFT_PAGE_DATA_OFFSET..upper]
    }

    /// Sets `pd_lower = SIFT_PAGE_DATA_OFFSET + used`, enforcing bounds against `pd_upper`.
    pub fn set_used(&mut self, used: usize) -> Result<(), SiftError> {
        let max = self.max_payload();
        if used > max {
            return Err(SiftError::InvalidParam {
                msg: format!("page used length {used} exceeds payload capacity {max}"),
            });
        }
        let mut hdr = self.header();
        hdr.pd_lower = (SIFT_PAGE_DATA_OFFSET + used) as u16;
        hdr.encode(self.page);
        Ok(())
    }

    /// Writes `data` at offset `off` inside payload and advances `pd_lower` if needed.
    pub fn write_payload_at(&mut self, off: usize, data: &[u8]) -> Result<(), SiftError> {
        let end = off
            .checked_add(data.len())
            .ok_or_else(|| SiftError::InvalidParam {
                msg: "page payload offset overflow".to_owned(),
            })?;
        let max = self.max_payload();
        if end > max {
            return Err(SiftError::InvalidParam {
                msg: format!("payload write [{}..{}) exceeds capacity {}", off, end, max),
            });
        }
        self.page[SIFT_PAGE_DATA_OFFSET + off..SIFT_PAGE_DATA_OFFSET + end].copy_from_slice(data);
        let cur_used = usize::from(self.header().pd_lower) - SIFT_PAGE_DATA_OFFSET;
        if end > cur_used {
            self.set_used(end)?;
        }
        Ok(())
    }

    /// Sets `pd_upper` to reserve a fixed trailer `[upper .. pd_special)` on `SIFT_PT_FSM_META`.
    pub fn set_fsm_trailer_upper(&mut self, upper: usize) -> Result<(), SiftError> {
        if self.opaque().page_type != SiftPageType::FsmMeta as u16 {
            return Err(SiftError::InvalidParam {
                msg: "only SIFT_PT_FSM_META pages may lower pd_upper".to_owned(),
            });
        }
        let mut hdr = self.header();
        if upper < usize::from(hdr.pd_lower) || upper > usize::from(hdr.pd_special) {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "pd_upper {upper} must lie within [{}..={}]",
                    hdr.pd_lower, hdr.pd_special
                ),
            });
        }
        hdr.pd_upper = upper as u16;
        hdr.encode(self.page);
        Ok(())
    }

    /// Mutable access to `[pd_upper .. pd_special)` trailer (FSM root pages).
    pub fn trailer_mut(&mut self) -> &mut [u8] {
        let hdr = self.header();
        &mut self.page[usize::from(hdr.pd_upper)..usize::from(hdr.pd_special)]
    }

    /// Seals standard Format 2 page CRC32C at payload offset `SIFT_PAGE_CRC_OFF` (`sift_page_seal`).
    pub fn seal(&mut self) -> Result<u32, SiftError> {
        let crc = page_payload_crc(self.page).ok_or_else(|| SiftError::InvalidParam {
            msg: "cannot seal Format 2 page with used < SIFT_PAGE_CRC_FROM".to_owned(),
        })?;
        le::put_u32_at(self.page, SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_OFF, crc);
        Ok(crc)
    }

    /// Seals Block 0 metapage `struct_size`, `pd_lower`, and `SiftMetaCommon.crc32c` (`sift_meta_seal`).
    pub fn seal_meta(&mut self, struct_size: usize) -> Result<u32, SiftError> {
        const META_MIN: usize = 32;
        const META_STRUCT_SIZE_OFF: usize = 10;
        const META_CRC_OFF: usize = 12;
        const META_CRC_FROM: usize = 16;

        if self.opaque().page_type != SiftPageType::Meta as u16 {
            return Err(SiftError::InvalidParam {
                msg: "seal_meta requires a SIFT_PT_META page".to_owned(),
            });
        }
        if struct_size < META_MIN || struct_size > self.max_payload() {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid metapage struct_size {struct_size}"),
            });
        }
        self.set_used(struct_size)?;
        le::put_u16_at(
            self.page,
            SIFT_PAGE_DATA_OFFSET + META_STRUCT_SIZE_OFF,
            struct_size as u16,
        );
        let crc = crc32c(
            &self.page[SIFT_PAGE_DATA_OFFSET + META_CRC_FROM..SIFT_PAGE_DATA_OFFSET + struct_size],
        );
        le::put_u32_at(self.page, SIFT_PAGE_DATA_OFFSET + META_CRC_OFF, crc);
        Ok(crc)
    }

    /// Borrows the underlying page as a validated `PageReader`.
    pub fn as_reader(&self) -> Result<PageReader<'_>, SiftError> {
        PageReader::open(self.page)
    }
}
