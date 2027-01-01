use super::budget::Budget;
use super::host;
use super::pg_syms::vacuum_delay_point;
use super::wread::WbufReader;
use crate::analyze::RsAnalyzer;
use crate::bm25::{
    sift_index_pages, sift_lane_extents, sift_lane_flag_sealed, sift_maint_replace, sift_mem_budget_bytes,
    sift_mem_maint_kb, sift_store_meta_has_flag, sift_store_new_gen, sift_wt_expect, sift_wt_finish,
};
use crate::consts::{SIFT_SEG_POSITIONS, SIFT_WBUF_FORMAT_POS};
use crate::dispatch::live::index_analyzer_config;
use crate::guard::opt_slice;
use crate::index_access::row_texts::{KNOB_NO_HEAP_POSITIONS, RowTexts};
use crate::index_access::safe_requests::test_setting;
use crate::index_access::sorted_docs::{SortedDocs, sort_docs};
use crate::index_access::{check_interrupts, in_context};
use crate::inv_driver::buffer_terms;
use crate::seg_abi::CSiftScoreRef;
use crate::text_index::TextIndex;
use crate::write::{BuildSpool, IndexWorkspace, TableColumns, TargetPages, segment_spec};
use crate::{SiftSegEntry, SiftTermFreq};
use core::{mem, ptr};
use sift_abi::HostWriteTarget;
use sift_abi::pg::BLCKSZ;
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::read::{SegmentMeta, SegmentSink, StoredLiveness, stream_documents};
use sift_bm25::segment::batch::{DocBatch, PostingBatch};
use sift_bm25::wbuf_pack::pack_sorted_doc;
use sift_bm25::write::{Added, InvertedBuffer, Run, SegmentSpec, merge_runs};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SIFT_BUDGET_MAINT_MEM, SIFT_META_BM25_64BIT};
use sift_pg_base::pg::pages::Runs;
use sift_pg_base::pg::{McxtRef, guard};
use sift_pg_sys::pg;

pub(super) fn now() -> i64 {
    // SAFETY: reads the clock.
    pg::GetCurrentTimestamp()
}

/// The parameters of the score that `index` stores bounds for.
pub(super) fn score_ref(index: &TextIndex) -> CSiftScoreRef {
    let options = host::score_options(index);
    CSiftScoreRef { k1: options.k1, b: options.b, avgdl: 0.0, avgdl_ref: [0.0; SIFT_MAX_FIELDS] }
}

/// Documents gathered in memory and the sorted runs that they went to when it was full.
struct GatheredDocs<'t> {
    work: IndexWorkspace<'t>,
    fields: usize,
    spec: SegmentSpec,
    buffer: InvertedBuffer,
    runs: Vec<Run<BuildSpool<'t>>>,
}

impl<'t> GatheredDocs<'t> {
    fn new(
        index: &TextIndex,
        budget: usize,
        cx: McxtRef<'t>,
        positions: bool,
        score: &CSiftScoreRef,
    ) -> Result<Self, SiftError> {
        // SAFETY: the index is open.
        let fields = unsafe { index_analyzer_config(index.as_ptr()) }?.nfields.max(0) as usize;
        // SAFETY: the index is open.
        let large = guard(|| unsafe { sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT) })?;
        let work = IndexWorkspace { budget, arena: None, columns: TableColumns::open(index, cx)?, progress: None };
        let attributes = work.layout();
        let spec = segment_spec(0, large, fields, attributes, positions, score.k1, score.b);
        let buffer = InvertedBuffer::new(&SegmentSpec { fields, ..spec }, budget)?;
        Ok(Self { work, fields, spec, buffer, runs: Vec::new() })
    }

    fn spill(&mut self) -> Result<(), SiftError> {
        self.runs.push(self.buffer.spill(&self.work)?);
        Ok(())
    }

    /// Adds a document. The buffer goes to a run first when it has no room for it.
    fn add(&mut self, key: u64, terms: &[SiftTermFreq<'_>], length: u32) -> Result<(), SiftError> {
        let mut terms = buffer_terms(terms);
        while self.buffer.add(key, &mut terms, length)? == Added::Full {
            self.spill()?;
        }
        Ok(())
    }

    /// Adds the live documents of a stored segment as they are.
    fn add_segment(&mut self, index: &TextIndex, entry: &SiftSegEntry) -> Result<(), SiftError> {
        // SAFETY: the index is open, and every pin is dropped before this call returns.
        let pages = sift_index_pages(index).with_runs(Runs::Maintenance);
        let entry = (*entry).into();
        let meta = SegmentMeta::open(pages, &entry)?;
        let mut live = StoredLiveness::new(pages, &meta, &entry)?;
        self.runs.extend(Run::from_segment(pages, &meta, self.fields, &mut live, &self.work)?);
        Ok(())
    }

    /// Writes a segment; `None` when there is no document.
    fn write(&mut self, index: &TextIndex, target: &HostWriteTarget) -> Result<Option<SiftSegEntry>, SiftError> {
        if self.runs.is_empty() && self.buffer.is_empty() {
            return Ok(None);
        }
        // SAFETY: the index is open.
        let generation = guard(|| unsafe { sift_store_new_gen(index.as_ptr()) })?;
        let (spec, pages) = (SegmentSpec { generation, ..self.spec }, TargetPages::new(target));
        let written = if self.runs.is_empty() {
            self.buffer.write(pages, spec, &self.work)
        } else {
            if !self.buffer.is_empty() {
                self.spill()?;
            }
            merge_runs(mem::take(&mut self.runs), pages, spec, &self.work)
        };
        written.map(|(entry, _)| Some(entry.into()))
    }
}

