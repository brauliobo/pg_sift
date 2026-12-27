//! CDDIR v2 sparse granule coverage (`SiftCdCoverage`), CRC32C validation,
//! page room/append/widen layout, binary search, page marking, and parallel DSM
//! view header encoding/decoding (`src/table/f2/col_delta/dir_cov.c`).

use core::ffi::CStr;
use core::ops::Range;
use sift_abi::bytes::put_u16_at;
use sift_abi::bytes::put_u32_at;
use sift_abi::bytes::put_u64_at;
use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD};
use sift_shred::crc32c;

pub const PAGE_DATA_OFF: usize = SIFT_PAGE_DATA_OFFSET as usize;
pub const PAGE_PAYLOAD: usize = SIFT_PAGE_PAYLOAD;
pub const SIFT_CDDIR_VER_V2: u16 = 2;
pub const SIFT_CDDIR_HAS_COV: u16 = 1 << 1;
pub const SIFT_CDDIR_MAX_ENTRIES: u32 = 250;
pub const SIFT_CDCOV_MAGIC: u32 = 0x4344_4332;
pub const SIFT_CDCOV_PAGE_CAP: usize = 256;
pub const SIFT_PAR_CDVIEW_MAGIC: u32 = 0x4344_5632;
pub const SIFT_PAR_CDVIEW_COV_COMPLETE: u32 = 1 << 0;
pub const COL_DELTA_PAGE_HDR_SIZE: usize = 64;
pub const ENTRY_HDR_SIZE: usize = 32;
pub const DIR_HDR_SIZE: usize = 48;
pub const DIR_ENTRY_SIZE: usize = 32;
pub const COV_HDR_SIZE: usize = 16;
pub const COV_ITEM_SIZE: usize = 24;
pub const PAR_CDVIEW_HDR_SIZE: usize = 16;

/// Trait allowing zero-copy safe coverage algorithms over both native
/// [`CdCoverage`] and FFI `#[repr(C)]` mirrors without `transmute`.
pub trait CdCovItem: Copy {
    fn part_gen(self) -> u64;
    fn word_no(self) -> u32;
    fn page_ordinal(self) -> u16;
    fn flags(self) -> u16;
    fn granules(self) -> u64;
    fn set_granules(&mut self, granules: u64);
    fn from_parts(
        part_gen: u64,
        word_no: u32,
        page_ordinal: u16,
        flags: u16,
        granules: u64,
    ) -> Self;
}

/// Safe native representation of a 24-byte `SiftCdCoverage` item.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CdCoverage {
    pub part_gen: u64,
    pub word_no: u32,
    pub page_ordinal: u16,
    pub flags: u16,
    pub granules: u64,
}

impl CdCovItem for CdCoverage {
    #[inline]
    fn part_gen(self) -> u64 {
        self.part_gen
    }
    #[inline]
    fn word_no(self) -> u32 {
        self.word_no
    }
    #[inline]
    fn page_ordinal(self) -> u16 {
        self.page_ordinal
    }
    #[inline]
    fn flags(self) -> u16 {
        self.flags
    }
    #[inline]
    fn granules(self) -> u64 {
        self.granules
    }
    #[inline]
    fn set_granules(&mut self, granules: u64) {
        self.granules = granules;
    }
    #[inline]
    fn from_parts(
        part_gen: u64,
        word_no: u32,
        page_ordinal: u16,
        flags: u16,
        granules: u64,
    ) -> Self {
        Self {
            part_gen,
            word_no,
            page_ordinal,
            flags,
            granules,
        }
    }
}

impl CdCoverage {
    #[inline]
    pub fn decode_le(b: &[u8]) -> Self {
        Self {
            part_gen: u64_at(b, 0),
            word_no: u32_at(b, 8),
            page_ordinal: u16_at(b, 12),
            flags: u16_at(b, 14),
            granules: u64_at(b, 16),
        }
    }

