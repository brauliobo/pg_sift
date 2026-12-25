//! Format 2.0–2.5 Immutable Part Container (`PHD2` v1..v4): writer, reader,
//! section directory, greedy metadata inlining, stream I/O, tail relocation,
//! and full part verifier matching `src/col/f2/part/{format,read}.c`.

mod write;

pub(crate) use write::{build_header_page, layout_sections, write_overflow_extlist};
pub use write::{inline_small_sections, move_part_tail, write_part, write_part_in_memory};

use sift_f2_wire::page::{
    BLCKSZ, PageReader, SIFT_PAGE_PAYLOAD, SIFT_PART_ID_ANY, SiftPageType, crc32c, payload_bytes,
    payload_off, payload_page,
};
use sift_f2_wire::tags::{
    SIFT_PART_F21_KNOWN_MASK, SIFT_PART_F21_SEC_COMP, SIFT_PART_F21_WIDE,
    SIFT_PART_F24_BLOCKED_SEC, SIFT_PART_FLAG_INLINE_STREAM, SIFT_PARTHDR_MAGIC,
    SIFT_PARTHDR_VERSION_2_0, SIFT_PARTHDR_VERSION_2_4, SIFT_SEC_FLAG_BLOCKED,
    SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_KNOWN_MASK, SIFT_SEC_FLAG_NO_CRC,
    SIFT_SEC_FLAG_REQUIRED, SiftPartHeaderData, SiftSecDirEntry, SiftSectionTag,
    section_flags_allowed, section_known,
};
use sift_host::{CommitProof, RelHandle, SiftError};

use crate::extlist::{SiftExtent, read_extlist};
use crate::packed::open_packed_slot_from_page;
use crate::sec_comp::{
    SIFT_SEC_DECOMP_MAX, SecBlockDir, SiftSecCompression, check_blocked_section,
    decompress_section_whole, validate_blocked_hdr,
};
use crate::wide::WidePart;
use crate::{INVALID_BLOCK_NUMBER, PartHost, corrupt, invalid, range_within, unsupported};

/// One section input provided to [`write_part`] or [`write_part_in_memory`].
#[derive(Clone, Debug)]
pub struct SecInput {
    pub tag: u16,
    pub flags: u16,
    pub data: Vec<u8>,
    pub inline_in_header: bool,
}

impl SecInput {
    pub fn new(tag: SiftSectionTag, data: Vec<u8>) -> Self {
        Self {
            tag: tag as u16,
            flags: 0,
            data,
            inline_in_header: false,
        }
    }

    pub fn with_flags(mut self, flags: u16) -> Self {
        self.flags = flags;
        self
    }

    pub fn inline_in_header(mut self, inline: bool) -> Self {
        self.inline_in_header = inline;
        self
    }
}

/// Parameters controlling [`write_part`] / [`write_part_in_memory`].
#[derive(Clone, Debug)]
pub struct PartWriteOpts {
    pub version: u16,
    pub part_id: u32,
    pub part_gen: u64,
    pub level: u16,
    pub ncols: u16,
    pub flags: u32,
    pub nrows: u64,
    pub ngranules: u32,
    pub granule_rows: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub fmt21_flags: u32,
    pub inline_extent_cap: Option<u32>,
    pub max_extent_blocks: u32,
    pub compress_sections: bool,
    pub force_blocked_sections: bool,
}

impl Default for PartWriteOpts {
    fn default() -> Self {
        Self {
            version: SIFT_PARTHDR_VERSION_2_4,
            part_id: 0,
            part_gen: 1,
            level: 1,
            ncols: 1,
            flags: 0,
            nrows: 0,
            ngranules: 0,
            granule_rows: 8192,
            min_xid: 0,
            max_xid: 0,
            fmt21_flags: 0,
            inline_extent_cap: None,
            max_extent_blocks: 1024,
            compress_sections: false,
            force_blocked_sections: false,
        }
    }
}

/// Summary returned by [`write_part`] or [`crate::wide::write_wide_part`].
#[derive(Debug)]
pub struct PartWriteResult {
    pub header_blk: u32,
    pub hdr_version: u16,
    pub fmt21_flags: u32,
    pub req_compat: u64,
    pub inline_stream: bool,
    pub total_extents: u32,
    pub extlist_pages: u32,
    pub data_pages: u64,
    pub nbytes: u64,
    pub last_lsn: u64,
    pub commit_proof: Option<CommitProof>,
}

