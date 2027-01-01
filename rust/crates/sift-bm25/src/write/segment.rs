use sift_abi::engine::CSiftSegEntry;
use sift_abi::ffi::{CSiftExtent, CSiftSectionRef};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_host::pg_consts::SIFT_PT_SEGHEADER;
use sift_host::pg_consts_shared::{SIFT_PT_DATA, SIFT_SEGFMT_FMT11};
use sift_host::{BlockNo, SIFT_PAGE_DATA_OFFSET, SiftError};
use sift_page::{ByteSink, Extent, PageId, PageSink, StreamWriter, init_page, set_used};

use super::dictionary::Dictionary;
use super::documents::Documents;
use super::live::{write_rank_rows, write_region_rows};
use super::postings::{ReadRecord, TermOut, TermSpools};
use super::workspace::{Workspace, read_all};
use crate::abi_consts::SIFT_SEG_POSITIONS;
use crate::bitmap::ContainerType;
use crate::dict::block::DecodedTermMeta;
use crate::dict::{SIFT_TERM_INLINE, SIFT_TERM_POS};
use crate::posting::SIFT_GROUPED_MIN_DF;
use crate::posting::postw_driver::PostwDriver;
use crate::seg_abi_consts::{SIFT_SEGFMT_F21, SIFT_SEGFMT_FIELDLIVE, SIFT_SEGFMT_PACKED, SIFT_SEGFMT_POSBLK};
use crate::segment::attributes::AttributeLayout;
use crate::segment::batch::{DocBatch, PostingBatch};
use crate::segment::header::SegmentHeader;
use crate::{SIFT_FIELD_BASE, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES};

const DOCS_PER_REPORT: u64 = 1024;
pub(super) const RECORD_PIECE: usize = 8192;
const HEADER_AT: usize = SIFT_PAGE_DATA_OFFSET as usize;

/// The most bytes the dictionary or the postings of one term may take.
pub(super) const fn largest_part(large: bool) -> u64 {
    if large { 256 << 30 } else { u32::MAX as u64 }
}

/// Bounds on one segment's postings and dictionary blocks.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct WriteLimits {
    pub grouped_min_df: u32,
    pub dict_block_bytes: u32,
    pub blob_max: u64,
    pub dict_max: u64,
}

