//! Format 2.0 to 2.5 parts (`PHD2`): a header page with a section directory, and a stream of
//! data pages for the sections that do not fit it.

mod write;

pub use write::write_part;

use sift_f2_wire::page::{PageReader, SIFT_PART_ID_ANY, SiftPageType, crc32c};
use sift_f2_wire::tags::{
    SIFT_PART_F21_KNOWN_MASK, SIFT_PART_F21_SEC_COMP, SIFT_PART_F21_WIDE, SIFT_PART_F24_BLOCKED_SEC,
    SIFT_PART_FLAG_INLINE_STREAM, SIFT_PARTHDR_MAGIC, SIFT_PARTHDR_VERSION_2_0, SIFT_PARTHDR_VERSION_2_4,
    SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_KNOWN_MASK,
    SIFT_SEC_FLAG_NO_CRC, SIFT_SEC_FLAG_REQUIRED, SiftPartHeaderData, SiftSecDirEntry, SiftSectionTag,
    section_flags_allowed, section_known,
};
use sift_host::SiftError;
use sift_page::{ByteSource, Extent, PageAt, PageId, PageSource, PinnedPage, SIFT_PAGE_PAYLOAD, StreamReader};

use crate::extlist::{EXTENT_SIZE, extents_at, read_extlist};
use crate::packed::packed_header;
use crate::sec_comp::{SecBlockDir, decompress_section_whole};
use crate::wide::{SiftWideMeta, WidePart};
use crate::{Codecs, INVALID_BLOCK_NUMBER, corrupt, range_within, unsupported};

/// One section input provided to [`write_part`].
#[derive(Clone, Debug)]
pub struct SecInput {
    pub tag: u16,
    pub flags: u16,
    pub data: Vec<u8>,
    pub inline_in_header: bool,
}

impl SecInput {
    pub fn new(tag: SiftSectionTag, data: Vec<u8>) -> Self {
        Self { tag: tag as u16, flags: 0, data, inline_in_header: false }
    }
}

/// Parameters controlling [`write_part`].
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
            compress_sections: false,
            force_blocked_sections: false,
        }
    }
}

/// Summary returned by [`write_part`].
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
}

/// Scatter-gather byte range request into a part stream (`SiftByteRange`).
pub use sift_abi::ffi::CByteRange as ByteRange;

/// Where a part is stored.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PartAt {
    pub block: u32,
    pub generation: u64,
    pub part_id: u32,
    /// The slot of its packed page, when it is known.
    pub slot: Option<u8>,
}

impl PartAt {
    pub const fn new(block: u32, generation: u64, part_id: u32) -> Self {
        Self { block, generation, part_id, slot: None }
    }
}

/// The header of a part, checked, with the bytes and the extents it names.
#[derive(Debug)]
pub struct PartHeader {
    pub hdr: SiftPartHeaderData,
    pub block: u32,
    pub pack_slot: Option<u8>,
    pub sections: Vec<SiftSecDirEntry>,
    /// The bytes the header page holds for the part. Offsets in the header count from here.
    pub payload: Vec<u8>,
    pub extents: Vec<Extent>,
    pub extlist_pages: Vec<u32>,
}

#[derive(Debug)]
enum Body<'s, S: PageSource> {
    Inline,
    Stream(StreamReader<&'s S>),
    Wide(Box<WidePart>, StreamReader<&'s S>),
}

/// An open part. It borrows the pages of its relation and keeps the ones it read last pinned.
#[derive(Debug)]
pub struct Part<'s, S: PageSource, C> {
    header: PartHeader,
    codecs: &'s C,
    body: Body<'s, S>,
}

