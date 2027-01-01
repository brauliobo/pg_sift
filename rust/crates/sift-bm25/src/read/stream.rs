use std::collections::HashMap;

use sift_host::SiftError;
use sift_page::{PageSource, StreamReader};

use super::docs::PackedLengths;
use super::group::GroupRows;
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
        found: Found::default(),
        tf: Vec::new(),
    };
    while let Some((name, term)) = terms.next()? {
        reader.stream(name, term, sink)?;
    }
    Ok(())
}

/// Reads all live documents of a segment, without their terms.
pub fn stream_documents<S: PageSource + Clone>(
    source: S,
    meta: &SegmentMeta,
    live: &mut impl Liveness,
    sink: &mut impl SegmentSink,
) -> Result<(), SiftError> {
    stream_docs(&mut Segment::new(source, meta)?, live, sink)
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
                sink.docs(&DocBatch {
                    keys: &keys,
                    lengths: &lengths,
                    field_lengths: &field_lengths,
                    attributes: None,
                })?;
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
    sink.docs(&DocBatch { keys: &keys, lengths: &lengths, field_lengths: &field_lengths, attributes: None })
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
            documents += self.superblock(group.sb)?.count_live(&group)?;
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

fn words_of(rows: &[u8]) -> impl Iterator<Item = u64> {
    rows.chunks(8).map(|bytes| {
        let mut word = [0; 8];
        word[..bytes.len()].copy_from_slice(bytes);
        u64::from_le_bytes(word)
    })
}

impl SuperblockDocs {
    /// How many documents of a group live.
    fn count_live(&self, group: &GroupRows<'_>) -> Result<u32, SiftError> {
        let Some(live) = &self.live else {
            return Ok(group.count);
        };
        let mut count = 0;
        for (page, rows) in group.pages() {
            let (row, _) = self.lengths.row(page).ok_or_else(|| corrupt("Posting is not a doc of the segment."))?;
            count += words_of(rows).zip(&live[row]).map(|(word, live)| (word & live).count_ones()).sum::<u32>();
        }
        Ok(count)
    }
}

/// The documents of a group and their lengths, 0 for a dead one.
#[derive(Default)]
struct Found {
    keys: Vec<u64>,
    lengths: Vec<u16>,
    has_dead: bool,
}

impl Found {
    fn read(&mut self, docs: &SuperblockDocs, group: GroupRows<'_>) -> Result<(), SiftError> {
        self.keys.clear();
        self.lengths.clear();
        self.has_dead = false;
        self.keys.reserve(group.count as usize);
        self.lengths.reserve(group.count as usize);
        for (page, rows) in group.pages() {
            let stored = docs.lengths.row(page).ok_or_else(|| corrupt("Posting is not a doc of the segment."))?;
            let (row, stored) = stored;
            let live = docs.live.as_ref().map(|live| &live[row]);
            let first = key_of(docs.sb, page, 0);
            for (at, mut word) in words_of(rows).enumerate() {
                let lives = live.map_or(u64::MAX, |live| live[at]);
                self.has_dead |= word & !lives != 0;
                while word != 0 {
                    let bit = word.trailing_zeros();
                    word &= word - 1;
                    let offset = at * 64 + bit as usize;
                    let length = stored.get(offset);
                    if length == 0 {
                        return Err(corrupt("Posting is not a doc of the segment."));
                    }
                    self.keys.push(first + offset as u64);
                    self.lengths.push(if lives >> bit & 1 != 0 { length } else { 0 });
                }
            }
        }
        Ok(())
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
    /// Adds what fits of the postings from `at` on. Returns where the rest begins.
    fn extend(&mut self, found: &Found, tf: &[u8], at: usize) -> usize {
        let end = tf.len().min(at + BATCH_POSTINGS - self.keys.len());
        self.keys.extend_from_slice(&found.keys[at..end]);
        self.tf.extend_from_slice(&tf[at..end]);
        self.lengths.extend_from_slice(&found.lengths[at..end]);
        end
    }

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
    found: Found,
    tf: Vec<u8>,
}

impl<S: PageSource + Clone, L: Liveness> TermReader<'_, S, L> {
    fn stream(&mut self, name: &[u8], term: TermInfo, sink: &mut impl SegmentSink) -> Result<(), SiftError> {
        let Self { bytes, counting, dirty, docs, batch, found, tf } = self;
        let fields = docs.segment.meta().fields.as_ref().map_or(0, |fields| fields.sum_dl.len());
        let field = name[0].checked_sub(SIFT_FIELD_BASE).map(usize::from).filter(|&field| field < fields);
        let has_positions = term.meta.flags & SIFT_TERM_POS != 0;
        let mut announced = false;
        let mut postings = Postings::new(&mut *bytes, term.clone())?;
        let mut from = 0;
        while let Some(mut group) = postings.seek(from)? {
            let sb = group.documents().sb;
            found.read(docs.superblock(sb)?, group.documents())?;
            tf.clear();
            tf.extend_from_slice(group.frequencies(0, found.keys.len() as u32)?);
            let whole = !has_positions && field.is_none() && !found.has_dead;
            let mut at = 0;
            while let Some(&length) = found.lengths.get(at) {
                if length == 0 {
                    at += 1;
                    continue;
                }
                if batch.is_full() {
                    if !announced {
                        let documents = if *dirty { docs.count(&mut *counting, &term)? } else { term.meta.df };
                        sink.term(name, documents)?;
                        announced = true;
                    }
                    batch.flush(sink)?;
                }
                if whole {
                    at = batch.extend(found, tf, at);
                    continue;
                }
                let key = found.keys[at];
                batch.keys.push(key);
                batch.tf.push(tf[at]);
                batch.lengths.push(field.map_or(Ok(length), |field| docs.field_length(field, key))?);
                if has_positions {
                    let record = group.position_record(at as u32)?;
                    batch.positions.extend_from_slice(record);
                    batch.position_lengths.push(record.len() as u32);
                }
                at += 1;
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
