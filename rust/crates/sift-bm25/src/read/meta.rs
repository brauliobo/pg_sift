use sift_abi::bytes::{u32_at, u64_at};
use sift_abi::engine::CSiftSegEntry;
use sift_host::SiftError;
use sift_host::pg_consts_shared::SIFT_PT_DATA;
use sift_page::{ByteSource, PageAt, PageId, PageSource, SIFT_PAGE_PAYLOAD};

use crate::SIFT_MAX_FIELDS;
use crate::abi_consts::SIFT_ATTR_MAXCOLS;
use crate::seg_abi_consts::{
    SIFT_ATTR_HAS_FIELDDL, SIFT_ATTR_ZONES, SIFT_DOCDIR_WINDOW, SIFT_FIELDDL_MAGIC, SIFT_MAX_BM25_FIELDS,
    SIFT_SEGFMT_ATTR, SIFT_SEGFMT_F21, SIFT_SEGFMT_FIELDDL, SIFT_SEGFMT_RANKBITS,
};
use crate::seg_abi_types::CSiftDocSBRef;
use crate::segment::header::SegmentHeader;

const PT_SEGHEADER: u16 = sift_host::pg_consts::SIFT_PT_SEGHEADER;
const DIR_ENTRY: usize = 16;
const COUNT_TAIL: u64 = 4;
const ATTR_TAIL: u64 = 16;
const FIELD_TAIL: usize = 16 + 16 * SIFT_MAX_BM25_FIELDS;
const FIELD_REF: u64 = 16;
const ATTR_REF: u64 = 16;
const ATTR_ZONE: u64 = 24;

/// What a segment stores about the lengths of its fields.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FieldTotals {
    pub sum_dl: Vec<u64>,
    pub ndocs_nonzero: Vec<u64>,
    pub(super) dir_off: u64,
}

/// Where the stored columns of a segment are.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct AttributeSection {
    pub columns: u32,
    pub zones: bool,
    pub dir_off: u64,
}

/// What never changes once a segment is written: its header and the directory of its documents.
#[derive(Clone, Debug)]
pub struct SegmentMeta {
    pub header: SegmentHeader,
    pub format: u8,
    pub fields: Option<FieldTotals>,
    pub attributes: Option<AttributeSection>,
    pub(super) dir: Vec<CSiftDocSBRef>,
    ranks: Vec<u64>,
    pub(super) recs_end: u64,
    pub(super) dir_off: u64,
}

fn corrupt(detail: &str) -> SiftError {
    SiftError::corrupt_index(detail)
}

impl SegmentMeta {
    pub fn open<S: PageSource + Clone>(source: S, entry: &CSiftSegEntry) -> Result<Self, SiftError> {
        let (at, id) = (PageAt::main(entry.header_blk), PageId::new(PT_SEGHEADER, entry.generation));
        let mut page = [0; SIFT_PAGE_PAYLOAD];
        let used = source.copy_page(at, id, &mut page)?;
        let refuse = |found| source.refuse(None, PageId::new(SIFT_PT_DATA, entry.generation), found);
        let header = SegmentHeader::decode(entry.header_blk, &page[..used]).map_err(refuse)?;
        let mut stream = super::segment::stream_of(source.clone(), &header)?;
        header.check(entry, stream.len()).map_err(refuse)?;
        Self::read(header, entry.format, &mut stream, refuse)
    }

    /// Bytes a meta of a segment with this many superblocks takes, without its header.
    pub const fn memory_for(superblocks: usize) -> usize {
        size_of::<Self>() + superblocks * (size_of::<CSiftDocSBRef>() + size_of::<u64>())
    }

    pub fn memory(&self) -> usize {
        Self::memory_for(self.dir.len())
    }

    /// Documents in the superblocks before the `i`th one.
    pub(super) fn rank(&self, i: usize) -> u64 {
        self.ranks[i]
    }

