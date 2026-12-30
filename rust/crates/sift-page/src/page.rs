//! PostgreSQL/Sift Format 2 page envelope, CRC32C, safe `PageReader`/`PageWriter`,
//! and pre-commit `validate_f2_page()` invariants matching `core/page.h`,
//! `core/xlog.h`, and `src/core/f2/meta.c`.

use sift_host::SiftError;

use sift_abi::bytes::{put_u16_at, put_u32_at, put_u64_at, try_u16_at, u16_at, u32_at, u64_at};

/// PostgreSQL block size required by Sift (8192 bytes).
pub use sift_abi::pg::BLCKSZ;
const PD_LOWER: usize = 12;
const PD_UPPER: usize = 14;
const PD_SPECIAL: usize = 16;
const PD_PAGESIZE_VERSION: usize = 18;
/// Standard PostgreSQL page layout version (`PG_PAGE_LAYOUT_VERSION`).
pub(crate) const PG_PAGE_LAYOUT_VERSION: u16 = 4;
/// Encoded `pd_pagesize_version` for 8192-byte pages (`(BLCKSZ & 0xFF00) | 4`).
pub(crate) const PG_PAGESIZE_VERSION: u16 = ((BLCKSZ as u16) & 0xFF00) | PG_PAGE_LAYOUT_VERSION;

/// Block number of the relation metapage.
pub const SIFT_METAPAGE_BLKNO: u32 = 0;
/// Block number of the FSM allocator root page.
pub const SIFT_FSM_BLKNO: u32 = 1;
/// Format 2 page lock floor (non-block lock namespace above F1 locks 0..6).
pub const SIFT_F2_LOCK_FLOOR: u32 = 0xFFFF_6000;
/// Sentinel matching any partition ID during `PageReader::check_header`.
pub const SIFT_PART_ID_ANY: u32 = u32::MAX;
/// Maximum pages registered in one PostgreSQL GenericXLog transaction.
pub const MAX_GENERIC_XLOG_PAGES: usize = 4;

/// Byte offset where page payload begins (`MAXALIGN(SizeOfPageHeaderData) == 24`).
pub const SIFT_PAGE_DATA_OFFSET: usize = 24;
/// Size of `SiftPageOpaque` (`MAXALIGN(sizeof(SiftPageOpaqueData)) == 16`).
pub(crate) const SIFT_PAGE_OPAQUE_SIZE: usize = 16;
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
    if n == 0 { 0 } else { n.div_ceil(SIFT_PAGE_PAYLOAD as u64) }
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

pub use sift_simd::agg::crc32c;

/// On-disk page type enum mirroring `enum SiftPageType` in `core/page.h`.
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
    pub(crate) const fn is_recycled_by_gen(self) -> bool {
        matches!(
            self,
            Self::PartDir | Self::L0Slab | Self::PendDel | Self::ColDelta | Self::ColDeltaDir | Self::PartTail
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
            pd_lsn_xlogid: u32_at(page, 0),
            pd_lsn_xrecoff: u32_at(page, 4),
            pd_checksum: u16_at(page, 8),
            pd_flags: u16_at(page, 10),
            pd_lower: u16_at(page, 12),
            pd_upper: u16_at(page, 14),
            pd_special: u16_at(page, 16),
            pd_pagesize_version: u16_at(page, 18),
            pd_prune_xid: u32_at(page, 20),
        }
    }

    pub fn encode(&self, page: &mut [u8; BLCKSZ]) {
        put_u32_at(page, 0, self.pd_lsn_xlogid);
        put_u32_at(page, 4, self.pd_lsn_xrecoff);
        put_u16_at(page, 8, self.pd_checksum);
        put_u16_at(page, 10, self.pd_flags);
        put_u16_at(page, 12, self.pd_lower);
        put_u16_at(page, 14, self.pd_upper);
        put_u16_at(page, 16, self.pd_special);
        put_u16_at(page, 18, self.pd_pagesize_version);
        put_u32_at(page, 20, self.pd_prune_xid);
    }

    /// Combined 64-bit PostgreSQL LSN (`((uint64) xlogid << 32) | xrecoff`).
    #[inline]
    pub const fn lsn(&self) -> u64 {
        ((self.pd_lsn_xlogid as u64) << 32) | (self.pd_lsn_xrecoff as u64)
    }
}

/// 16-byte page special space mirroring `SiftPageOpaqueData` in `core/page.h`.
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
            page_type: u16_at(page, base),
            flags: u16_at(page, base + 2),
            part_id: u32_at(page, base + 4),
            generation: u64_at(page, base + 8),
        }
    }

    pub fn encode(&self, page: &mut [u8; BLCKSZ]) {
        let base = SIFT_PAGE_SPECIAL_OFFSET;
        put_u16_at(page, base, self.page_type);
        put_u16_at(page, base + 2, self.flags);
        put_u32_at(page, base + 4, self.part_id);
        put_u64_at(page, base + 8, self.generation);
    }

    #[inline]
    pub const fn kind(&self) -> Option<SiftPageType> {
        SiftPageType::from_u16(self.page_type)
    }
}

