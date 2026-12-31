use core::fmt;
use core::ops::Range;

use sift_abi::bytes::range_within;
use sift_host::SiftError;
use sift_page::ByteSource;
use sift_simd::bm25::{Bmw128, TF_BLOCK, TF_PAD, TfPosition, TfStreams, bmw128_ub, tf_decode};

use super::group::GroupRows;
use super::list::ListBlocks;
use crate::bitmap::{SIFT_BLOB_LIST, SIFT_LIST_OB_MAX};
use crate::dict::block::DecodedTermMeta;
use crate::dict::{
    SIFT_TERM_ALL_TF1, SIFT_TERM_BMW128, SIFT_TERM_FMT11, SIFT_TERM_INLINE, SIFT_TERM_POS, SIFT_TERM_SPARSE,
};
use crate::posting::pos_driver::{PosCache, PosIoHost, PosMeta, PosReaderState};
use crate::posting::posblk::SIFT_POS_EVERY;
use crate::posting::stream_driver::{PostStreamHost, PostStreamState, corrupt_blob};
use crate::posting::tf::{CTfPos, list_tf_seek, post_blob_len, post_validate_inline, tf_check_bounds};
use crate::posting::{SiftBmw128, list_restart_count};
use crate::segment::masks::PageMask;
use crate::varint::{align4, get_varint_n};
use crate::{SIFT_SB_PAGES, SIFT_SB_SHIFT};

const BITMAP_KINDS: u32 = 0x80;
const BITMAP_HEAD: usize = 32;

/// A term of the dictionary: where its postings are, and what the dictionary holds itself for a rare one.
#[derive(Clone, Debug)]
pub struct TermInfo {
    pub meta: DecodedTermMeta,
    pub inline_positions: Vec<u8>,
}

/// The positions of a term, which follow its postings.
struct Positions<'a, B> {
    bytes: &'a mut B,
    start: u64,
}

impl<B: ByteSource> PosIoHost for Positions<'_, B> {
    fn read_pos(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.bytes.read(self.start + off, dst)
    }
}

/// Reads of the stream decoder, and the frequencies it finds.
struct Reads<'a, B> {
    bytes: &'a mut B,
    frequencies: &'a mut [u8],
}

impl<B: ByteSource> PostStreamHost for Reads<'_, B> {
    fn read_bytes(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.bytes.read(off, dst)
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        Ok(())
    }

    fn decode_tf(&mut self, l1: &[u8], nib: &[u8], esc: &[u8], pos: &mut CTfPos, count: u32) {
        let at = TfPosition { rank: pos.rank, nibble: pos.nib, escape: pos.esc };
        let end = tf_decode(self.frequencies, TfStreams { ones: l1, nibbles: nib, escapes: esc }, at, count);
        *pos = CTfPos { rank: end.rank, nib: end.nibble, esc: end.escape };
    }

    fn bmw128_ub_scan(&mut self, blocks: &[SiftBmw128], k1_1mb: f32, k1_b_inv: f32, w_scale: f32) -> f32 {
        let blocks: Vec<Bmw128> =
            blocks.iter().map(|b| Bmw128 { max_tf: b.max_tf, flags: b.flags, min_dl: b.min_dl }).collect();
        bmw128_ub(&blocks, k1_1mb, k1_b_inv, w_scale)
    }
}

enum Form {
    Inline,
    Grouped { stream: Box<PostStreamState>, next: u32 },
    List { stream: Box<PostStreamState>, blocks: ListBlocks, len: usize },
    Short(ShortList),
}

/// A list without restart points, held in memory: its blocks, then the frequencies, then padding for the decoder.
struct ShortList {
    blob: Vec<u8>,
    blocks: ListBlocks,
    head: usize,
    codec_len: usize,
    l1: usize,
    nibbles: usize,
    escapes: usize,
}