    #[inline]
    pub fn encode_le(self, b: &mut [u8]) {
        put_u64_at(b, 0, self.part_gen);
        put_u32_at(b, 8, self.word_no);
        put_u16_at(b, 12, self.page_ordinal);
        put_u16_at(b, 14, self.flags);
        put_u64_at(b, 16, self.granules);
    }
}

/// Decoded `SiftColDeltaDirHdr` (48 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DirHdr {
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

impl DirHdr {
    #[inline]
    pub fn decode_le(b: &[u8]) -> Self {
        Self {
            magic: u32_at(b, 0),
            version: u16_at(b, 4),
            flags: u16_at(b, 6),
            crc32c: u32_at(b, 8),
            part_id: u32_at(b, 12),
            nentries: u32_at(b, 16),
            total_delta_pages: u32_at(b, 20),
            next_dir_blk: u32_at(b, 24),
            chain_mask: u32_at(b, 28),
            min_xid: u64_at(b, 32),
            max_xid: u64_at(b, 40),
        }
    }

    #[inline]
    pub fn encode_le(self, b: &mut [u8]) {
        put_u32_at(b, 0, self.magic);
        put_u16_at(b, 4, self.version);
        put_u16_at(b, 6, self.flags);
        put_u32_at(b, 8, self.crc32c);
        put_u32_at(b, 12, self.part_id);
        put_u32_at(b, 16, self.nentries);
        put_u32_at(b, 20, self.total_delta_pages);
        put_u32_at(b, 24, self.next_dir_blk);
        put_u32_at(b, 28, self.chain_mask);
        put_u64_at(b, 32, self.min_xid);
        put_u64_at(b, 40, self.max_xid);
    }
}

/// Decoded `SiftCdCovHdr` (16 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CovHdr {
    pub magic: u32,
    pub ncov: u32,
    pub cov_crc: u32,
    pub flags: u32,
}

impl CovHdr {
    #[inline]
    pub fn decode_le(b: &[u8]) -> Self {
        Self {
            magic: u32_at(b, 0),
            ncov: u32_at(b, 4),
            cov_crc: u32_at(b, 8),
            flags: u32_at(b, 12),
        }
    }

    #[inline]
    pub fn encode_le(self, b: &mut [u8]) {
        put_u32_at(b, 0, self.magic);
        put_u32_at(b, 4, self.ncov);
        put_u32_at(b, 8, self.cov_crc);
        put_u32_at(b, 12, self.flags);
    }
}

/// Decoded layout of a serialized parallel CDDIR view (`SiftParCdViewHdr`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ParCdViewLayout {
    pub nentries: u32,
    pub ncov: u32,
    pub cov_complete: bool,
    pub entries_off: usize,
    pub cov_off: usize,
}

#[inline]
pub fn page_used(page: &[u8]) -> usize {
    if page.len() < 14 {
        return 0;
    }
    let pd_lower = u16_at(page, 12) as usize;
    pd_lower.saturating_sub(PAGE_DATA_OFF)
}

#[inline]
pub fn page_set_used(page: &mut [u8], used: usize) {
    if page.len() >= 14 {
        put_u16_at(page, 12, (PAGE_DATA_OFF + used) as u16);
    }
}

/// Sorts and merges `cov` in place by `(part_gen, word_no, page_ordinal)`,
/// OR-ing granule masks of identical keys and dropping zero-mask items.
pub fn cov_sort_merge<T: CdCovItem>(cov: &mut [T]) -> usize {
    if cov.is_empty() {
        return 0;
    }
    sift_host::sort::sort_unstable_by(&mut cov[..], &mut |a, b| {
        a.part_gen()
            .cmp(&b.part_gen())
            .then_with(|| a.word_no().cmp(&b.word_no()))
            .then_with(|| a.page_ordinal().cmp(&b.page_ordinal()))
    });
    let mut out = 0usize;
    for i in 0..cov.len() {
        let cur = cov[i];
        if cur.granules() == 0 {
            continue;
        }
        if out > 0 {
            let prev = &mut cov[out - 1];
            if prev.part_gen() == cur.part_gen()
                && prev.word_no() == cur.word_no()
                && prev.page_ordinal() == cur.page_ordinal()
            {
                prev.set_granules(prev.granules() | cur.granules());
                continue;
            }
        }
        cov[out] = cur;
        out += 1;
    }
    out
}

