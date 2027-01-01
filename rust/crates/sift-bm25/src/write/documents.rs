use sift_abi::bytes::{push_u32_le, push_u64_le};
use sift_host::SiftError;
use sift_page::ByteSink;

use super::attributes::{Attributes, copy_refs};
use super::live::RegionEnd;
use super::workspace::{Spool, Workspace, read_all};
use super::{SegmentSpec, SuperblockSize};
use crate::abi_consts::SIFT_MAX_OFFSET;
use crate::bitmap::ContainerType;
use crate::bitmap::chunk::chunk_encode;
use crate::seg_abi_consts::{
    SIFT_ATTR_HAS_FIELDDL, SIFT_DL_CODE_SHIFT, SIFT_FIELDDL_MAGIC, SIFT_MAX_BM25_FIELDS, SIFT_SEGFMT_ATTR,
    SIFT_SEGFMT_F21, SIFT_SEGFMT_FIELDDL, SIFT_SEGFMT_LIVEROWS, SIFT_SEGFMT_PACKED,
};
use crate::segment::batch::DocBatch;
use crate::segment::masks::{OffsetMask, PageMask, pages_of};
use crate::segment::{dl_row_bytes, encode_dl_row};
use crate::{SIFT_MAX_FIELDS, SIFT_SB_SHIFT};

const FIELD_REF: usize = 16;

/// The documents of a segment: which rows exist, and the length of each. Written superblock by superblock.
#[derive(Debug)]
pub(super) struct Documents<S> {
    size: SuperblockSize<SIFT_SB_SHIFT>,
    format: u8,
    block: Superblock,
    last: Option<u64>,
    pub(super) count: u64,
    pub(super) length: u64,
    pub(super) first: u32,
    directory: S,
    superblocks: u32,
    fields: Option<Fields<S>>,
    attributes: Option<Attributes<S>>,
    live: Option<LiveRows<S>>,
}

/// The rows of new documents, for the pages that say which of them live.
#[derive(Debug)]
pub(super) struct LiveRows<S> {
    pub(super) rows: S,
    pub(super) ends: S,
}

/// The lengths of the fields: a column for each, a row of lengths for each page.
#[derive(Debug)]
struct Fields<S> {
    count: u32,
    rows: S,
    directory: S,
    length: [u64; SIFT_MAX_BM25_FIELDS],
    documents: [u64; SIFT_MAX_BM25_FIELDS],
}

/// `lengths` has a place for each row from the first to the last document of a page, 0 for a row without one.
#[derive(Debug, Default)]
pub(super) struct Superblock {
    pub(super) number: u32,
    pub(super) documents: u32,
    pages: PageMask,
    rows: Vec<OffsetMask>,
    starts: Vec<usize>,
    lengths: Vec<u16>,
    fields: Vec<Vec<u16>>,
}

impl Superblock {
    fn add(&mut self, page: usize, offset: usize, length: u16, fields: &[u16]) {
        if self.pages[page / 64] >> (page % 64) & 1 == 0 {
            self.pages[page / 64] |= 1 << (page % 64);
            self.rows.push(OffsetMask::default());
            self.starts.push(self.lengths.len());
        }
        let row = self.rows.len() - 1;
        self.rows[row][(offset - 1) / 64] |= 1 << ((offset - 1) % 64);
        let slots = self.starts[row] + offset;
        for (column, &length) in self.fields.iter_mut().zip(fields).chain([(&mut self.lengths, &length)]) {
            column.resize(slots, 0);
            column[slots - 1] = length;
        }
        self.documents += 1;
    }

    /// The pages that have documents, with their rows.
    pub(super) fn pages(&self) -> impl Iterator<Item = (usize, &OffsetMask)> {
        pages_of(self.pages).zip(&self.rows)
    }

    /// How many rows each page has up to its last document.
    pub(super) fn row_lengths(&self) -> impl Iterator<Item = usize> {
        self.rows_of(&self.lengths).map(<[u16]>::len)
    }

    fn rows_of<'a>(&'a self, column: &'a [u16]) -> impl Iterator<Item = &'a [u16]> {
        let ends = self.starts.iter().skip(1).copied().chain([column.len()]);
        self.starts.iter().zip(ends).map(|(&start, end)| &column[start..end])
    }

    fn clear(&mut self, number: u32) {
        (self.number, self.documents, self.pages) = (number, 0, PageMask::default());
        self.rows.clear();
        self.starts.clear();
        self.lengths.clear();
        self.fields.iter_mut().for_each(Vec::clear);
    }
}

/// How the lengths of a row are stored: 16, 8 or 4 bits each.
fn length_code(format: u8, column: &[u16]) -> i32 {
    match column.iter().max() {
        Some(0..=15) if format >= SIFT_SEGFMT_PACKED => 2,
        Some(16..=255) if format >= SIFT_SEGFMT_PACKED => 1,
        _ => 0,
    }
}