/// Whether `pd_lower`, `pd_upper` and `pd_special` frame a page of ours. Only the root page of the
/// allocator has bytes between `pd_upper` and the special space.
pub fn page_layout_ok(page: &[u8; BLCKSZ]) -> bool {
    let [lower, upper, special] = [PD_LOWER, PD_UPPER, PD_SPECIAL].map(|at| usize::from(u16_at(page, at)));
    special == SIFT_PAGE_SPECIAL_OFFSET
        && SIFT_PAGE_DATA_OFFSET <= lower
        && lower <= upper
        && upper <= special
        && (upper == special || page_kind(page) == SiftPageType::FsmMeta as u16)
}

/// Bytes used after the page header; 0 for a page that is not initialized or cut off.
#[inline]
pub fn page_used(page: &[u8]) -> usize {
    try_u16_at(page, PD_LOWER).map_or(0, |lower| usize::from(lower).saturating_sub(SIFT_PAGE_DATA_OFFSET))
}

/// Sets the bytes used after the page header, for callers that have checked the room.
#[inline]
pub fn page_set_used(page: &mut [u8], used: usize) {
    put_u16_at(page, PD_LOWER, (SIFT_PAGE_DATA_OFFSET + used) as u16);
}

/// The page type of the special space.
#[inline]
pub fn page_kind(page: &[u8; BLCKSZ]) -> u16 {
    u16_at(page, SIFT_PAGE_SPECIAL_OFFSET)
}

/// Turns any buffer into an empty page.
pub fn page_init(page: &mut [u8; BLCKSZ], kind: u16, generation: u64, part_id: u32) {
    page.fill(0);
    put_u16_at(page, PD_LOWER, SIFT_PAGE_DATA_OFFSET as u16);
    put_u16_at(page, PD_UPPER, SIFT_PAGE_SPECIAL_OFFSET as u16);
    put_u16_at(page, PD_SPECIAL, SIFT_PAGE_SPECIAL_OFFSET as u16);
    put_u16_at(page, PD_PAGESIZE_VERSION, PG_PAGESIZE_VERSION);
    SiftPageOpaque { page_type: kind, flags: 0, part_id, generation }.encode(page);
}

/// CRC-32C of the used bytes behind the checksum field and of the bytes between `pd_upper` and the
/// special space. `None` when the header frames no such bytes.
fn page_checksum(page: &[u8; BLCKSZ]) -> Option<u32> {
    if !page_layout_ok(page) || page_used(page) < SIFT_PAGE_CRC_FROM {
        return None;
    }
    let mut hasher = Crc32cHasher::new();
    hasher.update(&page[SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_FROM..usize::from(u16_at(page, PD_LOWER))]);
    hasher.update(&page[usize::from(u16_at(page, PD_UPPER))..SIFT_PAGE_SPECIAL_OFFSET]);
    Some(hasher.finalize())
}

/// Stores the checksum of a Format 2 page. It cannot fail, so it may run in a critical section: a page
/// whose header frames no payload gets none, and `page_sum_ok` refuses such a page whatever it holds.
pub fn page_seal(page: &mut [u8; BLCKSZ]) {
    if let Some(sum) = page_checksum(page) {
        put_u32_at(page, SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_OFF, sum);
    }
}