impl ShortList {
    fn read<B: ByteSource>(bytes: &mut B, term: &DecodedTermMeta, len: u64) -> Result<Self, SiftError> {
        let damaged = || corrupt_blob(term.post_off);
        let codec_len = usize::try_from(term.codec_len).map_err(|_| damaged())?;
        if term.codec_len > len || codec_len < 3 {
            return Err(damaged());
        }
        let len = usize::try_from(len).map_err(|_| damaged())?;
        let mut blob = vec![0; len + TF_PAD];
        bytes.read(term.post_off, &mut blob[..len])?;
        let (count, used) = get_varint_n(&blob[2..codec_len]).ok_or_else(damaged)?;
        if blob[0] != SIFT_BLOB_LIST || blob[1] > SIFT_LIST_OB_MAX || count != u64::from(term.df) {
            return Err(damaged());
        }
        let bounds = if term.flags & SIFT_TERM_BMW128 != 0 { term.df.div_ceil(128) as usize * 4 } else { 0 };
        let l1 = align4(term.codec_len) as usize + bounds;
        let nibbles = l1 + term.df.div_ceil(8) as usize;
        let escapes = nibbles + term.nnib.div_ceil(2) as usize;
        if term.flags & SIFT_TERM_ALL_TF1 == 0 && (term.nnib == 0 || escapes > len) {
            return Err(damaged());
        }
        let blocks = ListBlocks::new(blob[1].into(), term.df, 0);
        Ok(Self { blob, blocks, head: 2 + used, codec_len, l1, nibbles, escapes })
    }

    fn frequencies<B: ByteSource>(
        &self,
        term: &DecodedTermMeta,
        rank: u32,
        count: u32,
        reads: &mut Reads<'_, B>,
    ) -> Result<(), SiftError> {
        let (l1, nibbles) = (&self.blob[self.l1..self.nibbles], &self.blob[self.nibbles..self.escapes]);
        let escapes = self.blob.len() - TF_PAD - self.escapes;
        let at = list_tf_seek(CTfPos::default(), rank, &[], l1, nibbles, term.nnib);
        let mut at = at.map_err(|_| corrupt_blob(term.post_off))?;
        if tf_check_bounds(l1, nibbles, term.nnib, escapes as u64, at, count) != 0 {
            return Err(corrupt_blob(term.post_off));
        }
        let [l1, nibbles, escapes] = [self.l1, self.nibbles, self.escapes].map(|from| &self.blob[from..]);
        reads.decode_tf(l1, nibbles, escapes, &mut at, count);
        Ok(())
    }
}

/// The group a reader is at. Its rows are in the payload of the stream, or decoded beside it.
#[derive(Clone, Debug, Default)]
struct Current {
    sb: u32,
    width: usize,
    pages: PageMask,
    rank: u32,
    count: u32,
    index: u32,
    in_payload: Option<Range<usize>>,
}

/// The documents of a term, one group for each superblock.
pub struct Postings<B> {
    bytes: B,
    term: DecodedTermMeta,
    inline_positions: Vec<u8>,
    positions_start: u64,
    form: Form,
    current: Option<Current>,
    ended: bool,
    rows: Vec<u8>,
    frequencies: Vec<u8>,
    position_blocks: PosCache,
    positions: Vec<u32>,
    records: Option<PosReaderState>,
}

impl<B> fmt::Debug for Postings<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Postings").field("term", &self.term).field("current", &self.current).finish_non_exhaustive()
    }
}

impl<B: ByteSource> Postings<B> {
    /// Lets go of pinned pages. The postings stay where they are.
    pub fn release(&mut self) {
        self.bytes.release();
    }

