use std::collections::HashMap;

use sift_host::SiftError;
use sift_page::{PageSource, StreamReader};

use super::docs::PackedLengths;
use super::liveness::Liveness;
use super::meta::SegmentMeta;
use super::postings::{Postings, TermInfo};
use super::segment::{Segment, stream_of};
use crate::dict::SIFT_TERM_POS;
use crate::segment::batch::{DocBatch, Positions, PostingBatch};
use crate::segment::masks::{OffsetMask, bits_of, pages_of};
use crate::{SIFT_BLK_PAGES, SIFT_FIELD_BASE, SIFT_SB_PAGES, SIFT_SB_SHIFT};

const BATCH_DOCS: usize = 1024;
const BATCH_POSTINGS: usize = 4096;
const BATCH_POSITION_BYTES: usize = 128 * 1024;

/// Takes what [`stream`] reads: all documents, then each term with its documents.
pub trait SegmentSink {
    fn docs(&mut self, docs: &DocBatch<'_>) -> Result<(), SiftError>;
    /// `documents` is how many documents follow for the term, at least one.
    fn term(&mut self, term: &[u8], documents: u32) -> Result<(), SiftError>;
    fn postings(&mut self, postings: &PostingBatch<'_>) -> Result<(), SiftError>;
}

/// Reads all live documents of a segment, then every term that still has some. Holds the lengths of the documents
/// up to `budget` bytes, and those of one superblock beyond it. `fields` is how many the index has: a segment that
/// does not store their lengths is refused.
pub fn stream<S: PageSource + Clone>(
    source: S,
    meta: &SegmentMeta,
    fields: usize,
    live: &mut impl Liveness,
    budget: usize,
    sink: &mut impl SegmentSink,
) -> Result<(), SiftError> {
    if fields > 0 && meta.fields.is_none() {
        let format = meta.format;
        return Err(SiftError::invariant(format!("a segment of format {format} stores no lengths of its fields")));
    }
    let mut docs = Segment::new(source.clone(), meta)?;
    stream_docs(&mut docs, live, sink)?;
    docs.release();
    let mut dictionary = Segment::new(source.clone(), meta)?;
    let mut terms = dictionary.terms()?;
    let mut reader = TermReader {
        bytes: stream_of(source.clone(), &meta.header)?,
        counting: stream_of(source, &meta.header)?,
        dirty: live.dead_docs()? > 0,
        docs: LiveDocs { segment: docs, live, budget, used: 0, kept: HashMap::new(), last: None },
        batch: Batch::default(),
    };
    while let Some((name, term)) = terms.next()? {
        reader.stream(name, term, sink)?;
    }
    Ok(())
}

fn stream_docs<S: PageSource + Clone>(
    segment: &mut Segment<S, &SegmentMeta>,
    live: &mut impl Liveness,
    sink: &mut impl SegmentSink,
) -> Result<(), SiftError> {
    let fields = segment.meta().fields.as_ref().map_or(0, |fields| fields.sum_dl.len());
    let (mut keys, mut lengths, mut field_lengths) = (Vec::new(), Vec::new(), Vec::new());
    let mut from = 0;
    while let Some(mut docs) = segment.docs_from(from)? {
        let (sb, pages, mut rows) = (docs.sb, *docs.pages(), docs.rows().to_vec());
        if !live.is_clean(sb)? {
            live.retain(sb, &pages, &mut rows)?;
        }
        let live_pages = pages_of(pages).zip(&rows).filter(|(_, row)| **row != OffsetMask::default());
        for (page, row) in live_pages {
            let (block, wanted, start) = (page / SIFT_BLK_PAGES, page % SIFT_BLK_PAGES, keys.len());
            keys.extend(offsets_of(row).map(|offset| key_of(sb, page, offset)));
            let offsets = || offsets_of(row).map(usize::from);
            let stored = docs.lengths(block, 1 << wanted)?;
            lengths.extend(offsets().filter_map(|offset| stored.row(wanted)?.get(offset)));
            field_lengths.resize(keys.len() * fields, 0);
            for field in 0..fields {
                let stored = docs.field_lengths(field, block, 1 << wanted)?;
                let stored = stored.row(wanted).unwrap_or_default();
                let slots = field_lengths[start * fields + field..].iter_mut().step_by(fields);
                slots.zip(offsets()).for_each(|(slot, offset)| *slot = stored[offset]);
            }
            if keys.len() >= BATCH_DOCS {
                sink.docs(&DocBatch { keys: &keys, lengths: &lengths, field_lengths: &field_lengths })?;
                keys.clear();
                lengths.clear();
                field_lengths.clear();
            }
        }
        let Some(next) = sb.checked_add(1) else { break };
        from = next;
    }
    if keys.is_empty() {
        return Ok(());
    }
    sink.docs(&DocBatch { keys: &keys, lengths: &lengths, field_lengths: &field_lengths })
}

fn offsets_of(row: &OffsetMask) -> impl Iterator<Item = u16> {
    row.iter().enumerate().flat_map(|(at, &word)| bits_of(word).map(move |bit| (at * 64 + bit) as u16))
}

const fn key_of(sb: u32, page: usize, offset: u16) -> u64 {
    ((sb as u64) << SIFT_SB_SHIFT | page as u64) << 16 | (offset as u64 + 1)
}

/// The lengths of the documents of one superblock, and which of its documents live when some are dead.
struct SuperblockDocs {
    sb: u32,
    lengths: PackedLengths,
    live: Option<Vec<OffsetMask>>,
}

/// The documents of the superblocks read so far, up to a budget.
struct LiveDocs<'m, S: PageSource, L> {
    segment: Segment<S, &'m SegmentMeta>,
    live: &'m mut L,
    budget: usize,
    used: usize,
    kept: HashMap<u32, SuperblockDocs>,
    last: Option<SuperblockDocs>,
}

fn corrupt(detail: &str) -> SiftError {
    SiftError::corrupt_index(detail)
}

impl<S: PageSource + Clone, L: Liveness> LiveDocs<'_, S, L> {
    fn load(&mut self, sb: u32) -> Result<SuperblockDocs, SiftError> {
        let docs = self.segment.docs_from(sb)?.filter(|docs| docs.sb == sb);
        let mut docs = docs.ok_or_else(|| corrupt("A posting lies in a superblock without docs."))?;
        let lengths = docs.packed_lengths()?;
        let live = if self.live.is_clean(sb)? {
            None
        } else {
            let mut rows = docs.rows().to_vec();
            self.live.retain(sb, docs.pages(), &mut rows)?;
            Some(rows)
        };
        Ok(SuperblockDocs { sb, lengths, live })
    }