/// Runs `read` on one share-locked page and lets the source name its errors once unlocked.
pub(crate) fn on_page<S: PageSource, T>(
    source: &S,
    blk: u32,
    id: PageId,
    read: impl FnOnce(PageReader<'_>) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let at = PageAt::main(blk);
    let pinned = source.pin(at)?;
    let found = {
        let page = pinned.read()?;
        match PageReader::open(&page) {
            Ok(page) => read(page),
            Err(_) => Err(corrupt(format!("Block {blk} has an invalid page layout."))),
        }
    };
    found.map_err(|found| source.refuse(Some(at), id, found))
}

pub(crate) fn page_of(kind: SiftPageType, at: PartAt) -> PageId {
    PageId::new(kind as u16, at.generation).in_part(at.part_id)
}

pub(crate) fn expect_page(page: &PageReader<'_>, blk: u32, kind: SiftPageType, id: PageId) -> Result<(), SiftError> {
    page.check_header(kind, id.generation, id.part).map_err(|_| {
        let found = page.opaque();
        corrupt(format!(
            "Block {blk}: expected page type {} of partition {}, found type {} of partition {} generation {}.",
            id.kind, id.part, found.page_type, found.part_id, found.generation
        ))
    })
}

impl PartHeader {
    /// Reads the header of a part that has a page of its own or a slot of a packed page.
    pub fn open<S: PageSource>(source: &S, at: PartAt) -> Result<Self, SiftError> {
        let id = page_of(SiftPageType::PartHdr, at);
        let (payload, part_id, slot) = on_page(source, at.block, id, |page| {
            if page.page_type() == Some(SiftPageType::PackedPart) {
                return packed_header(&page, at);
            }
            if at.slot.is_some() {
                let block = at.block;
                return Err(corrupt(format!(
                    "Block {block}: the descriptor names a packed slot, the page is not a packed page."
                )));
            }
            expect_page(&page, at.block, SiftPageType::PartHdr, id.in_part(SIFT_PART_ID_ANY))?;
            if !page.sum_ok() {
                return Err(corrupt(format!("Block {}: the header of the part has the wrong checksum.", at.block)));
            }
            Ok((page.payload().to_vec(), page.opaque().part_id, None))
        })?;
        let part_id = if at.part_id == SIFT_PART_ID_ANY { part_id } else { at.part_id };
        let refuse = |found| source.refuse(Some(PageAt::main(at.block)), id, found);
        let mut header = Self::parse(payload, PartAt { part_id, slot, ..at }).map_err(refuse)?;
        let h = &header.hdr;
        if h.fmt21_flags & SIFT_PART_F21_WIDE != 0 && h.total_extents == 0 {
            return Err(refuse(inconsistent(at.block)));
        }
        let missing = h.total_extents as usize - header.extents.len();
        if missing > 0 {
            let rest = read_extlist(source, h.extlist_blk, h.part_gen, part_id, missing)?;
            header.extents.extend(rest.extents);
            header.extlist_pages = rest.pages;
        }
        let pages: u64 = header.extents.iter().map(|run| u64::from(run.nblocks)).sum();
        if h.fmt21_flags & SIFT_PART_F21_WIDE == 0 && pages * (SIFT_PAGE_PAYLOAD as u64) < h.stream_bytes {
            return Err(refuse(corrupt(format!(
                "The extents of the part hold {pages} pages, its stream needs {} bytes.",
                h.stream_bytes
            ))));
        }
        Ok(header)
    }

    /// Checks the header of a part whose data an object store keeps.
    pub fn parse_remote(payload: Vec<u8>, at: PartAt) -> Result<Self, SiftError> {
        let header = Self::parse(payload, at)?;
        if header.hdr.total_extents == 0 { Ok(header) } else { Err(inconsistent(at.block)) }
    }

    /// Whether the header page holds the whole part.
    pub const fn is_inline(&self) -> bool {
        self.hdr.flags & SIFT_PART_FLAG_INLINE_STREAM != 0
    }
}

impl<'s, S: PageSource, C: Codecs> Part<'s, S, C> {
    pub fn open(source: &'s S, codecs: &'s C, at: PartAt) -> Result<Self, SiftError> {
        let mut part = Self { header: PartHeader::open(source, at)?, codecs, body: Body::Inline };
        if !part.header.is_inline() {
            part.body = part.open_body(source)?;
        }
        Ok(part)
    }

    pub const fn header(&self) -> &PartHeader {
        &self.header
    }

    fn open_body(&self, source: &'s S) -> Result<Body<'s, S>, SiftError> {
        let h = &self.header.hdr;
        let id = PageId::new(SiftPageType::Data as u16, h.part_gen).in_part(h.part_id);
        let mut stream = StreamReader::open(source, self.header.extents.clone(), id)?;
        if h.fmt21_flags & SIFT_PART_F21_WIDE != 0 {
            let wide = WidePart::open(self.wide_meta()?, &mut stream)?;
            return Ok(Body::Wide(Box::new(wide), stream));
        }
        Ok(Body::Stream(stream))
    }

    fn wide_meta(&self) -> Result<&[u8], SiftError> {
        let sec = self
            .section(SiftSectionTag::SecWideStreams as u16)
            .ok_or_else(|| corrupt("wide part is missing SEC_WIDE_STREAMS"))?;
        if sec.len as usize != SiftWideMeta::WIRE_SIZE || sec.flags & SIFT_SEC_FLAG_INLINE == 0 {
            return Err(corrupt("wide part SEC_WIDE_STREAMS must be inline 80 bytes"));
        }
        self.inline_bytes(sec.off, SiftWideMeta::WIRE_SIZE)
    }

    pub fn sections(&self) -> &[SiftSecDirEntry] {
        &self.header.sections
    }

    pub fn section(&self, tag: u16) -> Option<&SiftSecDirEntry> {
        let at = self.header.sections.binary_search_by_key(&tag, |e| e.tag).ok()?;
        Some(&self.header.sections[at])
    }

    fn inline_bytes(&self, off: u64, len: usize) -> Result<&[u8], SiftError> {
        let bytes = usize::try_from(off).ok().and_then(|off| self.header.payload.get(off..)?.get(..len));
        bytes.ok_or_else(|| corrupt("inline section slice out of header payload"))
    }

    /// Reads bytes of a section as stored, which can be compressed.
    pub fn read_stored(&mut self, sec: &SiftSecDirEntry, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        if !range_within(off, dst.len() as u64, sec.len) {
            return Err(corrupt(format!(
                "section 0x{:04x} raw read [{off}, +{}) exceeds {} bytes",
                sec.tag,
                dst.len(),
                sec.len
            )));
        }
        if sec.flags & SIFT_SEC_FLAG_INLINE == 0 {
            return self.read(sec.off + off, dst);
        }
        dst.copy_from_slice(self.inline_bytes(sec.off + off, dst.len())?);
        Ok(())
    }

    /// Opens the directory of a section that is stored in compressed blocks.
    pub fn open_blocks(&mut self, sec: &SiftSecDirEntry) -> Result<SecBlockDir, SiftError> {
        SecBlockDir::open(sec, |off, dst| self.read_stored(sec, off, dst))
    }

    /// Reads a whole section, checked and decompressed. `None` when the part does not have it.
    pub fn read_section(&mut self, tag: u16) -> Result<Option<Vec<u8>>, SiftError> {
        let Some(&sec) = self.section(tag) else {
            return Ok(None);
        };
        let codecs = self.codecs;
        if sec.flags & SIFT_SEC_FLAG_BLOCKED != 0 {
            let mut dir = self.open_blocks(&sec)?;
            let data = dir.decompress_all(codecs, &sec, |off, dst| self.read_stored(&sec, off, dst))?;
            return Ok(Some(data));
        }
        let mut stored = vec![0u8; sec.len as usize];
        self.read_stored(&sec, 0, &mut stored)?;
        if sec.flags & SIFT_SEC_FLAG_NO_CRC == 0 && crc32c(&stored) != sec.crc32c {
            return Err(corrupt(format!(
                "section 0x{:04x} of part {} failed CRC32C check",
                sec.tag, self.header.hdr.part_gen
            )));
        }
        if sec.flags & SIFT_SEC_FLAG_COMPRESSED != 0 {
            return decompress_section_whole(codecs, &sec, &stored).map(Some);
        }
        Ok(Some(stored))
    }

    /// Reads and checks every section, and every block of a wide part.
    pub fn check(&mut self) -> Result<(), SiftError> {
        if let Body::Wide(wide, stream) = &mut self.body {
            wide.check(self.codecs, stream)?;
        }
        for i in 0..self.header.sections.len() {
            self.read_section(self.header.sections[i].tag)?;
        }
        Ok(())
    }
}

impl<S: PageSource, C: Codecs> ByteSource for Part<'_, S, C> {
    fn len(&self) -> u64 {
        if self.header.is_inline() { self.header.payload.len() as u64 } else { self.header.hdr.stream_bytes }
    }

    fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        if !range_within(off, dst.len() as u64, self.len()) {
            return Err(corrupt(format!(
                "part {} stream read [{off}, +{}) past {} bytes",
                self.header.hdr.part_gen,
                dst.len(),
                self.len()
            )));
        }
        match &mut self.body {
            Body::Inline => self.header.payload.as_slice().read(off, dst),
            Body::Stream(stream) => stream.read(off, dst),
            Body::Wide(wide, stream) => wide.read(self.codecs, stream, off, dst),
        }
    }

    fn release(&mut self) {
        if let Body::Stream(stream) | Body::Wide(_, stream) = &mut self.body {
            stream.release();
        }
    }
}