fn write_lengths<B: ByteSink>(sink: &mut B, row: &[u16], code: i32) -> Result<(), SiftError> {
    let mut bytes = [0; SIFT_MAX_OFFSET * 2];
    let bytes = &mut bytes[..dl_row_bytes(code, row.len())];
    encode_dl_row(row, bytes, code);
    sink.write(bytes)
}

pub(super) fn pad4<B: ByteSink>(sink: &mut B) -> Result<(), SiftError> {
    let len = sink.tell().next_multiple_of(4) - sink.tell();
    sink.write(&[0; 4][..len as usize])
}

impl<S: Spool> Documents<S> {
    pub(super) fn new<W: Workspace<Spool = S>>(spec: SegmentSpec, memory: usize, work: &W) -> Result<Self, SiftError> {
        let SegmentSpec { superblock, format, fields, attributes, .. } = spec;
        if fields > 0 && format < SIFT_SEGFMT_FIELDDL || fields > SIFT_MAX_FIELDS {
            return Err(SiftError::invariant(format!("sift: {fields} fields in a segment of format {format}")));
        }
        if !attributes.is_empty() && format < SIFT_SEGFMT_ATTR {
            return Err(SiftError::invariant(format!("sift: stored columns in a segment of format {format}")));
        }
        let part = memory / 8;
        let field_lengths = if fields == 0 {
            None
        } else {
            let (length, documents) = Default::default();
            Some(Fields {
                count: fields as u32,
                rows: work.spool(part * 2)?,
                directory: work.spool(part)?,
                length,
                documents,
            })
        };
        let live = if format < SIFT_SEGFMT_LIVEROWS {
            None
        } else {
            Some(LiveRows { rows: work.spool(part * 2)?, ends: work.spool(part)? })
        };
        Ok(Self {
            size: superblock,
            format,
            block: Superblock { fields: vec![Vec::new(); fields], ..Superblock::default() },
            last: None,
            count: 0,
            length: 0,
            first: 0,
            directory: work.spool(part)?,
            superblocks: 0,
            fields: field_lengths,
            attributes: if attributes.is_empty() { None } else { Some(Attributes::new(attributes, memory, work)?) },
            live,
        })
    }

    pub(super) const fn last_superblock(&self) -> u32 {
        self.block.number
    }

    pub(super) fn add<B: ByteSink, W: Workspace<Spool = S>>(
        &mut self,
        docs: &DocBatch<'_>,
        sink: &mut B,
        work: &W,
    ) -> Result<(), SiftError> {
        let columns = self.block.fields.len();
        let missing = columns > 0 && docs.field_lengths.len() != docs.keys.len() * columns;
        if docs.lengths.len() != docs.keys.len() || missing {
            return Err(SiftError::invariant("sift: documents of a segment without all their lengths"));
        }
        for (i, (&key, &length)) in docs.keys.iter().zip(docs.lengths).enumerate() {
            let (block, offset) = ((key >> 16) as u32, (key & 0xffff) as usize);
            if self.last.is_some_and(|last| key <= last) || !(1..=SIFT_MAX_OFFSET).contains(&offset) {
                return Err(SiftError::invariant("sift: segment doc sink of order or invalid offset"));
            }
            let (superblock, page) = self.size.split(block);
            if self.last.is_none() {
                self.first = superblock;
            }
            if self.last.is_none_or(|last| last >> 16 != u64::from(block)) {
                work.check()?;
            }
            if superblock != self.block.number {
                self.end_superblock(sink, work)?;
                self.block.clear(superblock);
            }
            let lengths = &docs.field_lengths[i * columns..][..columns];
            self.block.add(page, offset, length, lengths);
            if let Some(attributes) = &mut self.attributes {
                attributes.add(docs, i)?;
            }
            if let Some(fields) = &mut self.fields {
                for (field, &length) in lengths.iter().enumerate() {
                    fields.length[field] += u64::from(length);
                    fields.documents[field] += u64::from(length > 0);
                }
            }
            self.last = Some(key);
            self.count += 1;
            self.length += u64::from(length);
        }
        Ok(())
    }

    fn end_superblock<B: ByteSink, W: Workspace<Spool = S>>(
        &mut self,
        sink: &mut B,
        work: &W,
    ) -> Result<(), SiftError> {
        if self.block.documents == 0 {
            return Ok(());
        }
        if let Some(live) = &mut self.live {
            live.add(&self.block, self.block.number - self.first)?;
        }
        if let Some(attributes) = &mut self.attributes {
            attributes.end_superblock(&self.block, work)?;
        }
        if let Some(fields) = &mut self.fields {
            fields.add(&self.block, self.format)?;
        }
        pad4(sink)?;
        let mut entry = Vec::with_capacity(16);
        push_u32_le(&mut entry, self.block.number);
        push_u32_le(&mut entry, self.block.documents);
        push_u64_le(&mut entry, sink.tell());
        self.directory.write(&entry)?;
        self.superblocks += 1;

        let code = length_code(self.format, &self.block.lengths);
        let chunk = chunk_encode(&self.block.pages, self.block.rows.as_flattened(), ContainerType::Auto);
        sink.write(&(self.block.documents | (code as u32) << SIFT_DL_CODE_SHIFT).to_le_bytes())?;
        sink.write(&(chunk.len() as u32).to_le_bytes())?;
        sink.write(&chunk)?;
        pad4(sink)?;
        self.block.rows_of(&self.block.lengths).try_for_each(|row| write_lengths(sink, row, code))
    }