/// Binary searches sorted `cov` for exact `(part_gen, word_no, page_ord)`.
pub fn cov_find_exact<T: CdCovItem>(
    cov: &[T],
    part_gen: u64,
    word_no: u32,
    page_ord: u16,
) -> Option<usize> {
    let mut lo = 0usize;
    let mut hi = cov.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let c = cov[mid];
        if (c.part_gen(), c.word_no(), c.page_ordinal()) < (part_gen, word_no, page_ord) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo < cov.len()
        && cov[lo].part_gen() == part_gen
        && cov[lo].word_no() == word_no
        && cov[lo].page_ordinal() == page_ord
    {
        Some(lo)
    } else {
        None
    }
}

/// Finds the contiguous range of items matching `part_gen` in sorted `cov`.
pub fn cov_for_gen_range<T: CdCovItem>(cov: &[T], part_gen: u64) -> Range<usize> {
    let start = cov.partition_point(|c| c.part_gen() < part_gen);
    let mut end = start;
    while end < cov.len() && cov[end].part_gen() == part_gen {
        end += 1;
    }
    start..end
}

/// Returns true iff `(part_gen, granule_id)` is marked dirty in sorted `cov`.
pub fn cov_granule_dirty<T: CdCovItem>(cov: &[T], part_gen: u64, granule_id: u32) -> bool {
    let range = cov_for_gen_range(cov, part_gen);
    if range.is_empty() {
        return false;
    }
    let slice = &cov[range];
    let word_no = granule_id >> 6;
    let bit = 1u64 << (granule_id & 63);
    let mut idx = slice.partition_point(|c| c.word_no() < word_no);
    while idx < slice.len() && slice[idx].word_no() == word_no {
        if (slice[idx].granules() & bit) != 0 {
            return true;
        }
        idx += 1;
    }
    false
}

/// Marks `wanted[ord] = 1` for every delta page covering `(part_gen, granule_lo..=granule_hi)`.
/// Returns the number of newly marked pages.
pub fn cov_mark_pages<T: CdCovItem>(
    cov: &[T],
    part_gen: u64,
    by_granule: bool,
    granule_lo: u32,
    granule_hi: u32,
    wanted: &mut [u8],
) -> usize {
    if wanted.is_empty() {
        return 0;
    }
    if part_gen == 0 {
        wanted.fill(1);
        return wanted.len();
    }
    let range = cov_for_gen_range(cov, part_gen);
    if range.is_empty() {
        return 0;
    }
    let slice = &cov[range];
    let wlo = granule_lo >> 6;
    let whi = granule_hi >> 6;
    let lo = if by_granule {
        slice.partition_point(|c| c.word_no() < wlo)
    } else {
        0
    };
    let mut marked = 0usize;
    for &item in &slice[lo..] {
        let mut mask = item.granules();
        if by_granule {
            if item.word_no() > whi {
                break;
            }
            if item.word_no() == wlo && (granule_lo & 63) != 0 {
                mask &= !((1u64 << (granule_lo & 63)) - 1);
            }
            if item.word_no() == whi && (granule_hi & 63) != 63 {
                mask &= (1u64 << ((granule_hi & 63) + 1)) - 1;
            }
        }
        let ord = item.page_ordinal() as usize;
        if mask != 0 && ord < wanted.len() && wanted[ord] == 0 {
            wanted[ord] = 1;
            marked += 1;
        }
    }
    marked
}

#[inline]
fn decode_hdr_cov_fields(rec: &[u8]) -> (u64, u32, usize) {
    (u64_at(rec, 0), u32_at(rec, 8), u16_at(rec, 20) as usize)
}