    /// `bytes` is the stream of the segment, at whose `post_off` the postings of the term start.
    pub fn new(mut bytes: B, info: TermInfo) -> Result<Self, SiftError> {
        let TermInfo { meta: ref term, inline_positions } = info;
        let checkpoints = position_meta(term).ckpt_bytes();
        if term.flags & (SIFT_TERM_POS | SIFT_TERM_INLINE) == SIFT_TERM_POS && checkpoints > term.pos_len {
            return Err(corrupt_blob(term.post_off));
        }
        let inline = term.flags & SIFT_TERM_INLINE != 0;
        let len = if inline { 0 } else { blob_len(&bytes, term)? };
        let form = if inline {
            if !post_validate_inline(term.flags, term.df, &term.inline_keys) {
                return Err(corrupt_blob(term.post_off));
            }
            Form::Inline
        } else if term.flags & SIFT_TERM_SPARSE != 0 && has_no_restarts(term) {
            Form::Short(ShortList::read(&mut bytes, term, len)?)
        } else {
            let mut reads = Reads { bytes: &mut bytes, frequencies: &mut [] };
            let (stream, _) = PostStreamState::open(
                &mut reads,
                term.post_off,
                len,
                term.codec_len,
                term.df,
                term.nnib,
                term.pos_len,
                term.flags,
            )?;
            let stream = Box::new(stream);
            if stream.is_list {
                Form::List { stream, blocks: ListBlocks::new(0, 0, 0), len: 0 }
            } else {
                Form::Grouped { stream, next: 0 }
            }
        };
        Ok(Self {
            bytes,
            term: *term,
            inline_positions,
            positions_start: term.post_off + len,
            form,
            current: None,
            ended: false,
            rows: Vec::new(),
            frequencies: Vec::new(),
            position_blocks: PosCache::default(),
            positions: Vec::new(),
            records: None,
        })
    }

    /// The group at or after superblock `sb`. Stays where it is when it is there already.
    pub fn seek(&mut self, sb: u32) -> Result<Option<Group<'_, B>>, SiftError> {
        if !self.ended && self.current.as_ref().is_none_or(|current| current.sb < sb) {
            self.current = self.find(sb)?;
            self.ended = self.current.is_none();
        }
        Ok(if self.ended { None } else { Some(Group { postings: self }) })
    }

    /// The group the last `seek` went to.
    pub(super) const fn here(&mut self) -> Group<'_, B> {
        Group { postings: self }
    }

    fn find(&mut self, sb: u32) -> Result<Option<Current>, SiftError> {
        let mut reads = Reads { bytes: &mut self.bytes, frequencies: &mut [] };
        match &mut self.form {
            Form::Inline => Ok(inline_group(&self.term, sb, &mut self.rows)),
            Form::Short(ShortList { blob, blocks, head, codec_len, .. }) => {
                let group = blocks.seek(&blob[*head..*codec_len], sb, &mut self.rows)?;
                Ok(group.map(|group| Current::of(&group, 0, None)))
            }
            Form::Grouped { stream, next } => {
                let index = stream.window_seek_gid(&mut reads, *next, sb)?;
                if index >= stream.ng {
                    return Ok(None);
                }
                *next = index + 1;
                let slot = stream.ensure_window(&mut reads, index)?;
                let (window, i) = (&stream.win[slot], (index - stream.win[slot].first) as usize);
                let (key, rank, after) = (window.key[i], window.base[i], window.base[i + 1]);
                let (from, to) = if stream.wide {
                    (window.poff64[i], window.poff64[i + 1])
                } else {
                    (window.poff32[i].into(), window.poff32[i + 1].into())
                };
                let len = to.checked_sub(from).and_then(|len| u32::try_from(len).ok());
                let len = len.filter(|&len| len > 0 && to <= stream.plen && after > rank && after <= stream.df);
                let len = len.ok_or_else(|| corrupt_blob(self.term.post_off))?;
                let payload = stream.read_group_payload(&mut reads, from, len)?;
                let group = GroupRows::decode(key, rank, after - rank, payload, &mut self.rows)?;
                let in_payload = (key & 0xFF < BITMAP_KINDS).then_some(BITMAP_HEAD..payload.len());
                Ok(Some(Current::of(&group, index, in_payload)))
            }
            Form::List { stream, blocks, len } => {
                let span = stream.list_seek_target_span(&mut reads, sb)?;
                if stream.list_span_idx == 0 || span >= stream.list_span_idx {
                    load_spans(stream, &mut reads, blocks, len, span)?;
                }
                loop {
                    if let Some(group) = blocks.seek(&stream.payload[..*len], sb, &mut self.rows)? {
                        let found = Current::of(&group, 0, None);
                        return extend(stream, &mut reads, blocks, len, found, &mut self.rows).map(Some);
                    }
                    if stream.list_span_hi >= stream.df {
                        return Ok(None);
                    }
                    let next = stream.list_span_idx;
                    load_spans(stream, &mut reads, blocks, len, next)?;
                }
            }
        }
    }
}