    fn superblock(&mut self, sb: u32) -> Result<&SuperblockDocs, SiftError> {
        if !self.kept.contains_key(&sb) && self.last.as_ref().is_none_or(|last| last.sb != sb) {
            let docs = self.load(sb)?;
            let rows = docs.live.as_ref().map_or(0, |rows| size_of_val(&rows[..]));
            let size = size_of::<SuperblockDocs>() + docs.lengths.memory() + rows;
            if self.used + size <= self.budget {
                self.used += size;
                self.kept.insert(sb, docs);
            } else {
                self.last = Some(docs);
            }
        }
        let docs = self.kept.get(&sb).or(self.last.as_ref());
        docs.ok_or_else(|| SiftError::invariant("the documents of a superblock were not kept"))
    }

    /// How many documents of a term live.
    fn count(&mut self, bytes: &mut StreamReader<S>, term: &TermInfo) -> Result<u32, SiftError> {
        let mut postings = Postings::new(bytes, term.clone())?;
        let (mut from, mut documents) = (0, 0);
        while let Some(group) = postings.seek(from)? {
            let group = group.documents();
            let docs = self.superblock(group.sb)?;
            if docs.live.is_none() {
                documents += group.count;
            } else {
                for key in group.keys() {
                    documents += u32::from(docs.length(key)?.is_some());
                }
            }
            let Some(next) = group.sb.checked_add(1) else { break };
            from = next;
        }
        Ok(documents)
    }

    fn field_length(&mut self, field: usize, key: u64) -> Result<u16, SiftError> {
        let (sb, page, offset) = parts_of(key);
        let docs = self.segment.docs_from(sb)?.filter(|docs| docs.sb == sb);
        let mut docs = docs.ok_or_else(|| corrupt("A posting lies in a superblock without docs."))?;
        let wanted = page % SIFT_BLK_PAGES;
        let stored = docs.field_lengths(field, page / SIFT_BLK_PAGES, 1 << wanted)?;
        let length = stored.row(wanted).and_then(|row| row.get(offset)).copied();
        length.ok_or_else(|| corrupt("Posting is not a doc of the segment."))
    }
}