/// Extracts sparse granule coverage from raw delta record bytes into `dst`.
pub fn cov_extract_records<T: CdCovItem>(buf: &[u8], page_ordinal: u16, dst: &mut [T]) -> usize {
    if buf.is_empty() || dst.is_empty() {
        return 0;
    }
    let mut off = 0usize;
    let mut n = 0usize;
    while off + ENTRY_HDR_SIZE <= buf.len() {
        let (part_gen, granule_id, rec_bytes) = decode_hdr_cov_fields(&buf[off..]);
        if rec_bytes < ENTRY_HDR_SIZE || off + rec_bytes > buf.len() {
            break;
        }
        if n == dst.len() {
            n = cov_sort_merge(&mut dst[..n]);
            if n >= dst.len() {
                break;
            }
        }
        dst[n] = T::from_parts(
            part_gen,
            granule_id >> 6,
            page_ordinal,
            0,
            1u64 << (granule_id & 63),
        );
        n += 1;
        off += rec_bytes;
    }
    cov_sort_merge(&mut dst[..n])
}

/// Extracts sparse granule coverage from an 8192-byte column-delta data page.
pub fn cov_extract_page<T: CdCovItem>(page: &[u8], page_ordinal: u16, dst: &mut [T]) -> usize {
    if page.len() < SIFT_RS_BLCKSZ {
        return 0;
    }
    let first = PAGE_DATA_OFF + COL_DELTA_PAGE_HDR_SIZE;
    let end = (PAGE_DATA_OFF + page_used(page)).min(SIFT_RS_BLCKSZ);
    if end <= first {
        return 0;
    }
    cov_extract_records(&page[first..end], page_ordinal, dst)
}

/// Returns true when `page` is a CDDIR v2 page carrying sparse coverage.
pub fn page_is_v2(page: &[u8]) -> bool {
    if page.len() < PAGE_DATA_OFF + DIR_HDR_SIZE {
        return false;
    }
    let h = DirHdr::decode_le(&page[PAGE_DATA_OFF..]);
    h.version == SIFT_CDDIR_VER_V2 && (h.flags & SIFT_CDDIR_HAS_COV) != 0
}

/// Computes `(cov_hdr_offset_from_page_start, cov_items_offset_from_page_start)`.
pub fn cov_page_offsets(page: &[u8]) -> Option<(usize, usize)> {
    if page.len() < PAGE_DATA_OFF + DIR_HDR_SIZE {
        return None;
    }
    let h = DirHdr::decode_le(&page[PAGE_DATA_OFF..]);
    let ch_off = PAGE_DATA_OFF + DIR_HDR_SIZE + (h.nentries as usize) * DIR_ENTRY_SIZE;
    let items_off = ch_off + COV_HDR_SIZE;
    if items_off <= page.len() {
        Some((ch_off, items_off))
    } else {
        None
    }
}

/// Validates a CDDIR v2 page's coverage header, byte length, CRC32C, and ordinals.
pub fn cov_page_check(page: &[u8]) -> Result<(), &'static CStr> {
    if page.len() < SIFT_RS_BLCKSZ {
        return Err(c"a v2 column delta directory page is too short for its coverage header");
    }
    let used = page_used(page);
    let h = DirHdr::decode_le(&page[PAGE_DATA_OFF..]);
    let entries_end = DIR_HDR_SIZE + (h.nentries as usize) * DIR_ENTRY_SIZE;
    if entries_end + COV_HDR_SIZE > used {
        return Err(c"a v2 column delta directory page is too short for its coverage header");
    }
    let ch = CovHdr::decode_le(&page[PAGE_DATA_OFF + entries_end..]);
    if ch.magic != SIFT_CDCOV_MAGIC || ch.flags != 0 {
        return Err(c"a v2 column delta directory page has an invalid coverage header");
    }
    let cov_bytes = (ch.ncov as usize) * COV_ITEM_SIZE;
    let need = entries_end + COV_HDR_SIZE + cov_bytes;
    if need != used || need > PAGE_PAYLOAD {
        return Err(c"a v2 column delta directory page coverage length does not match page size");
    }
    let cov_start = PAGE_DATA_OFF + entries_end + COV_HDR_SIZE;
    let raw_cov = &page[cov_start..cov_start + cov_bytes];
    let computed_crc = if ch.ncov == 0 { 0 } else { crc32c(raw_cov) };
    if computed_crc != ch.cov_crc {
        return Err(c"a v2 column delta directory page coverage checksum does not match");
    }
    let lo_ord = h.total_delta_pages.saturating_sub(h.nentries);
    for chunk in raw_cov.chunks_exact(COV_ITEM_SIZE) {
        let c = CdCoverage::decode_le(chunk);
        let ord = u32::from(c.page_ordinal);
        if c.flags != 0 || c.granules == 0 || ord < lo_ord || ord >= h.total_delta_pages {
            return Err(c"a v2 column delta directory coverage record is out of range");
        }
    }
    Ok(())
}