/// Scatter-gather byte range request into a part stream (`SiftByteRange`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ByteRange {
    pub off: u64,
    pub len: u32,
    pub dst_off: u32,
}

/// Result of [`move_part_tail`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PartMoveResult {
    pub header_blk: u32,
    pub made: Vec<SiftExtent>,
    pub freed: Vec<SiftExtent>,
}

/// Opened immutable Format 2.0–2.5 part (`SiftPart`).
#[derive(Clone, Debug)]
pub struct Part {
    pub hdr: SiftPartHeaderData,
    pub header_blk: u32,
    pub secdir: Vec<SiftSecDirEntry>,
    pub extents: Vec<SiftExtent>,
    pub pagestart: Vec<u64>,
    pub extlist_pages: Vec<u32>,
    pub inline_payload: Vec<u8>,
    pub is_packed: bool,
    pub pack_slot: u8,
    pub wide: Option<WidePart>,
}

impl Part {
    /// Binary-searches the sorted section directory for `tag`.
    pub fn section(&self, tag: u16) -> Option<&SiftSecDirEntry> {
        self.secdir
            .binary_search_by_key(&tag, |e| e.tag)
            .ok()
            .map(|idx| &self.secdir[idx])
    }

    /// Looks up a typed [`SiftSectionTag`].
    #[inline]
    pub fn section_tag(&self, tag: SiftSectionTag) -> Option<&SiftSecDirEntry> {
        self.section(tag as u16)
    }

    #[inline]
    pub const fn is_inline_stream(&self) -> bool {
        (self.hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0
    }

    #[inline]
    pub const fn is_wide(&self) -> bool {
        self.wide.is_some()
    }

    /// Maps logical stream page index `page` to its physical block number.
    pub fn page_block(&self, page: u64) -> Result<u32, SiftError> {
        if self.extents.is_empty() {
            return Err(corrupt(format!(
                "part {} has zero extents (page {page})",
                self.hdr.part_gen
            )));
        }
        let idx = self
            .pagestart
            .partition_point(|&start| start <= page)
            .saturating_sub(1);
        let rel = page - self.pagestart[idx];
        let ext = self.extents[idx];
        if rel >= u64::from(ext.nblocks) {
            return Err(corrupt(format!(
                "part {} page {page} exceeds extent coverage",
                self.hdr.part_gen
            )));
        }
        Ok(ext.start + rel as u32)
    }

    /// Reads raw physical bytes from this part's `SIFT_PT_DATA` extents.
    pub fn read_phys_bytes<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        mut phys_off: u64,
        dst: &mut [u8],
    ) -> Result<(), SiftError> {
        let mut rem = dst.len();
        let mut out_pos = 0usize;
        let mut raw = [0u8; BLCKSZ];
        while rem > 0 {
            let page_idx = payload_page(phys_off);
            let in_page = payload_off(phys_off);
            let take = rem.min(SIFT_PAGE_PAYLOAD - in_page);
            let blk = self.page_block(page_idx)?;
            host.read_page(rel, blk, &mut raw)?;
            let pr = PageReader::open(&raw)?;
            pr.expect(SiftPageType::Data, self.hdr.part_gen, self.hdr.part_id)?;
            let data = pr.payload_capacity();
            dst[out_pos..out_pos + take].copy_from_slice(&data[in_page..in_page + take]);
            out_pos += take;
            phys_off += take as u64;
            rem -= take;
        }
        Ok(())
    }