fn inconsistent(block: u32) -> SiftError {
    corrupt(format!("Block {block}: the header of the part is inconsistent."))
}

fn from_newer_release(what: String) -> SiftError {
    unsupported(what, "Install the pg_sift release that wrote the index.")
}

impl PartHeader {
    /// Checks the bytes a header page, a packed slot or an object store keeps for a part.
    /// Extents beyond those in the header are not read.
    pub fn parse(payload: Vec<u8>, at: PartAt) -> Result<Self, SiftError> {
        let (block, generation) = (at.block, at.generation);
        let hdr = SiftPartHeaderData::decode(&payload).ok().filter(|h| h.magic == SIFT_PARTHDR_MAGIC);
        let h = hdr.ok_or_else(|| corrupt(format!("Block {block}: the header of the part has the wrong magic.")))?;
        if !(SIFT_PARTHDR_VERSION_2_0..=SIFT_PARTHDR_VERSION_2_4).contains(&h.version) {
            return Err(unsupported(
                format!(
                    "part {generation} has header version {}, this build reads \
                     {SIFT_PARTHDR_VERSION_2_0}..{SIFT_PARTHDR_VERSION_2_4}",
                    h.version
                ),
                "Upgrade pg_sift, or REINDEX the index with this version.",
            ));
        }
        let unknown = h.fmt21_flags & !SIFT_PART_F21_KNOWN_MASK;
        if unknown != 0 {
            return Err(from_newer_release(format!(
                "part {generation} needs Format 2.1 feature bits 0x{unknown:x} this build does not know"
            )));
        }
        if h.version == SIFT_PARTHDR_VERSION_2_0 && h.fmt21_flags != 0 {
            return Err(corrupt(format!(
                "Block {block}: Format 2.0 part carries non-zero fmt21_flags 0x{:x}.",
                h.fmt21_flags
            )));
        }

        let used = payload.len() as u64;
        let sections_end = u64::from(h.secdir_off) + u64::from(h.nsec) * SiftSecDirEntry::WIRE_SIZE as u64;
        let extents_end = u64::from(h.extents_off) + u64::from(h.ninline_extents) * EXTENT_SIZE as u64;
        let has_extlist = h.total_extents > h.ninline_extents;
        let inline = h.flags & SIFT_PART_FLAG_INLINE_STREAM != 0;
        if h.part_gen != generation
            || h.part_id != at.part_id
            || h.secdir_off as usize != SiftPartHeaderData::WIRE_SIZE
            || u64::from(h.extents_off) != sections_end
            || h.ninline_extents > h.total_extents
            || extents_end > used
            || !range_within(u64::from(h.inline_meta_off), u64::from(h.inline_meta_len), used)
            || has_extlist != (h.extlist_blk != INVALID_BLOCK_NUMBER)
            || (inline && (h.total_extents != 0 || h.stream_bytes != 0))
        {
            return Err(inconsistent(block));
        }
        if let Some(slot) = at.slot.filter(|_| !inline) {
            return Err(corrupt(format!(
                "Block {block}: slot {slot} of the packed page holds a part with a data page."
            )));
        }

        let directory = &payload[h.secdir_off as usize..h.extents_off as usize];
        let entries = directory.chunks_exact(SiftSecDirEntry::WIRE_SIZE).map(SiftSecDirEntry::decode);
        let sections = entries.collect::<Result<Vec<_>, _>>()?;
        if let Some(pair) = sections.windows(2).find(|pair| pair[1].tag <= pair[0].tag) {
            return Err(corrupt(format!(
                "The sections of the part are not in strict tag order at 0x{:04x}.",
                pair[1].tag
            )));
        }
        sections.iter().try_for_each(|sec| check_section(&h, sec))?;
        let extents = extents_at(&payload[h.extents_off as usize..extents_end as usize]).collect();
        Ok(Self { hdr: h, block, pack_slot: at.slot, sections, payload, extents, extlist_pages: Vec::new() })
    }
}