/// Checks if a CDDIR page has room for `add_entries` and `add_cov` additional items.
pub fn cov_page_room(page: &[u8], add_entries: i32, add_cov: u32) -> bool {
    if page.len() < PAGE_DATA_OFF + DIR_HDR_SIZE {
        return false;
    }
    let h = DirHdr::decode_le(&page[PAGE_DATA_OFF..]);
    let cur_ncov = if page_is_v2(page) {
        let Some((ch_off, _)) = cov_page_offsets(page) else {
            return false;
        };
        CovHdr::decode_le(&page[ch_off..]).ncov
    } else {
        0
    };
    let next_entries = h.nentries.saturating_add(add_entries.max(0) as u32);
    if next_entries > SIFT_CDDIR_MAX_ENTRIES {
        return false;
    }
    let need = DIR_HDR_SIZE
        + (next_entries as usize) * DIR_ENTRY_SIZE
        + COV_HDR_SIZE
        + ((cur_ncov as usize) + (add_cov as usize)) * COV_ITEM_SIZE;
    need <= PAGE_PAYLOAD
}

fn read_page_cov_items(page: &[u8], cov_off: usize, ncov: usize, out: &mut Vec<CdCoverage>) {
    out.clear();
    out.reserve(ncov);
    for i in 0..ncov {
        let off = cov_off + i * COV_ITEM_SIZE;
        out.push(CdCoverage::decode_le(&page[off..off + COV_ITEM_SIZE]));
    }
}

fn write_page_cov_items(page: &mut [u8], cov_off: usize, items: &[CdCoverage]) -> u32 {
    for (i, item) in items.iter().enumerate() {
        let off = cov_off + i * COV_ITEM_SIZE;
        item.encode_le(&mut page[off..off + COV_ITEM_SIZE]);
    }
    if items.is_empty() {
        0
    } else {
        crc32c(&page[cov_off..cov_off + items.len() * COV_ITEM_SIZE])
    }
}

/// Checks whether widening the last entry on a CDDIR v2 page by `batch_bytes` fits.
pub fn cov_can_widen_last(page: &[u8], batch_bytes: &[u8]) -> bool {
    if batch_bytes.is_empty() || !page_is_v2(page) {
        return true;
    }
    let h = DirHdr::decode_le(&page[PAGE_DATA_OFF..]);
    let last_ord = h.total_delta_pages.saturating_sub(1) as u16;
    let mut add = [CdCoverage::default(); SIFT_CDCOV_PAGE_CAP];
    let nadd = cov_extract_records(batch_bytes, last_ord, &mut add);
    let Some((ch_off, cov_off)) = cov_page_offsets(page) else {
        return false;
    };
    let ch = CovHdr::decode_le(&page[ch_off..]);
    let cur_ncov = ch.ncov as usize;
    if cov_off + cur_ncov * COV_ITEM_SIZE > page.len() {
        return false;
    }
    let mut cur = Vec::with_capacity(cur_ncov);
    read_page_cov_items(page, cov_off, cur_ncov, &mut cur);
    let mut extra = 0u32;
    for item in &add[..nadd] {
        if cov_find_exact(&cur, item.part_gen, item.word_no, last_ord).is_none() {
            extra += 1;
        }
    }
    cov_page_room(page, 0, extra)
}