    pub(super) fn first_at_or_after(&self, sb: u32) -> usize {
        self.dir.partition_point(|entry| entry.sb < sb)
    }

    pub(super) fn record_end(&self, i: usize) -> u64 {
        self.dir.get(i + 1).map_or(self.recs_end, |next| next.off)
    }

    /// Reads and checks the directory at the end of the document section.
    pub fn read<B: ByteSource>(
        header: SegmentHeader,
        format: u8,
        bytes: &mut B,
        refuse: impl Fn(SiftError) -> SiftError,
    ) -> Result<Self, SiftError> {
        let len = header.docmap.len;
        let mut meta = Self {
            header,
            format: format.max(SIFT_SEGFMT_RANKBITS),
            fields: None,
            attributes: None,
            dir: Vec::new(),
            ranks: Vec::new(),
            recs_end: 0,
            dir_off: 0,
        };
        if len < COUNT_TAIL || len > bytes.len() {
            return Err(refuse(corrupt(&crate::damage::SECTIONS.to_string_lossy())));
        }
        let mut raw = [0; COUNT_TAIL as usize];
        bytes.read(len - COUNT_TAIL, &mut raw)?;
        let superblocks = u32::from_le_bytes(raw);
        let covered = u64::from(meta.header.sb_hi.saturating_sub(meta.header.sb_lo)) + 1;
        let dir_len = u64::from(superblocks) * DIR_ENTRY as u64;
        if dir_len + COUNT_TAIL > len || superblocks == 0 || u64::from(superblocks) > covered {
            return Err(refuse(corrupt(&crate::damage::SUPERBLOCK_COUNT.to_string_lossy())));
        }
        if meta.format >= SIFT_SEGFMT_ATTR {
            let mut tail = [0; ATTR_TAIL as usize];
            if len < ATTR_TAIL {
                return Err(refuse(corrupt(&crate::damage::NO_ATTRIBUTE_TRAILER.to_string_lossy())));
            }
            bytes.read(len - ATTR_TAIL, &mut tail)?;
            let field_tail = meta.read_field_tail(bytes, u32_at(&tail, 8)).map_err(&refuse)?;
            meta.place_sections(superblocks, &tail, field_tail).map_err(&refuse)?;
        } else {
            meta.dir_off = len - COUNT_TAIL - dir_len;
            meta.recs_end = meta.dir_off;
        }
        meta.read_directory(bytes, superblocks as usize, refuse)?;
        Ok(meta)
    }

    fn read_field_tail<B: ByteSource>(&self, bytes: &mut B, flags: u32) -> Result<Option<FieldTotals>, SiftError> {
        let by_format = (SIFT_SEGFMT_FIELDDL..SIFT_SEGFMT_F21).contains(&self.format);
        if !by_format && (self.format < SIFT_SEGFMT_F21 || flags & SIFT_ATTR_HAS_FIELDDL == 0) {
            return Ok(None);
        }
        let len = self.header.docmap.len;
        if len < ATTR_TAIL + FIELD_TAIL as u64 {
            return Err(corrupt(&crate::damage::NO_FIELD_TRAILER.to_string_lossy()));
        }
        let mut tail = [0; FIELD_TAIL];
        bytes.read(len - ATTR_TAIL - FIELD_TAIL as u64, &mut tail)?;
        let count = u32_at(&tail, 4) as usize;
        if u32_at(&tail, 0) != SIFT_FIELDDL_MAGIC || count == 0 || count > SIFT_MAX_FIELDS {
            return Err(corrupt(&crate::damage::FIELD_TRAILER.to_string_lossy()));
        }
        let column = |at: usize| (0..count).map(|f| u64_at(&tail, at + 8 * f)).collect();
        Ok(Some(FieldTotals {
            sum_dl: column(16),
            ndocs_nonzero: column(16 + 8 * SIFT_MAX_BM25_FIELDS),
            dir_off: u64_at(&tail, 8),
        }))
    }