    /// Writes the directory of the superblocks. Returns what the rest of the segment needs.
    pub(super) fn finish<B: ByteSink, W: Workspace<Spool = S>>(
        &mut self,
        sink: &mut B,
        work: &W,
    ) -> Result<(), SiftError> {
        if self.count == 0 {
            return Err(SiftError::invariant("sift: a segment without documents"));
        }
        self.end_superblock(sink, work)?;
        self.block = Superblock { number: self.block.number, ..Superblock::default() };
        pad4(sink)?;
        let documents_end = sink.tell();
        let columns = self.attributes.as_ref().map(|attributes| attributes.write_records(sink)).transpose()?;
        let fields_start = sink.tell();
        if let Some(fields) = &self.fields {
            sink.append(&mut read_all(&fields.rows)?)?;
            pad4(sink)?;
        }
        sink.append(&mut read_all(&self.directory)?)?;
        if let Some((attributes, starts)) = self.attributes.as_ref().zip(columns) {
            attributes.write_directory(&starts, sink)?;
        }
        if let Some(fields) = &self.fields {
            fields.finish(fields_start, sink)?;
        }
        if self.format >= SIFT_SEGFMT_ATTR {
            let named = self.format >= SIFT_SEGFMT_F21 && self.fields.is_some();
            sink.write(&documents_end.to_le_bytes())?;
            let flags = self.attributes.as_ref().map_or(0, Attributes::flags);
            sink.write(&(flags | if named { SIFT_ATTR_HAS_FIELDDL } else { 0 }).to_le_bytes())?;
        }
        sink.write(&self.superblocks.to_le_bytes())
    }

    /// The average length of a document, and of each field.
    pub(super) fn averages(&self) -> (f32, [f32; SIFT_MAX_FIELDS]) {
        let average = |length: u64| (length as f64 / self.count as f64) as f32;
        let fields = self.fields.as_ref().map(|fields| fields.length);
        let mut of_fields = [0.0; SIFT_MAX_FIELDS];
        for (slot, length) in of_fields.iter_mut().zip(fields.into_iter().flatten()) {
            *slot = average(length);
        }
        (average(self.length), of_fields)
    }

    pub(super) const fn live(&self) -> Option<&LiveRows<S>> {
        self.live.as_ref()
    }
}

impl<S: Spool> LiveRows<S> {
    fn add(&mut self, block: &Superblock, index: u32) -> Result<(), SiftError> {
        let longest = block.row_lengths().max().unwrap_or(0);
        let words = longest.div_ceil(64).max(1);
        let mut head = Vec::with_capacity(40);
        push_u32_le(&mut head, words as u32 * 8);
        push_u32_le(&mut head, block.rows.len() as u32);
        block.pages.iter().for_each(|&word| push_u64_le(&mut head, word));
        self.rows.write(&head)?;
        for word in block.rows.iter().flat_map(|row| &row[..words]) {
            self.rows.write(&word.to_le_bytes())?;
        }
        self.ends.write(&RegionEnd { after: index + 1, end: self.rows.tell() }.encode())
    }
}

impl<S: Spool> Fields<S> {
    fn add(&mut self, block: &Superblock, format: u8) -> Result<(), SiftError> {
        for column in &block.fields {
            let start = self.rows.tell();
            let mut code = 0;
            if column.iter().any(|&length| length > 0) {
                code = length_code(format, column);
                block.rows_of(column).try_for_each(|row| write_lengths(&mut self.rows, row, code))?;
            }
            self.directory.write(&field_ref(start, (self.rows.tell() - start) as u32, code as u8))?;
        }
        Ok(())
    }

    fn finish<B: ByteSink>(&self, start: u64, sink: &mut B) -> Result<(), SiftError> {
        let directory = sink.tell();
        copy_refs::<FIELD_REF, _, _>(&self.directory, core::iter::repeat(start), sink)?;
        let mut trailer = Vec::new();
        push_u32_le(&mut trailer, SIFT_FIELDDL_MAGIC);
        push_u32_le(&mut trailer, self.count);
        push_u64_le(&mut trailer, directory);
        self.length.iter().chain(&self.documents).for_each(|&value| push_u64_le(&mut trailer, value));
        sink.write(&trailer)
    }
}

fn field_ref(offset: u64, len: u32, code: u8) -> [u8; FIELD_REF] {
    let mut entry = [0; FIELD_REF];
    entry[..8].copy_from_slice(&offset.to_le_bytes());
    entry[8..12].copy_from_slice(&len.to_le_bytes());
    entry[12] = code;
    entry
}