/// Widens the coverage block of a CDDIR v2 page in place (caller seals the page after).
/// Returns false on overflow invariant failure.
pub fn cov_page_widen_last(page: &mut [u8], batch_bytes: &[u8]) -> bool {
    if batch_bytes.is_empty() || !page_is_v2(page) {
        return true;
    }
    let h = DirHdr::decode_le(&page[PAGE_DATA_OFF..]);
    let last_ord = h.total_delta_pages.saturating_sub(1) as u16;
    let mut add = [CdCoverage::default(); SIFT_CDCOV_PAGE_CAP];
    let nadd = cov_extract_records(batch_bytes, last_ord, &mut add);
    if nadd == 0 {
        return true;
    }
    let Some((ch_off, cov_off)) = cov_page_offsets(page) else {
        return false;
    };
    let mut ch = CovHdr::decode_le(&page[ch_off..]);
    let orig_ncov = ch.ncov as usize;
    let max_cov = (PAGE_DATA_OFF + PAGE_PAYLOAD).saturating_sub(cov_off) / COV_ITEM_SIZE;
    if orig_ncov > max_cov || cov_off + orig_ncov * COV_ITEM_SIZE > page.len() {
        return false;
    }
    let mut items = Vec::with_capacity((orig_ncov + nadd).min(max_cov));
    read_page_cov_items(page, cov_off, orig_ncov, &mut items);
    for item in &add[..nadd] {
        if let Some(pos) =
            cov_find_exact(&items[..orig_ncov], item.part_gen, item.word_no, last_ord)
        {
            items[pos].granules |= item.granules;
        } else {
            if items.len() >= max_cov {
                return false;
            }
            items.push(*item);
        }
    }
    let merged = cov_sort_merge(&mut items);
    items.truncate(merged);
    let crc = write_page_cov_items(page, cov_off, &items);
    ch.ncov = merged as u32;
    ch.cov_crc = crc;
    ch.encode_le(&mut page[ch_off..ch_off + COV_HDR_SIZE]);
    let new_used = (cov_off - PAGE_DATA_OFF) + merged * COV_ITEM_SIZE;
    page_set_used(page, new_used);
    true
}

