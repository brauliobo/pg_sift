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
use sift_page::{ByteSource, Extent, PageAt, PageId, PageSource, PinnedPage, StreamReader};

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

/// The header of a part as stored, before any check of its content.
pub(crate) struct HeaderBytes {
    pub bytes: Vec<u8>,
    pub part_id: u32,
    pub slot: Option<u8>,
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
    pub hdr: SiftPartHeaderData,
    pub header_blk: u32,
    pub pack_slot: Option<u8>,
    sections: Vec<SiftSecDirEntry>,
    payload: Vec<u8>,
    codecs: &'s C,
    body: Body<'s, S>,
}

/// Runs `read` on one share-locked page and lets the source name its errors once unlocked.
pub(crate) fn on_page<S: PageSource, T>(
    source: &S,
    blk: u32,
    kind: SiftPageType,
    part_gen: u64,
    part_id: u32,
    read: impl FnOnce(PageReader<'_>) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let at = PageAt::main(blk);
    let pinned = source.pin(at)?;
    let found = {
        let page = pinned.read()?;
        PageReader::open(&page).and_then(read)
    };
    let id = PageId::new(kind as u16, part_gen).in_part(part_id);
    found.map_err(|found| source.refuse(Some(at), id, found))
}

impl<'s, S: PageSource, C: Codecs> Part<'s, S, C> {
    /// Opens the part whose header is on `header_blk`, alone or packed with others.
    pub fn open(source: &'s S, codecs: &'s C, header_blk: u32, part_gen: u64, part_id: u32) -> Result<Self, SiftError> {
        let stored = on_page(source, header_blk, SiftPageType::PartHdr, part_gen, part_id, |pr| {
            if pr.page_type() == Some(SiftPageType::PackedPart) {
                return packed_header(&pr, header_blk, part_gen, part_id);
            }
            pr.expect(SiftPageType::PartHdr, part_gen, SIFT_PART_ID_ANY)?;
            pr.verify_sum()?;
            let part_id = if part_id == SIFT_PART_ID_ANY { pr.opaque().part_id } else { part_id };
            Ok(HeaderBytes { bytes: pr.payload().to_vec(), part_id, slot: None })
        })?;
        let header = parse_header(&stored, header_blk, part_gen)?;
        let mut part = Self {
            hdr: header.hdr,
            header_blk,
            pack_slot: stored.slot,
            sections: header.sections,
            payload: stored.bytes,
            codecs,
            body: Body::Inline,
        };
        if !part.is_inline() {
            part.body = part.open_body(source, header.extents)?;
        }
        Ok(part)
    }

    fn open_body(&self, source: &'s S, mut extents: Vec<Extent>) -> Result<Body<'s, S>, SiftError> {
        let h = &self.hdr;
        let missing = h.total_extents as usize - extents.len();
        if missing > 0 {
            extents.extend(read_extlist(source, h.extlist_blk, h.part_gen, h.part_id, missing)?);
        }
        let id = PageId::new(SiftPageType::Data as u16, h.part_gen).in_part(h.part_id);
        let mut stream = StreamReader::open(source, extents, id)?;
        if h.fmt21_flags & SIFT_PART_F21_WIDE != 0 {
            let wide = WidePart::open(self.wide_meta()?, &mut stream)?;
            return Ok(Body::Wide(Box::new(wide), stream));
        }
        if stream.len() < h.stream_bytes {
            return Err(corrupt(format!(
                "part {} extents hold {} pages, stream needs {} bytes",
                h.part_gen,
                stream.extents().pages(),
                h.stream_bytes
            )));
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
        &self.sections
    }

    pub fn section(&self, tag: u16) -> Option<&SiftSecDirEntry> {
        let at = self.sections.binary_search_by_key(&tag, |e| e.tag).ok()?;
        Some(&self.sections[at])
    }

    /// Whether the header page holds the whole part.
    pub const fn is_inline(&self) -> bool {
        self.hdr.flags & SIFT_PART_FLAG_INLINE_STREAM != 0
    }

    fn inline_bytes(&self, off: u64, len: usize) -> Result<&[u8], SiftError> {
        let bytes = usize::try_from(off).ok().and_then(|off| self.payload.get(off..)?.get(..len));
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
                sec.tag, self.hdr.part_gen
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
        for i in 0..self.sections.len() {
            self.read_section(self.sections[i].tag)?;
        }
        Ok(())
    }
}

impl<S: PageSource, C: Codecs> ByteSource for Part<'_, S, C> {
    fn len(&self) -> u64 {
        if self.is_inline() { self.payload.len() as u64 } else { self.hdr.stream_bytes }
    }

    fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        if !range_within(off, dst.len() as u64, self.len()) {
            return Err(corrupt(format!(
                "part {} stream read [{off}, +{}) past {} bytes",
                self.hdr.part_gen,
                dst.len(),
                self.len()
            )));
        }
        match &mut self.body {
            Body::Inline => self.payload.as_slice().read(off, dst),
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

struct Header {
    hdr: SiftPartHeaderData,
    sections: Vec<SiftSecDirEntry>,
    extents: Vec<Extent>,
}

fn parse_header(stored: &HeaderBytes, header_blk: u32, part_gen: u64) -> Result<Header, SiftError> {
    let (payload, part_id) = (stored.bytes.as_slice(), stored.part_id);
    if payload.len() < SiftPartHeaderData::WIRE_SIZE {
        return Err(corrupt(format!("block {header_blk}: part header is truncated")));
    }
    let h = SiftPartHeaderData::decode(payload)?;
    if h.magic != SIFT_PARTHDR_MAGIC {
        return Err(corrupt(format!("block {header_blk}: part header has wrong magic 0x{:08x}", h.magic)));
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
    let inline_ext_bytes = u64::from(h.ninline_extents) * (EXTENT_SIZE as u64);
    let has_extlist = h.total_extents > h.ninline_extents;
    let inline_stream = (h.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0;
    let is_wide = (h.fmt21_flags & SIFT_PART_F21_WIDE) != 0;

    if h.part_gen != part_gen
        || (part_id != SIFT_PART_ID_ANY && h.part_id != part_id)
        || h.secdir_off as usize != SiftPartHeaderData::WIRE_SIZE
        || u64::from(h.extents_off) != u64::from(h.secdir_off) + secdir_bytes
        || h.ninline_extents > h.total_extents
        || u64::from(h.extents_off) + inline_ext_bytes > used
        || !range_within(u64::from(h.inline_meta_off), u64::from(h.inline_meta_len), used)
        || has_extlist != (h.extlist_blk != INVALID_BLOCK_NUMBER)
        || (is_wide && h.total_extents == 0)
        || (inline_stream && (h.total_extents != 0 || h.stream_bytes != 0))
    {
        return Err(corrupt(format!("block {header_blk}: part {part_gen} header is inconsistent")));
    }

    let mut secdir: Vec<SiftSecDirEntry> = Vec::with_capacity(usize::from(h.nsec));
    for i in 0..usize::from(h.nsec) {
        let off = h.secdir_off as usize + i * SiftSecDirEntry::WIRE_SIZE;
        let s = SiftSecDirEntry::decode(&payload[off..off + SiftSecDirEntry::WIRE_SIZE])?;
        if i > 0 && s.tag <= secdir[i - 1].tag {
            return Err(corrupt(format!("part {part_gen} sections not in strict tag order at 0x{:04x}", s.tag)));
        }
        if (s.flags & !SIFT_SEC_FLAG_KNOWN_MASK) != 0 {
            return Err(unsupported(
                format!("part {part_gen} section 0x{:04x} uses unknown flags 0x{:x}", s.tag, s.flags),
                "Install the pg_sift release that wrote the index.",
            ));
        }
        if !section_known(s.tag) && (s.flags & SIFT_SEC_FLAG_REQUIRED) != 0 {
            return Err(unsupported(
                format!("part {part_gen} has unknown required section 0x{:04x}", s.tag),
                "Install the pg_sift release that wrote the index.",
            ));
        }
        if !section_flags_allowed(s.tag, s.flags)
            || ((s.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 && (h.fmt21_flags & SIFT_PART_F21_SEC_COMP) == 0)
            || ((s.flags & SIFT_SEC_FLAG_BLOCKED) != 0 && (h.fmt21_flags & SIFT_PART_F24_BLOCKED_SEC) == 0)
        {
            return Err(corrupt(format!("section 0x{:04x} has invalid flags 0x{:x}", s.tag, s.flags)));
        }
        let inl = (s.flags & SIFT_SEC_FLAG_INLINE) != 0;
        if inl {
            if s.off < u64::from(h.inline_meta_off)
                || !range_within(s.off - u64::from(h.inline_meta_off), s.len, u64::from(h.inline_meta_len))
            {
                return Err(corrupt(format!("inline section 0x{:04x} lies outside inline metadata", s.tag)));
            }
        } else if inline_stream || (s.off % 8) != 0 || !range_within(s.off, s.len, h.stream_bytes) {
            return Err(corrupt(format!("stream section 0x{:04x} lies outside stream bytes", s.tag)));
        }
        secdir.push(s);
    }

    if stored.slot.is_some() && !inline_stream {
        return Err(corrupt(format!("block {header_blk}: a packed part keeps bytes outside its page")));
    }
    let at = h.extents_off as usize;
    let extents = extents_at(&payload[at..at + inline_ext_bytes as usize]).collect();
    Ok(Header { hdr: h, sections: secdir, extents })
}