    /// Reads logical bytes `[off, off + dst.len())` from the part stream.
    pub fn read_bytes<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        off: u64,
        dst: &mut [u8],
    ) -> Result<(), SiftError> {
        let limit = if self.is_inline_stream() {
            self.inline_payload.len() as u64
        } else {
            self.hdr.stream_bytes
        };
        if !range_within(off, dst.len() as u64, limit) {
            return Err(corrupt(format!(
                "part {} stream read [{off}, +{}) past {limit} bytes",
                self.hdr.part_gen,
                dst.len()
            )));
        }
        if dst.is_empty() {
            return Ok(());
        }
        if let Some(wp) = &self.wide {
            return wp.read_bytes(host, rel, self, off, dst);
        }
        if self.is_inline_stream() {
            let start = off as usize;
            dst.copy_from_slice(&self.inline_payload[start..start + dst.len()]);
            return Ok(());
        }
        self.read_phys_bytes(host, rel, off, dst)
    }

    /// Reads multiple logical ranges into `dst_base`, deduplicating physical page reads.
    pub fn read_ranges<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        ranges: &[ByteRange],
        dst_base: &mut [u8],
    ) -> Result<(), SiftError> {
        if ranges.is_empty() {
            return Ok(());
        }
        let limit = if self.is_inline_stream() {
            self.inline_payload.len() as u64
        } else {
            self.hdr.stream_bytes
        };
        for r in ranges {
            if !range_within(r.off, u64::from(r.len), limit) {
                return Err(corrupt("part read_ranges out of stream bounds"));
            }
            let end = (r.dst_off as usize)
                .checked_add(r.len as usize)
                .ok_or_else(|| invalid("read_ranges dst overflow"))?;
            if end > dst_base.len() {
                return Err(invalid("read_ranges dst buffer too small"));
            }
        }
        if let Some(wp) = &self.wide {
            return wp.read_ranges(host, rel, self, ranges, dst_base);
        }
        if self.is_inline_stream() {
            for r in ranges {
                let d0 = r.dst_off as usize;
                self.read_bytes(host, rel, r.off, &mut dst_base[d0..d0 + r.len as usize])?;
            }
            return Ok(());
        }

        let mut sorted = ranges.to_vec();
        sorted.sort_by_key(|r| r.off);
        let mut cached_blk = INVALID_BLOCK_NUMBER;
        let mut raw = [0u8; BLCKSZ];
        for r in sorted {
            let mut off = r.off;
            let mut rem = r.len as usize;
            let mut done = 0usize;
            while rem > 0 {
                let page_idx = payload_page(off);
                let in_page = payload_off(off);
                let take = rem.min(SIFT_PAGE_PAYLOAD - in_page);
                let blk = self.page_block(page_idx)?;
                if blk != cached_blk {
                    host.read_page(rel, blk, &mut raw)?;
                    let pr = PageReader::open(&raw)?;
                    pr.expect(SiftPageType::Data, self.hdr.part_gen, self.hdr.part_id)?;
                    cached_blk = blk;
                }
                let pr = PageReader::open(&raw)?;
                let data = pr.payload_capacity();
                let d0 = r.dst_off as usize + done;
                dst_base[d0..d0 + take].copy_from_slice(&data[in_page..in_page + take]);
                off += take as u64;
                rem -= take;
                done += take;
            }
        }
        Ok(())
    }

    /// Reads raw (stored, possibly compressed) bytes of section `sec`.
    pub fn read_section_raw<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        sec: &SiftSecDirEntry,
        off: u64,
        dst: &mut [u8],
    ) -> Result<(), SiftError> {
        if !range_within(off, dst.len() as u64, sec.len) {
            return Err(corrupt(format!(
                "section 0x{:04x} raw read [{off}, +{}) exceeds {} bytes",
                sec.tag,
                dst.len(),
                sec.len
            )));
        }
        if dst.is_empty() {
            return Ok(());
        }
        if (sec.flags & SIFT_SEC_FLAG_INLINE) != 0 {
            let start = (sec.off + off) as usize;
            let end = start + dst.len();
            let slice = self
                .inline_payload
                .get(start..end)
                .ok_or_else(|| corrupt("inline section slice out of header payload"))?;
            dst.copy_from_slice(slice);
            Ok(())
        } else {
            self.read_bytes(host, rel, sec.off + off, dst)
        }
    }

    /// Returns logical (uncompressed) byte length of `sec`.
    pub fn section_length<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        sec: &SiftSecDirEntry,
    ) -> Result<u64, SiftError> {
        if (sec.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
            let mut hbuf = [0u8; sift_f2_wire::tags::SiftSecBlockHdr::WIRE_SIZE];
            self.read_section_raw(host, rel, sec, 0, &mut hbuf)?;
            let hdr = sift_f2_wire::tags::SiftSecBlockHdr::decode(&hbuf)?;
            validate_blocked_hdr(sec, &hdr)?;
            return Ok(hdr.raw_len);
        }
        if (sec.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
            let mut hbuf = [0u8; SiftSecCompression::WIRE_SIZE];
            self.read_section_raw(host, rel, sec, 0, &mut hbuf)?;
            let hdr = SiftSecCompression::decode(&hbuf)?;
            if hdr.raw_len > SIFT_SEC_DECOMP_MAX || hdr.raw_len <= sec.len {
                return Err(corrupt("invalid compressed section raw_len"));
            }
            return Ok(hdr.raw_len);
        }
        Ok(sec.len)
    }

    /// Opens an `SFBS` blocked section directory for random-access slice reads.
    pub fn open_blocked_dir<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        sec: &SiftSecDirEntry,
    ) -> Result<SecBlockDir, SiftError> {
        SecBlockDir::open(sec, |off, dst| {
            self.read_section_raw(host, rel, sec, off, dst)
        })
    }

    /// Reads, CRC-verifies, and transparently decompresses an entire section.
    pub fn read_section<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        tag: u16,
    ) -> Result<Option<Vec<u8>>, SiftError> {
        let Some(&sec) = self.section(tag) else {
            return Ok(None);
        };
        if (sec.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
            let mut dir = self.open_blocked_dir(host, rel, &sec)?;
            let data = dir.decompress_all(host, &sec, |off, dst| {
                self.read_section_raw(host, rel, &sec, off, dst)
            })?;
            return Ok(Some(data));
        }
        let mut stored = vec![0u8; sec.len as usize];
        self.read_section_raw(host, rel, &sec, 0, &mut stored)?;
        if (sec.flags & SIFT_SEC_FLAG_NO_CRC) == 0 && crc32c(&stored) != sec.crc32c {
            return Err(corrupt(format!(
                "section 0x{:04x} of part {} failed CRC32C check",
                sec.tag, self.hdr.part_gen
            )));
        }
        if (sec.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
            let raw = decompress_section_whole(host, &sec, &stored)?;
            return Ok(Some(raw));
        }
        Ok(Some(stored))
    }

    /// Reads a logical slice `[off, off + dst.len())` from section `sec`.
    /// For `SFBS` blocked sections, decompresses ONLY the overlapping 64 KiB blocks.
    pub fn read_section_bytes<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        sec: &SiftSecDirEntry,
        off: u64,
        dst: &mut [u8],
    ) -> Result<(), SiftError> {
        if (sec.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
            let mut dir = self.open_blocked_dir(host, rel, sec)?;
            return dir.read_slice(host, sec, off, dst, |raw_off, buf| {
                self.read_section_raw(host, rel, sec, raw_off, buf)
            });
        }
        if (sec.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
            let full = self
                .read_section(host, rel, sec.tag)?
                .ok_or_else(|| corrupt("compressed section vanished"))?;
            let start = off as usize;
            let end = start
                .checked_add(dst.len())
                .ok_or_else(|| corrupt("section slice overflow"))?;
            let slice = full
                .get(start..end)
                .ok_or_else(|| corrupt("section slice past decoded end"))?;
            dst.copy_from_slice(slice);
            return Ok(());
        }
        self.read_section_raw(host, rel, sec, off, dst)
    }

    /// Returns all physical extents owned by this part (header, extlist pages,
    /// and data extents). Returns empty for packed parts.
    pub fn owned_blocks(&self) -> Vec<SiftExtent> {
        if self.is_packed || self.header_blk == INVALID_BLOCK_NUMBER {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(1 + self.extlist_pages.len() + self.extents.len());
        out.push(SiftExtent::new(self.header_blk, 1));
        for &blk in &self.extlist_pages {
            out.push(SiftExtent::new(blk, 1));
        }
        out.extend_from_slice(&self.extents);
        out
    }
}