const fn parts_of(key: u64) -> (u32, usize, usize) {
    let page = (key >> 16) as usize;
    ((page >> SIFT_SB_SHIFT) as u32, page % SIFT_SB_PAGES, (key & 0xFFFF) as usize - 1)
}

impl SuperblockDocs {
    /// The length of a document, `None` when it is dead.
    fn length(&self, key: u64) -> Result<Option<u16>, SiftError> {
        let (_, page, offset) = parts_of(key);
        let found = self.lengths.get(page, offset).filter(|&(_, length)| length > 0);
        let (row, length) = found.ok_or_else(|| corrupt("Posting is not a doc of the segment."))?;
        let lives = self.live.as_ref().is_none_or(|rows| rows[row][offset / 64] >> (offset % 64) & 1 != 0);
        Ok(lives.then_some(length))
    }
}

#[derive(Default)]
struct Batch {
    keys: Vec<u64>,
    tf: Vec<u8>,
    lengths: Vec<u16>,
    positions: Vec<u8>,
    position_lengths: Vec<u32>,
}

impl Batch {
    const fn is_full(&self) -> bool {
        self.keys.len() >= BATCH_POSTINGS || self.positions.len() >= BATCH_POSITION_BYTES
    }

    fn flush(&mut self, sink: &mut impl SegmentSink) -> Result<(), SiftError> {
        let Self { keys, tf, lengths, positions, position_lengths } = self;
        if !keys.is_empty() {
            let positions =
                (!position_lengths.is_empty()).then_some(Positions { records: positions, lengths: position_lengths });
            sink.postings(&PostingBatch { keys, tf, lengths, positions })?;
        }
        keys.clear();
        tf.clear();
        lengths.clear();
        positions.clear();
        position_lengths.clear();
        Ok(())
    }
}

struct TermReader<'m, S: PageSource, L> {
    bytes: StreamReader<S>,
    /// Reads a term a second time when its live documents must be known before all are read.
    counting: StreamReader<S>,
    dirty: bool,
    docs: LiveDocs<'m, S, L>,
    batch: Batch,
}

impl<S: PageSource + Clone, L: Liveness> TermReader<'_, S, L> {
    fn stream(&mut self, name: &[u8], term: TermInfo, sink: &mut impl SegmentSink) -> Result<(), SiftError> {
        let Self { bytes, counting, dirty, docs, batch } = self;
        let fields = docs.segment.meta().fields.as_ref().map_or(0, |fields| fields.sum_dl.len());
        let field = name[0].checked_sub(SIFT_FIELD_BASE).map(usize::from).filter(|&field| field < fields);
        let has_positions = term.meta.flags & SIFT_TERM_POS != 0;
        let mut announced = false;
        let mut postings = Postings::new(&mut *bytes, term.clone())?;
        let mut from = 0;
        while let Some(mut group) = postings.seek(from)? {
            let (sb, keys) = (group.documents().sb, group.documents().keys().collect::<Vec<_>>());
            let frequencies = group.frequencies(0, keys.len() as u32)?.to_vec();
            let stored = docs.superblock(sb)?;
            let lengths = keys.iter().map(|&key| stored.length(key)).collect::<Result<Vec<_>, _>>()?;
            for (document, ((&key, frequency), length)) in (0..).zip(keys.iter().zip(frequencies).zip(lengths)) {
                let Some(mut length) = length else { continue };
                if batch.is_full() {
                    if !announced {
                        let documents = if *dirty { docs.count(&mut *counting, &term)? } else { term.meta.df };
                        sink.term(name, documents)?;
                        announced = true;
                    }
                    batch.flush(sink)?;
                }
                if let Some(field) = field {
                    length = docs.field_length(field, key)?;
                }
                batch.keys.push(key);
                batch.tf.push(frequency);
                batch.lengths.push(length);
                if has_positions {
                    let record = group.position_record(document)?;
                    batch.positions.extend_from_slice(record);
                    batch.position_lengths.push(record.len() as u32);
                }
            }
            let Some(next) = sb.checked_add(1) else { break };
            from = next;
        }
        if !announced && !batch.keys.is_empty() {
            sink.term(name, batch.keys.len() as u32)?;
        }
        batch.flush(sink)
    }
}