impl WriteLimits {
    /// Default limits for segment `format`.
    #[must_use]
    pub const fn for_format(format: u8) -> Self {
        let max = largest_part(format >= SIFT_SEGFMT_F21);
        Self {
            grouped_min_df: SIFT_GROUPED_MIN_DF as u32,
            dict_block_bytes: u16::MAX as u32,
            blob_max: max,
            dict_max: max,
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub struct SuperblockSize<const SHIFT: u32>;

impl<const SHIFT: u32> SuperblockSize<SHIFT> {
    pub(super) fn split(self, block: u32) -> (u32, usize) {
        (block >> SHIFT, (block & ((1 << SHIFT) - 1)) as usize)
    }
}

/// What a segment is to be.
#[derive(Copy, Clone, Debug)]
pub struct SegmentSpec {
    pub superblock: SuperblockSize<{ crate::SIFT_SB_SHIFT }>,
    pub generation: u64,
    pub format: u8,
    pub positions: bool,
    pub k1: f32,
    pub b: f32,
    pub fields: usize,
    pub attributes: AttributeLayout,
    pub limits: WriteLimits,
}

/// Writes a segment: first its documents, then its terms, both in ascending order.
#[derive(Debug)]
pub struct SegmentWriter<'w, K: PageSink, W: Workspace> {
    spec: SegmentSpec,
    work: &'w W,
    out: StreamWriter<K>,
    header: SegmentHeader,
    documents: Documents<W::Spool>,
    reported: u64,
    terms: Option<Terms<W>>,
}

/// The part of a writer that starts when all documents are there.
#[derive(Debug)]
struct Terms<W: Workspace> {
    postings: PostwDriver,
    spools: TermSpools<W::Spool>,
    dictionary: Dictionary<W::Spool>,
    term: Vec<u8>,
}

impl<'w, K: PageSink, W: Workspace> SegmentWriter<'w, K, W> {
    pub fn new(sink: K, spec: SegmentSpec, work: &'w W) -> Result<Self, SiftError> {
        Ok(Self {
            spec,
            work,
            out: StreamWriter::new(sink, PageId::new(SIFT_PT_DATA, spec.generation)),
            header: SegmentHeader::default(),
            documents: Documents::new(spec, work.budget() / 8, work)?,
            reported: 0,
            terms: None,
        })
    }

    pub fn add_docs(&mut self, docs: &DocBatch<'_>) -> Result<(), SiftError> {
        if self.terms.is_some() {
            return Err(SiftError::invariant("sift: a document after the first term of a segment"));
        }
        self.documents.add(docs, &mut self.out, self.work)?;
        if self.documents.count - self.reported >= DOCS_PER_REPORT {
            self.reported = self.documents.count;
            self.work.docs_written(self.reported)?;
        }
        Ok(())
    }

    /// Starts a term that at most `df` documents hold.
    pub fn begin_term(&mut self, term: &[u8], df: u64) -> Result<(), SiftError> {
        if !(1..=SIFT_MAX_TERM_BYTES).contains(&term.len()) {
            return Err(SiftError::invariant(format!(
                "sift: a term of {} bytes on its way into a segment",
                term.len()
            )));
        }
        let field = i32::from(term[0]) - i32::from(SIFT_FIELD_BASE);
        let terms = self.terms()?;
        terms.postings.set_field(if (0..SIFT_MAX_FIELDS as i32).contains(&field) { field } else { -1 });
        terms.postings.expected = df;
        terms.term.clear();
        terms.term.extend_from_slice(term);
        self.work.check()
    }

    pub fn add_postings(&mut self, batch: &PostingBatch<'_>) -> Result<(), SiftError> {
        let (records, lengths) = batch.positions.map(|p| (p.records, p.lengths)).unzip();
        self.write_term(None, |postings, out| postings.add(out, batch.keys, batch.tf, batch.lengths, records, lengths))
    }

    /// Adds a posting whose positions are too long to hold. `read` gives them piece by piece and 0 at the end.
    pub fn add_long_posting(&mut self, key: u64, tf: u8, length: u16, read: ReadRecord<'_>) -> Result<(), SiftError> {
        let mut first = vec![0; RECORD_PIECE];
        let len = read(&mut first)?;
        self.write_term(Some(read), |postings, out| postings.add_source(out, key, tf, length, &first[..len]))
    }

    pub fn end_term(&mut self) -> Result<(), SiftError> {
        let meta = self.write_term(None, |postings, out| postings.end_term(out))?;
        let Some(terms) = &mut self.terms else {
            return Err(SiftError::invariant("sift: a term ends before it began"));
        };
        let inline = meta.flags & SIFT_TERM_INLINE != 0 && meta.flags & SIFT_TERM_POS != 0;
        let positions = if inline { &terms.postings.inline_pos_buf[..meta.pos_len as usize] } else { &[] };
        let stored = DecodedTermMeta {
            df: meta.df,
            post_off: meta.post_off,
            post_len: meta.post_len,
            codec_len: meta.codec_len,
            nnib: meta.nnib,
            pos_len: meta.pos_len,
            inline_pos_off: None,
            inline_keys: meta.inline_keys,
            inline_tf: meta.inline_tf,
            flags: meta.flags,
            max_bound: meta.max_bound,
        };
        terms.dictionary.add(&terms.term, &stored, positions)
    }

    /// Returns the entry of the segment for the directory of the index, and the sink.
    pub fn finish(mut self) -> Result<(CSiftSegEntry, K), SiftError> {
        self.terms()?;
        let Self { spec, out: mut stream, mut header, documents, terms: Some(terms), .. } = self else {
            return Err(no_terms());
        };
        header.postings.len = stream.tell() - header.postings.off;
        let slots = terms.dictionary.finish(&mut stream, &mut header)?;
        let (extents, mut sink) = stream.finish_into_sink()?;

        let superblocks = header.sb_hi - header.sb_lo + 1;
        let live = match documents.live() {
            None => write_rank_rows(&mut sink, spec.generation, superblocks, documents.count)?,
            Some(live) => {
                let with_fields = spec.format >= SIFT_SEGFMT_FIELDLIVE && spec.fields > 0;
                let (mut ends, mut rows) = (read_all(&live.ends)?, read_all(&live.rows)?);
                write_region_rows(&mut sink, spec.generation, superblocks, slots, with_fields, &mut ends, &mut rows)?
            }
        };
        (header.live_first, header.live_npages) = (live.start, live.nblocks);
        header.extents = extents.iter().map(|e| CSiftExtent { start: e.start, nblocks: e.nblocks }).collect();
        let blocks = extents.iter().map(|extent| u64::from(extent.nblocks)).sum::<u64>() + u64::from(live.nblocks) + 1;
        let entry = CSiftSegEntry {
            generation: spec.generation,
            kind: SIFT_SEG_IMMUTABLE,
            format: spec.format,
            flags: if spec.positions { SIFT_SEG_POSITIONS } else { 0 },
            header_blk: write_header(&mut sink, &header)?,
            sb_lo: header.sb_lo,
            sb_hi: header.sb_hi,
            ndocs: header.ndocs,
            sum_dl: header.sum_dl,
            bytes: blocks * sift_abi::pg::BLCKSZ as u64,
            ..CSiftSegEntry::default()
        };
        Ok((entry, sink))
    }

    fn write_term<'r, T>(
        &mut self,
        record: Option<ReadRecord<'r>>,
        write: impl FnOnce(&mut PostwDriver, &mut TermOut<'_, 'r, StreamWriter<K>, W>) -> Result<T, SiftError>,
    ) -> Result<T, SiftError> {
        let Some(terms) = &mut self.terms else {
            return Err(SiftError::invariant("sift: postings before the first term of a segment"));
        };
        let out = &mut TermOut {
            out: &mut self.out,
            work: self.work,
            spools: &mut terms.spools,
            record,
            blob_max: self.spec.limits.blob_max,
        };
        write(&mut terms.postings, out)
    }

    /// Ends the documents before the first term.
    fn terms(&mut self) -> Result<&mut Terms<W>, SiftError> {
        if self.terms.is_none() {
            self.documents.finish(&mut self.out, self.work)?;
            let start = self.out.tell();
            self.work.docs_written(self.documents.count)?;
            let (average, of_fields) = self.documents.averages();
            self.header = SegmentHeader {
                generation: self.spec.generation,
                ndocs: self.documents.count,
                sum_dl: self.documents.length,
                avgdl_ref: average,
                sb_lo: self.documents.first,
                sb_hi: self.documents.last_superblock(),
                docmap: CSiftSectionRef { off: 0, len: start },
                postings: CSiftSectionRef { off: start, len: 0 },
                ..SegmentHeader::default()
            };
            let of_fields = if self.spec.format >= SIFT_SEGFMT_FIELDLIVE { of_fields } else { [0.0; SIFT_MAX_FIELDS] };
            self.terms = Some(Terms {
                postings: self.postings(average, of_fields),
                spools: TermSpools::default(),
                dictionary: Dictionary::new(
                    self.spec.format,
                    start,
                    self.work.budget() / 8,
                    self.spec.limits,
                    self.work,
                )?,
                term: Vec::new(),
            });
        }
        self.terms.as_mut().ok_or_else(no_terms)
    }

    fn postings(&self, average: f32, of_fields: [f32; SIFT_MAX_FIELDS]) -> PostwDriver {
        let SegmentSpec { k1, b, format, limits, .. } = self.spec;
        let mut postings = PostwDriver::new(true, k1, b, average, of_fields, limits.grouped_min_df);
        postings.enable_spool(self.work.budget() / 8);
        postings.ctype = if format >= SIFT_SEGFMT_PACKED { ContainerType::Packed } else { ContainerType::Auto };
        postings.posblk = format >= SIFT_SEGFMT_POSBLK;
        postings.fmt64 = format >= SIFT_SEGFMT_F21;
        postings.fmt11 = format >= SIFT_SEGFMT_FMT11;
        postings
    }
}

fn no_terms() -> SiftError {
    SiftError::invariant("sift: a segment whose terms were not started")
}

fn write_header<K: PageSink>(sink: &mut K, header: &SegmentHeader) -> Result<u32, SiftError> {
    let bytes = header.encode()?;
    let Extent { start, .. } = sink.reserve(1, 1)?;
    let mut page = sink.new_page()?;
    init_page(&mut page, PageId::new(SIFT_PT_SEGHEADER, header.generation));
    page[HEADER_AT..][..bytes.len()].copy_from_slice(&bytes);
    set_used(&mut page, bytes.len())?;
    sink.write(BlockNo::new(start), page)?;
    sink.flush()?;
    Ok(start)
}