pub(crate) fn parse_part_payload<H: PartHost>(
    host: &H,
    rel: RelHandle,
    payload: Vec<u8>,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
    is_packed: bool,
) -> Result<Part, SiftError> {
    if payload.len() < SiftPartHeaderData::WIRE_SIZE {
        return Err(corrupt(format!(
            "block {header_blk}: part header is truncated"
        )));
    }
    let h = SiftPartHeaderData::decode(&payload)?;
    if h.magic != SIFT_PARTHDR_MAGIC {
        return Err(corrupt(format!(
            "block {header_blk}: part header has wrong magic 0x{:08x}",
            h.magic
        )));
    }
    if h.version < SIFT_PARTHDR_VERSION_2_0 || h.version > SIFT_PARTHDR_VERSION_2_4 {
        return Err(unsupported(
            format!("part {part_gen} has header version {}", h.version),
            "Upgrade pg_sift or REINDEX the relation.",
        ));
    }
    if (h.fmt21_flags & !SIFT_PART_F21_KNOWN_MASK) != 0 {
        return Err(unsupported(
            format!(
                "part {part_gen} uses unknown Format 2.1 feature bits 0x{:x}",
                h.fmt21_flags & !SIFT_PART_F21_KNOWN_MASK
            ),
            "Install the pg_sift release that wrote the index.",
        ));
    }
    if h.version == SIFT_PARTHDR_VERSION_2_0 && h.fmt21_flags != 0 {
        return Err(corrupt(format!(
            "block {header_blk}: Format 2.0 part carries non-zero fmt21_flags 0x{:x}",
            h.fmt21_flags
        )));
    }

    let used = payload.len() as u64;
    let secdir_bytes = u64::from(h.nsec) * (SiftSecDirEntry::WIRE_SIZE as u64);
    let inline_ext_bytes = u64::from(h.ninline_extents) * (SiftExtent::WIRE_SIZE as u64);
    let has_extlist = h.total_extents > h.ninline_extents;
    let inline_stream = (h.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0;
    let is_wide = (h.fmt21_flags & SIFT_PART_F21_WIDE) != 0;

    if h.part_gen != part_gen
        || (part_id != SIFT_PART_ID_ANY && h.part_id != part_id)
        || h.secdir_off as usize != SiftPartHeaderData::WIRE_SIZE
        || u64::from(h.extents_off) != u64::from(h.secdir_off) + secdir_bytes
        || h.ninline_extents > h.total_extents
        || u64::from(h.extents_off) + inline_ext_bytes > used
        || !range_within(
            u64::from(h.inline_meta_off),
            u64::from(h.inline_meta_len),
            used,
        )
        || has_extlist != (h.extlist_blk != INVALID_BLOCK_NUMBER)
        || (is_wide && h.total_extents == 0)
        || (inline_stream && (h.total_extents != 0 || h.stream_bytes != 0))
    {
        return Err(corrupt(format!(
            "block {header_blk}: part {part_gen} header is inconsistent"
        )));
    }

    let mut secdir: Vec<SiftSecDirEntry> = Vec::with_capacity(usize::from(h.nsec));
    for i in 0..usize::from(h.nsec) {
        let off = h.secdir_off as usize + i * SiftSecDirEntry::WIRE_SIZE;
        let s = SiftSecDirEntry::decode(&payload[off..off + SiftSecDirEntry::WIRE_SIZE])?;
        if i > 0 && s.tag <= secdir[i - 1].tag {
            return Err(corrupt(format!(
                "part {part_gen} sections not in strict tag order at 0x{:04x}",
                s.tag
            )));
        }
        if (s.flags & !SIFT_SEC_FLAG_KNOWN_MASK) != 0 {
            return Err(unsupported(
                format!(
                    "part {part_gen} section 0x{:04x} uses unknown flags 0x{:x}",
                    s.tag, s.flags
                ),
                "Install the pg_sift release that wrote the index.",
            ));
        }
        if !section_known(s.tag) && (s.flags & SIFT_SEC_FLAG_REQUIRED) != 0 {
            return Err(unsupported(
                format!(
                    "part {part_gen} has unknown required section 0x{:04x}",
                    s.tag
                ),
                "Install the pg_sift release that wrote the index.",
            ));
        }
        if !section_flags_allowed(s.tag, s.flags)
            || ((s.flags & SIFT_SEC_FLAG_COMPRESSED) != 0
                && (h.fmt21_flags & SIFT_PART_F21_SEC_COMP) == 0)
            || ((s.flags & SIFT_SEC_FLAG_BLOCKED) != 0
                && (h.fmt21_flags & SIFT_PART_F24_BLOCKED_SEC) == 0)
        {
            return Err(corrupt(format!(
                "section 0x{:04x} has invalid flags 0x{:x}",
                s.tag, s.flags
            )));
        }
        let inl = (s.flags & SIFT_SEC_FLAG_INLINE) != 0;
        if inl {
            if s.off < u64::from(h.inline_meta_off)
                || !range_within(
                    s.off - u64::from(h.inline_meta_off),
                    s.len,
                    u64::from(h.inline_meta_len),
                )
            {
                return Err(corrupt(format!(
                    "inline section 0x{:04x} lies outside inline metadata",
                    s.tag
                )));
            }
        } else if inline_stream || (s.off % 8) != 0 || !range_within(s.off, s.len, h.stream_bytes) {
            return Err(corrupt(format!(
                "stream section 0x{:04x} lies outside stream bytes",
                s.tag
            )));
        }
        secdir.push(s);
    }

    let mut extents = Vec::with_capacity(h.total_extents as usize);
    for i in 0..(h.ninline_extents as usize) {
        let off = h.extents_off as usize + i * SiftExtent::WIRE_SIZE;
        extents.push(SiftExtent::decode(
            &payload[off..off + SiftExtent::WIRE_SIZE],
        )?);
    }
    let mut extlist_pages = Vec::new();
    if has_extlist {
        let need = (h.total_extents - h.ninline_extents) as usize;
        let (rest, pages) = read_extlist(host, rel, h.extlist_blk, part_gen, h.part_id, need)?;
        extents.extend(rest);
        extlist_pages = pages;
    }

    let mut pagestart = Vec::with_capacity(extents.len());
    let mut pages = 0u64;
    for ext in &extents {
        pagestart.push(pages);
        pages += u64::from(ext.nblocks);
    }

    let mut part = Part {
        hdr: h,
        header_blk,
        secdir,
        extents,
        pagestart,
        extlist_pages,
        inline_payload: payload,
        is_packed,
        pack_slot: 0,
        wide: None,
    };

    if is_wide {
        let wp = WidePart::open(host, rel, &part)?;
        part.wide = Some(wp);
    } else if payload_bytes(pages) < h.stream_bytes {
        return Err(corrupt(format!(
            "part {part_gen} extents hold {pages} pages, stream needs {} bytes",
            h.stream_bytes
        )));
    }
    Ok(part)
}

/// Opens a part from `header_blk` (transparently handles both `SIFT_PT_PARTHDR`
/// and `SIFT_PT_PACKED_PART` pages).
pub fn open_part<H: PartHost>(
    host: &H,
    rel: RelHandle,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
) -> Result<Part, SiftError> {
    open_part_at(host, rel, header_blk, part_gen, part_id, None)
}

/// Opens a part stored in a specific slot of a `SIFT_PT_PACKED_PART` page.
pub fn open_part_packed_slot<H: PartHost>(
    host: &H,
    rel: RelHandle,
    packed_blk: u32,
    part_gen: u64,
    part_id: u32,
    slot_hint: u8,
) -> Result<Part, SiftError> {
    open_part_at(host, rel, packed_blk, part_gen, part_id, Some(slot_hint))
}

fn open_part_at<H: PartHost>(
    host: &H,
    rel: RelHandle,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
    slot_hint: Option<u8>,
) -> Result<Part, SiftError> {
    let mut raw = [0u8; BLCKSZ];
    host.read_page(rel, header_blk, &mut raw)?;
    let pr = PageReader::open(&raw)?;
    if pr.page_type() == Some(SiftPageType::PackedPart) {
        return open_packed_slot_from_page(
            host, rel, &raw, header_blk, part_gen, part_id, slot_hint,
        );
    }
    if slot_hint.is_some() {
        return Err(corrupt(format!(
            "block {header_blk}: expected packed part page for slot hint"
        )));
    }
    pr.expect(SiftPageType::PartHdr, part_gen, SIFT_PART_ID_ANY)?;
    pr.verify_sum()?;
    let actual_part_id = if part_id == SIFT_PART_ID_ANY {
        pr.opaque().part_id
    } else {
        part_id
    };
    parse_part_payload(
        host,
        rel,
        pr.payload().to_vec(),
        header_blk,
        part_gen,
        actual_part_id,
        false,
    )
}

/// Thoroughly verifies an opened part: every section CRC32C, every `SFBS`
/// blocked section, every compressed section inflation, and wide streams if wide.
pub fn verify_part<H: PartHost>(host: &H, rel: RelHandle, part: &Part) -> Result<(), SiftError> {
    if let Some(wp) = &part.wide {
        wp.check(host, rel, part)?;
    }
    for sec in &part.secdir {
        if (sec.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
            check_blocked_section(host, sec, |off, dst| {
                part.read_section_raw(host, rel, sec, off, dst)
            })?;
        } else if (sec.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
            let _ = part.read_section(host, rel, sec.tag)?;
        } else if (sec.flags & SIFT_SEC_FLAG_NO_CRC) == 0 {
            let mut buf = vec![0u8; sec.len as usize];
            part.read_section_raw(host, rel, sec, 0, &mut buf)?;
            if crc32c(&buf) != sec.crc32c {
                return Err(corrupt(format!(
                    "section 0x{:04x} CRC32C mismatch during part verify",
                    sec.tag
                )));
            }
        }
    }
    Ok(())
}