    fn place_sections(
        &mut self,
        superblocks: u32,
        tail: &[u8; ATTR_TAIL as usize],
        fields: Option<FieldTotals>,
    ) -> Result<(), SiftError> {
        let (flags, superblocks, len) = (u32_at(tail, 8), u64::from(superblocks), self.header.docmap.len);
        let (columns, zones) = (flags & !(SIFT_ATTR_ZONES | SIFT_ATTR_HAS_FIELDDL), flags & SIFT_ATTR_ZONES != 0);
        if columns as usize > SIFT_ATTR_MAXCOLS || (columns == 0 && self.format < SIFT_SEGFMT_FIELDDL) {
            return Err(corrupt(&crate::damage::ATTRIBUTE_COLUMNS.to_string_lossy()));
        }
        let field_len =
            fields.as_ref().map_or(0, |f| FIELD_TAIL as u64 + superblocks * f.sum_dl.len() as u64 * FIELD_REF);
        let attr_len = superblocks * u64::from(columns) * (ATTR_REF + if zones { ATTR_ZONE } else { 0 });
        let dir_len = superblocks * DIR_ENTRY as u64;
        let trailer = attr_len + dir_len + field_len + ATTR_TAIL;
        if trailer > len {
            return Err(corrupt(&crate::damage::LONG_TRAILER.to_string_lossy()));
        }
        self.dir_off = len - trailer;
        self.recs_end = u64_at(tail, 0);
        if self.recs_end > self.dir_off || self.recs_end & 3 != 0 {
            return Err(corrupt(&crate::damage::RECORDS_END.to_string_lossy()));
        }
        if fields.as_ref().is_some_and(|f| f.dir_off != self.dir_off + dir_len + attr_len) {
            return Err(corrupt(&crate::damage::FIELD_DIRECTORY.to_string_lossy()));
        }
        self.fields = fields;
        self.attributes = (columns > 0).then_some(AttributeSection { columns, zones, dir_off: self.dir_off + dir_len });
        Ok(())
    }

    fn read_directory<B: ByteSource>(
        &mut self,
        bytes: &mut B,
        superblocks: usize,
        refuse: impl Fn(SiftError) -> SiftError,
    ) -> Result<(), SiftError> {
        self.dir.reserve_exact(superblocks);
        self.ranks.reserve_exact(superblocks);
        let mut raw = [0; DIR_ENTRY * SIFT_DOCDIR_WINDOW as usize];
        let mut rank = 0u64;
        while self.dir.len() < superblocks {
            let window = &mut raw[..DIR_ENTRY * (superblocks - self.dir.len()).min(SIFT_DOCDIR_WINDOW as usize)];
            bytes.read(self.dir_off + (self.dir.len() * DIR_ENTRY) as u64, window)?;
            for entry in window.chunks_exact(DIR_ENTRY) {
                let entry = CSiftDocSBRef { sb: u32_at(entry, 0), ndocs: u32_at(entry, 4), off: u64_at(entry, 8) };
                if !self.follows(&entry) {
                    return Err(refuse(corrupt("DOCMAP entry is out of order.")));
                }
                self.dir.push(entry);
                self.ranks.push(rank);
                rank += u64::from(entry.ndocs);
            }
        }
        if rank != self.header.ndocs {
            return Err(refuse(corrupt("DOCMAP document count does not match header.")));
        }
        Ok(())
    }

    fn follows(&self, entry: &CSiftDocSBRef) -> bool {
        let after_last = self.dir.last().is_none_or(|last| entry.sb > last.sb && entry.off >= last.off + 8);
        after_last
            && (self.header.sb_lo..=self.header.sb_hi).contains(&entry.sb)
            && entry.off & 3 == 0
            && self.recs_end >= 8
            && entry.off <= self.recs_end - 8
            && entry.ndocs != 0
    }
}