fn blob_len<B: ByteSource>(bytes: &B, term: &DecodedTermMeta) -> Result<u64, SiftError> {
    let len = post_blob_len(term.flags, term.post_len, term.pos_len);
    let len = len.filter(|len| range_within(term.post_off, *len, bytes.len()));
    len.ok_or_else(|| corrupt_blob(term.post_off))
}

const fn position_meta(term: &DecodedTermMeta) -> PosMeta {
    let nck = term.df.div_ceil(SIFT_POS_EVERY as u32);
    PosMeta { post_off: term.post_off, poslen: term.pos_len, df: term.df, nck, flags: term.flags }
}

const fn has_no_restarts(term: &DecodedTermMeta) -> bool {
    term.flags & SIFT_TERM_FMT11 == 0 || list_restart_count(term.df) == 0
}

fn load_spans<B: ByteSource>(
    stream: &mut PostStreamState,
    reads: &mut Reads<'_, B>,
    blocks: &mut ListBlocks,
    len: &mut usize,
    span: u32,
) -> Result<(), SiftError> {
    let loaded = stream.load_list_spans(reads, span, span)?;
    (*blocks, *len) = (ListBlocks::new(stream.list_ob.into(), loaded.n, loaded.prev), loaded.len);
    Ok(())
}

/// A group at the end of the loaded spans may go on in the next ones: it is read again with them.
fn extend<B: ByteSource>(
    stream: &mut PostStreamState,
    reads: &mut Reads<'_, B>,
    blocks: &mut ListBlocks,
    len: &mut usize,
    mut found: Current,
    rows: &mut Vec<u8>,
) -> Result<Current, SiftError> {
    if blocks.is_at_end()
        && stream.list_span_hi < stream.df
        && let Some(loaded) = stream.list_extend_spans_for_gid(reads, found.sb)?
    {
        (*blocks, *len) = (ListBlocks::new(stream.list_ob.into(), loaded.n, loaded.prev), loaded.len);
        let group = blocks.seek(&stream.payload[..*len], found.sb, rows)?;
        found = Current::of(&group.ok_or_else(|| corrupt_blob(stream.post_off))?, 0, None);
    }
    found.rank += stream.list_span_lo;
    Ok(found)
}

impl Current {
    fn of(group: &GroupRows<'_>, index: u32, in_payload: Option<Range<usize>>) -> Self {
        let &GroupRows { sb, width, pages, rank, count, .. } = group;
        Self { sb, width, pages, rank, count, index, in_payload }
    }
}

/// One or two documents that the dictionary holds itself.
fn inline_group(term: &DecodedTermMeta, sb: u32, rows: &mut Vec<u8>) -> Option<Current> {
    let page_of = |key: u64| (key >> 16) as u32;
    let keys = &term.inline_keys[..term.df as usize];
    let first = keys.iter().position(|&key| page_of(key) >> SIFT_SB_SHIFT >= sb)?;
    let found = page_of(keys[first]) >> SIFT_SB_SHIFT;
    let group = keys[first..].iter().take_while(|&&key| page_of(key) >> SIFT_SB_SHIFT == found);
    let mut current = Current { sb: found, width: 64, rank: first as u32, ..Current::default() };
    rows.clear();
    for &key in group {
        let (page, offset) = (page_of(key) as usize % SIFT_SB_PAGES, (key as usize & 0xFFFF) - 1);
        if current.pages[page / 64] >> (page % 64) & 1 == 0 {
            current.pages[page / 64] |= 1 << (page % 64);
            rows.resize(rows.len() + 64, 0);
        }
        let row = rows.len() - 64;
        rows[row + offset / 8] |= 1 << (offset % 8);
        current.count += 1;
    }
    Some(current)
}