/// Sorts the live documents of a write buffer, and tells if all have positions.
fn sort_buffer<'a>(
    index: &TextIndex,
    sealed: &SiftSegEntry,
    with_terms: bool,
    cx: McxtRef<'a>,
) -> Result<(SortedDocs<'a>, bool), SiftError> {
    let mut docs = WbufReader::open(index, sealed, true)?;
    let mut sort = sort_docs(sift_mem_maint_kb() / 2, cx)?;
    let mut positioned = sealed.format >= SIFT_WBUF_FORMAT_POS as u8;
    let (mut seq, mut packed) = (0u32, Vec::with_capacity(1024));
    while let Some(doc) = docs.next()? {
        if !doc.deleted {
            positioned &= doc.has_pos;
            pack_sorted_doc(&doc, seq, with_terms, &mut packed);
            seq += 1;
            sort.put(&packed)?;
        }
    }
    Ok((SortedDocs::new(sort)?, positioned))
}

/// Gathers the documents in the order of their rows. Those with positions in the write buffer (`stored`)
/// are taken from there, and the others from the text of their row.
fn gather<'t>(
    index: &TextIndex,
    docs: &mut SortedDocs<'_>,
    mut texts: Option<&mut RowTexts<'_>>,
    stored: bool,
    cx: McxtRef<'t>,
) -> Result<GatheredDocs<'t>, SiftError> {
    let mut prefixes = if stored || texts.is_none() {
        // SAFETY: the index is open.
        let config = unsafe { index_analyzer_config(index.as_ptr()) }?;
        (config.prefix_len > 0).then(|| RsAnalyzer::open(config)).transpose()?
    } else {
        None
    };
    let (space, memory) = (docs.space(), sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
    let left = if space.quick { memory - (memory - memory / 4).min(space.kb as usize * 1024) } else { memory / 2 };
    let mut runs = GatheredDocs::new(index, left, cx, texts.is_some() || stored, &score_ref(index))?;
    loop {
        if let Some(texts) = texts.as_mut().filter(|_| !stored) {
            texts.prime(docs)?;
        }
        let Some(doc) = docs.next()? else { break };
        check_interrupts()?;
        let (key, mut terms, mut length) = (doc.key, doc.terms, u32::from(doc.dl));
        if let Some(texts) = &mut texts {
            if stored {
                if !texts.exists(key)? {
                    continue;
                }
            } else {
                let Some(row) = texts.terms(key)? else { continue };
                (terms, length) = (row.terms, row.dl);
            }
        }
        if let Some(prefixes) = &mut prefixes {
            terms = prefixes.expand_prefixes(terms)?;
        }
        runs.add(key, terms, length)?;
        if let Some(texts) = texts.as_mut().filter(|_| !stored) {
            texts.reset_analyzer();
        }
        if let Some(prefixes) = &mut prefixes {
            prefixes.reset();
        }
    }
    Ok(runs)
}