/// Appends raw directory entry bytes (`n_entries * 32`) and coverage items
/// (`ncov * 24`) to a CDDIR v2 page (caller handles `sift_cddir_upgrade`,
/// `chain_mask`, and `sift_page_seal`). Returns false on bounds failure.
pub fn cov_page_append(
    page: &mut [u8],
    ent_bytes: &[u8],
    n_entries: usize,
    cov_bytes: &[u8],
    ncov: usize,
    min_xid: u64,
    max_xid: u64,
) -> bool {
    if page.len() < SIFT_RS_BLCKSZ
        || n_entries == 0
        || ent_bytes.len() < n_entries * DIR_ENTRY_SIZE
        || cov_bytes.len() < ncov * COV_ITEM_SIZE
    {
        return false;
    }
    let mut h = DirHdr::decode_le(&page[PAGE_DATA_OFF..]);
    let old_ent_bytes = (h.nentries as usize) * DIR_ENTRY_SIZE;
    let new_ent_bytes = (h.nentries as usize + n_entries) * DIR_ENTRY_SIZE;
    let old_ch_off = PAGE_DATA_OFF + DIR_HDR_SIZE + old_ent_bytes;
    let new_ch_off = PAGE_DATA_OFF + DIR_HDR_SIZE + new_ent_bytes;
    if old_ch_off + COV_HDR_SIZE > page.len() {
        return false;
    }
    let old_ch = CovHdr::decode_le(&page[old_ch_off..]);
    let old_ncov = old_ch.ncov as usize;
    let old_cov_bytes = old_ncov * COV_ITEM_SIZE;
    let total_need =
        (new_ch_off - PAGE_DATA_OFF) + COV_HDR_SIZE + (old_ncov + ncov) * COV_ITEM_SIZE;
    if total_need > PAGE_PAYLOAD {
        return false;
    }
    // Shift existing coverage block right to make room for new directory entries.
    page.copy_within(
        old_ch_off..old_ch_off + COV_HDR_SIZE + old_cov_bytes,
        new_ch_off,
    );
    // Copy new directory entries.
    let add_ent_len = n_entries * DIR_ENTRY_SIZE;
    page[old_ch_off..old_ch_off + add_ent_len].copy_from_slice(&ent_bytes[..add_ent_len]);

    let dst_cov_off = new_ch_off + COV_HDR_SIZE;
    let mut all_cov = Vec::with_capacity(old_ncov + ncov);
    read_page_cov_items(page, dst_cov_off, old_ncov, &mut all_cov);
    for i in 0..ncov {
        let off = i * COV_ITEM_SIZE;
        all_cov.push(CdCoverage::decode_le(&cov_bytes[off..off + COV_ITEM_SIZE]));
    }
    let total_cov = cov_sort_merge(&mut all_cov);
    all_cov.truncate(total_cov);
    let crc = write_page_cov_items(page, dst_cov_off, &all_cov);

    h.nentries += n_entries as u32;
    h.total_delta_pages += n_entries as u32;
    if min_xid != 0 {
        if h.min_xid == 0 || min_xid < h.min_xid {
            h.min_xid = min_xid;
        }
        if max_xid > h.max_xid {
            h.max_xid = max_xid;
        }
    }
    h.encode_le(&mut page[PAGE_DATA_OFF..PAGE_DATA_OFF + DIR_HDR_SIZE]);
    let new_ch = CovHdr {
        magic: SIFT_CDCOV_MAGIC,
        ncov: total_cov as u32,
        cov_crc: crc,
        flags: 0,
    };
    new_ch.encode_le(&mut page[new_ch_off..new_ch_off + COV_HDR_SIZE]);
    let used = (dst_cov_off - PAGE_DATA_OFF) + total_cov * COV_ITEM_SIZE;
    page_set_used(page, used);
    true
}

/// Encodes a 16-byte `SiftParCdViewHdr` in little-endian wire order.
pub fn par_cdview_encode_hdr(
    nentries: u32,
    ncov: u32,
    cov_complete: bool,
) -> [u8; PAR_CDVIEW_HDR_SIZE] {
    let mut out = [0u8; PAR_CDVIEW_HDR_SIZE];
    let flags = if cov_complete {
        SIFT_PAR_CDVIEW_COV_COMPLETE
    } else {
        0
    };
    put_u32_at(&mut out, 0, SIFT_PAR_CDVIEW_MAGIC);
    put_u32_at(&mut out, 4, nentries);
    put_u32_at(&mut out, 8, ncov);
    put_u32_at(&mut out, 12, flags);
    out
}

/// Decodes a 16-byte `SiftParCdViewHdr`, returning its relative section offsets
/// or `Err(actual_magic)` on magic mismatch.
pub fn par_cdview_decode_hdr(hdr_bytes: &[u8]) -> Result<ParCdViewLayout, u32> {
    if hdr_bytes.len() < PAR_CDVIEW_HDR_SIZE {
        return Err(0);
    }
    let magic = u32_at(hdr_bytes, 0);
    if magic != SIFT_PAR_CDVIEW_MAGIC {
        return Err(magic);
    }
    let nentries = u32_at(hdr_bytes, 4);
    let ncov = u32_at(hdr_bytes, 8);
    let flags = u32_at(hdr_bytes, 12);
    let entries_off = PAR_CDVIEW_HDR_SIZE;
    let cov_off = entries_off + (nentries as usize) * DIR_ENTRY_SIZE;
    Ok(ParCdViewLayout {
        nentries,
        ncov,
        cov_complete: (flags & SIFT_PAR_CDVIEW_COV_COMPLETE) != 0,
        entries_off,
        cov_off,
    })
}