/// The documents of the term in one superblock.
pub struct Group<'p, B> {
    postings: &'p mut Postings<B>,
}

impl<B> fmt::Debug for Group<'_, B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Group").field(&self.postings.current).finish()
    }
}

impl<B: ByteSource> Group<'_, B> {
    fn current(&self) -> &Current {
        static NONE: Current =
            Current { sb: 0, width: 1, pages: [0; 4], rank: 0, count: 0, index: 0, in_payload: None };
        self.postings.current.as_ref().unwrap_or(&NONE)
    }

    pub fn documents(&self) -> GroupRows<'_> {
        let Current { sb, width, pages, rank, count, in_payload, .. } = self.current();
        let rows = match (&self.postings.form, in_payload) {
            (Form::Grouped { stream, .. }, Some(range)) => &stream.payload[range.clone()],
            _ => &self.postings.rows[..],
        };
        GroupRows { sb: *sb, width: *width, pages: *pages, rows, rank: *rank, count: *count }
    }

    /// How often the term is in `count` of its documents here, from the `first` one on.
    pub fn frequencies(&mut self, first: u32, count: u32) -> Result<&[u8], SiftError> {
        let at = self.current().clone();
        if u64::from(first) + u64::from(count) > u64::from(at.count) {
            return Err(SiftError::invariant(format!("{count} frequencies from {first} of a group of {}", at.count)));
        }
        let Postings { bytes, term, form, frequencies, .. } = &mut *self.postings;
        frequencies.clear();
        frequencies.resize((count as usize).next_multiple_of(TF_BLOCK), 1);
        let mut reads = Reads { bytes, frequencies };
        match form {
            Form::Inline => {
                let first = (at.rank + first) as usize;
                reads.frequencies[..count as usize].copy_from_slice(&term.inline_tf[first..first + count as usize]);
            }
            _ if term.flags & SIFT_TERM_ALL_TF1 != 0 || count == 0 => {}
            Form::Short(list) => list.frequencies(term, at.rank + first, count, &mut reads)?,
            Form::Grouped { stream, .. } => {
                if !stream.group_all_tf1(&mut reads, at.index)? {
                    let part = first != 0 || count != at.count;
                    stream.decode_tf_range(&mut reads, at.index, at.rank, at.count, first, count, part)?;
                }
            }
            Form::List { stream, .. } => {
                stream.decode_tf_range(&mut reads, 0, at.rank, at.count, first, count, false)?;
            }
        }
        Ok(&self.postings.frequencies[..count as usize])
    }

    /// The stored positions of the `document`th document here. Only for documents after the last one asked for.
    pub fn position_record(&mut self, document: u32) -> Result<&[u8], SiftError> {
        let rank = self.current().rank + document;
        let Postings { bytes, term, inline_positions, positions_start, records, .. } = &mut *self.postings;
        let open = || PosReaderState::open(position_meta(term), inline_positions);
        records.get_or_insert_with(open).record_at(&mut Positions { bytes, start: *positions_start }, rank)
    }

    /// Where the term is in the `document`th of its documents here, ascending.
    pub fn positions(&mut self, document: u32) -> Result<&[u32], SiftError> {
        let &Current { rank, count, .. } = self.current();
        let Postings { bytes, term, inline_positions, positions_start, position_blocks, positions, .. } =
            &mut *self.postings;
        if document >= count || term.flags & SIFT_TERM_POS == 0 {
            return Err(SiftError::invariant(format!("positions of document {document} of a group of {count}")));
        }
        let mut stored = Positions { bytes, start: *positions_start };
        position_blocks.positions(&mut stored, position_meta(term), inline_positions, rank + document, positions)?;
        Ok(positions)
    }
}