/// Whether a Format 2 page is framed and matches its checksum.
pub fn page_sum_ok(page: &[u8; BLCKSZ]) -> bool {
    page_checksum(page) == Some(u32_at(page, SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_OFF))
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
            return Err(SiftError::corrupt_index("invalid Format 2 page layout")
                .with_detail("page header pd_lower/pd_upper/pd_special failed layout check"));
        }
        Ok(Self { page, hdr: PgPageHeader::decode(page), opaque: SiftPageOpaque::decode(page) })
    }

    /// Opens a page from a dynamic byte slice, requiring exact `BLCKSZ` length.
    pub fn open_slice(bytes: &'a [u8]) -> Result<Self, SiftError> {
        let arr: &'a [u8; BLCKSZ] = bytes.try_into().map_err(|_| {
            SiftError::corrupt_index("invalid Format 2 page size")
                .with_detail(format!("expected {BLCKSZ} bytes, found {}", bytes.len()))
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

    /// Verifies the standard Format 2 page CRC32C at `SIFT_PAGE_CRC_OFF` (`sift_page_sum_ok`).
    pub fn sum_ok(&self) -> bool {
        page_sum_ok(self.page)
    }

    /// Verifies standard Format 2 page checksum, returning `Err(CorruptIndex)` on mismatch.
    pub fn verify_sum(&self) -> Result<(), SiftError> {
        if self.sum_ok() {
            Ok(())
        } else {
            Err(SiftError::corrupt_index("Format 2 page CRC32C mismatch").with_detail(format!(
                "page type {} gen {} used {}",
                self.opaque.page_type,
                self.opaque.generation,
                self.used()
            )))
        }
    }

    /// Validates page type, generation, partition ID, and zero flags (`sift_page_expect`).
    pub fn check_header(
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
            return Err(SiftError::corrupt_index("Format 2 page opaque header mismatch").with_detail(format!(
                "expected type {} part {} gen {}, found type {} part {} gen {} flags {}",
                expected_type as u16, expected_part_id, expected_gen, o.page_type, o.part_id, o.generation, o.flags
            )));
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
    pub fn init(page: &'a mut [u8; BLCKSZ], page_type: SiftPageType, generation: u64, part_id: u32) -> Self {
        page_init(page, page_type as u16, generation, part_id);
        Self { page }
    }

    /// Wraps an already-initialized Format 2 page after validating its layout.
    pub fn from_existing(page: &'a mut [u8; BLCKSZ]) -> Result<Self, SiftError> {
        if !page_layout_ok(page) {
            return Err(SiftError::corrupt_index("cannot open PageWriter on invalid page layout"));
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
    pub(crate) fn max_payload(&self) -> usize {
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
            return Err(SiftError::invalid(format!("page used length {used} exceeds payload capacity {max}")));
        }
        page_set_used(self.page, used);
        Ok(())
    }

    /// Writes `data` at offset `off` inside payload and advances `pd_lower` if needed.
    pub fn write_payload_at(&mut self, off: usize, data: &[u8]) -> Result<(), SiftError> {
        let end = off.checked_add(data.len()).ok_or_else(|| SiftError::invalid("page payload offset overflow"))?;
        let max = self.max_payload();
        if end > max {
            return Err(SiftError::invalid(format!("payload write [{}..{}) exceeds capacity {}", off, end, max)));
        }
        self.page[SIFT_PAGE_DATA_OFFSET + off..SIFT_PAGE_DATA_OFFSET + end].copy_from_slice(data);
        if end > page_used(self.page) {
            self.set_used(end)?;
        }
        Ok(())
    }

    /// Sets `pd_upper` to reserve a fixed trailer `[upper .. pd_special)` on `SIFT_PT_FSM_META`.
    pub fn set_fsm_trailer_upper(&mut self, upper: usize) -> Result<(), SiftError> {
        if self.opaque().page_type != SiftPageType::FsmMeta as u16 {
            return Err(SiftError::invalid("only SIFT_PT_FSM_META pages may lower pd_upper"));
        }
        let hdr = self.header();
        if upper < usize::from(hdr.pd_lower) || upper > usize::from(hdr.pd_special) {
            return Err(SiftError::invalid(format!(
                "pd_upper {upper} must lie within [{}..={}]",
                hdr.pd_lower, hdr.pd_special
            )));
        }
        put_u16_at(self.page, PD_UPPER, upper as u16);
        Ok(())
    }

    /// Mutable access to `[pd_upper .. pd_special)` trailer (FSM root pages).
    pub fn trailer_mut(&mut self) -> &mut [u8] {
        let hdr = self.header();
        &mut self.page[usize::from(hdr.pd_upper)..usize::from(hdr.pd_special)]
    }

    /// Stores the checksum of the page and returns it.
    pub fn seal(&mut self) -> Result<u32, SiftError> {
        let sum = page_checksum(self.page)
            .ok_or_else(|| SiftError::invalid("cannot seal Format 2 page with used < SIFT_PAGE_CRC_FROM"))?;
        put_u32_at(self.page, SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_OFF, sum);
        Ok(sum)
    }

    /// Seals Block 0 metapage `struct_size`, `pd_lower`, and `SiftMetaCommon.crc32c` (`sift_meta_seal`).
    pub fn seal_meta(&mut self, struct_size: usize) -> Result<u32, SiftError> {
        const META_MIN: usize = 32;
        const META_STRUCT_SIZE_OFF: usize = 10;
        const META_CRC_OFF: usize = 12;
        const META_CRC_FROM: usize = 16;

        if self.opaque().page_type != SiftPageType::Meta as u16 {
            return Err(SiftError::invalid("seal_meta requires a SIFT_PT_META page"));
        }
        if struct_size < META_MIN || struct_size > self.max_payload() {
            return Err(SiftError::invalid(format!("invalid metapage struct_size {struct_size}")));
        }
        self.set_used(struct_size)?;
        put_u16_at(self.page, SIFT_PAGE_DATA_OFFSET + META_STRUCT_SIZE_OFF, struct_size as u16);
        let crc = crc32c(&self.page[SIFT_PAGE_DATA_OFFSET + META_CRC_FROM..SIFT_PAGE_DATA_OFFSET + struct_size]);
        put_u32_at(self.page, SIFT_PAGE_DATA_OFFSET + META_CRC_OFF, crc);
        Ok(crc)
    }
}