fn check_section(h: &SiftPartHeaderData, s: &SiftSecDirEntry) -> Result<(), SiftError> {
    if s.flags & !SIFT_SEC_FLAG_KNOWN_MASK != 0 {
        return Err(from_newer_release(format!(
            "part {} section 0x{:04x} uses unknown flags 0x{:x}",
            h.part_gen, s.tag, s.flags
        )));
    }
    if !section_known(s.tag) && s.flags & SIFT_SEC_FLAG_REQUIRED != 0 {
        return Err(from_newer_release(format!(
            "part {} has a required section 0x{:04x} this pg_sift does not know",
            h.part_gen, s.tag
        )));
    }
    let needs = |flag, feature| s.flags & flag == 0 || h.fmt21_flags & feature != 0;
    if !section_flags_allowed(s.tag, s.flags)
        || !needs(SIFT_SEC_FLAG_COMPRESSED, SIFT_PART_F21_SEC_COMP)
        || !needs(SIFT_SEC_FLAG_BLOCKED, SIFT_PART_F24_BLOCKED_SEC)
    {
        return Err(corrupt(format!("Section 0x{:04x} has invalid flags 0x{:x}.", s.tag, s.flags)));
    }
    let inside = if s.flags & SIFT_SEC_FLAG_INLINE != 0 {
        let off = s.off.checked_sub(u64::from(h.inline_meta_off));
        off.is_some_and(|off| range_within(off, s.len, u64::from(h.inline_meta_len)))
    } else {
        h.flags & SIFT_PART_FLAG_INLINE_STREAM == 0 && s.off % 8 == 0 && range_within(s.off, s.len, h.stream_bytes)
    };
    if !inside {
        return Err(corrupt(format!("Section 0x{:04x} of the part lies outside its bytes.", s.tag)));
    }
    Ok(())
}