/// Writes the documents of a sealed write buffer as a segment, which takes its place.
pub(super) fn promote(index: &TextIndex, writer: &HostWriteTarget, sealed: &SiftSegEntry) -> Result<(), SiftError> {
    in_context(c"sift promote", true, |cx| {
        let budget = Budget::new(c"bm25_promote", cx)?;
        let entry = ptr::from_ref(sealed).cast();
        // SAFETY: the index is open, and the list of extents lives in `cx`, which is current.
        let (extents, count, bytes) = guard(|| unsafe {
            vacuum_delay_point(false);
            sift_lane_flag_sealed(index, &(*sealed).into(), false);
            let mut count = 0;
            let extents = sift_lane_extents(index.as_ptr(), entry, &mut count);
            let blocks = opt_slice(extents, count.max(0) as usize).iter().map(|extent| u64::from(extent.nblocks));
            let bytes = blocks.sum::<u64>() * BLCKSZ as u64;
            sift_wt_expect(writer.as_ptr(), bytes);
            (extents, count, bytes)
        })?;
        let start = now();
        let memory = sift_mem_maint_kb() as u64 * 1024;
        // SAFETY: reads a setting of this backend.
        let temp_files = unsafe { pg::temp_file_limit };
        let stored = sealed.format >= SIFT_WBUF_FORMAT_POS as u8
            && test_setting(KNOB_NO_HEAP_POSITIONS) == 0
            && (temp_files < 0 || bytes.saturating_mul(2) <= memory / 2);
        let open_texts = |windowed| RowTexts::open(index, true, windowed, cx);
        let (mut docs, mut texts, stored) = if stored {
            let (docs, positioned) = sort_buffer(index, sealed, true, cx)?;
            (docs, open_texts(!positioned)?, positioned)
        } else {
            let texts = open_texts(true)?;
            let (docs, _) = sort_buffer(index, sealed, texts.is_none(), cx)?;
            (docs, texts, false)
        };
        budget.check()?;
        let mut runs = gather(index, &mut docs, texts.as_mut(), stored, cx)?;
        texts.map(RowTexts::close).transpose()?;
        let written = runs.write(index, writer)?;
        budget.check()?;
        drop(docs);
        // SAFETY: the new segment is complete, and nothing reads the write buffer again.
        guard(|| unsafe {
            sift_wt_finish(writer.as_ptr());
            sift_maint_replace(
                index.as_ptr(),
                writer.as_ptr(),
                &sealed.seg_gen,
                1,
                written.as_ref().map_or(ptr::null(), |entry| ptr::from_ref(entry).cast()),
                extents,
                count,
                c"promoted a sealed segment of".as_ptr(),
                start,
                sealed.ndocs as i64,
            );
        })?;
        Ok(())
    })
}

/// Adds the documents of a segment without positions, from the texts of their rows.
struct Healer<'h, 'a, 't> {
    texts: &'h mut RowTexts<'a>,
    runs: &'h mut GatheredDocs<'t>,
}

impl SegmentSink for Healer<'_, '_, '_> {
    fn docs(&mut self, docs: &DocBatch<'_>) -> Result<(), SiftError> {
        for &key in docs.keys {
            check_interrupts()?;
            let Some(row) = self.texts.terms(key)? else { continue };
            self.runs.add(key, row.terms, row.dl)?;
            self.texts.reset_analyzer();
        }
        Ok(())
    }

    fn term(&mut self, _: &[u8], _: u32) -> Result<(), SiftError> {
        Ok(())
    }

    fn postings(&mut self, _: &PostingBatch<'_>) -> Result<(), SiftError> {
        Ok(())
    }
}

/// Merges segments of which some have no positions. Those are read from the texts of the rows.
pub(super) fn heal(
    index: &TextIndex,
    writer: &HostWriteTarget,
    inputs: &[SiftSegEntry],
    mut texts: RowTexts<'_>,
    score: &CSiftScoreRef,
    cx: McxtRef<'_>,
) -> Result<Option<SiftSegEntry>, SiftError> {
    let half = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2;
    let mut runs = GatheredDocs::new(index, half, cx, true, score)?;
    for entry in inputs {
        if (entry.flags & SIFT_SEG_POSITIONS) != 0 {
            runs.add_segment(index, entry)?;
            continue;
        }
        // SAFETY: the index is open, and every pin is dropped before this step ends.
        let pages = sift_index_pages(index).with_runs(Runs::Maintenance);
        let entry = (*entry).into();
        let meta = SegmentMeta::open(pages, &entry)?;
        let mut live = StoredLiveness::new(pages, &meta, &entry)?;
        stream_documents(pages, &meta, &mut live, &mut Healer { texts: &mut texts, runs: &mut runs })?;
        if !runs.buffer.is_empty() {
            runs.spill()?;
        }
    }
    texts.close()?;
    runs.write(index, writer)
}
