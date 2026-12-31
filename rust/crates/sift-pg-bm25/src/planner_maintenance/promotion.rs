use super::budget::Budget;
use super::host;
use super::open_segment::TextSegment;
use super::pg_syms::{pg_try, vacuum_delay_point};
use super::wread::WbufReader;
use crate::analyze::RsAnalyzer;
use crate::bm25::{
    sift_lane_extents, sift_lane_flag_sealed, sift_maint_replace, sift_mem_budget_bytes, sift_mem_maint_kb,
    sift_store_meta_has_flag, sift_store_new_gen, sift_wt_expect, sift_wt_finish,
};
use crate::consts::{SIFT_SEG_POSITIONS, SIFT_WBUF_FORMAT_POS};
use crate::dispatch::live::index_analyzer_config;
use crate::guard::opt_slice;
use crate::host::unwrap_or_raise;
use crate::index_access::host::system::bm25a_testing_knob;
use crate::index_access::row_texts::{KNOB_NO_HEAP_POSITIONS, RowTexts};
use crate::index_access::sorted_docs::{SortedDocs, sort_docs};
use crate::index_access::{check_interrupts, in_context};
use crate::inv_api::{
    CSiftInvBuf, inv_add, sift_inv_create, sift_inv_empty, sift_inv_f21, sift_inv_fields, sift_inv_fits, sift_inv_full,
    sift_inv_small_doc, sift_inv_spill, sift_inv_write,
};
use crate::inv_driver::RowAttributes;
use crate::runs::CSiftRun;
use crate::runs::entry::sift_runs_write;
use crate::runs::segs_api::sift_run_from_segment;
use crate::seg_abi::{CSiftScoreRef, CSiftSegSink};
use crate::text_index::TextIndex;
use crate::{SiftSegEntry, SiftTermFreq};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostWriteTarget;
use sift_abi::pg::BLCKSZ;
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::wbuf_pack::pack_sorted_doc;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SIFT_BUDGET_MAINT_MEM, SIFT_META_BM25_64BIT};
use sift_pg_base::pg::{McxtRef, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg;

pub(super) fn now() -> i64 {
    // SAFETY: reads the clock.
    unsafe { pg::GetCurrentTimestamp() }
}

/// The parameters of the score that `index` stores bounds for.
pub(super) fn score_ref(index: &TextIndex) -> CSiftScoreRef {
    let options = host::score_options(index);
    CSiftScoreRef { k1: options.k1, b: options.b, avgdl: 0.0, avgdl_ref: [0.0; SIFT_MAX_FIELDS] }
}

/// Documents gathered in memory and the sorted runs that they went to when it was full.
struct GatheredDocs<'cx> {
    inv: *mut CSiftInvBuf,
    runs: Vec<*mut CSiftRun>,
    cx: McxtRef<'cx>,
}

impl<'cx> GatheredDocs<'cx> {
    fn new(index: &TextIndex, budget: usize, cx: McxtRef<'cx>, positions: bool) -> Result<Self, SiftError> {
        // SAFETY: the index is open.
        let fields = unsafe { index_analyzer_config(index.as_ptr()) }?.nfields;
        // SAFETY: the buffer lives in `cx`.
        let inv = pg_try(|| unsafe {
            let inv = sift_inv_create(budget, cx.as_ptr(), positions);
            sift_inv_f21(inv, sift_store_meta_has_flag(index.as_ptr(), SIFT_META_BM25_64BIT));
            if fields > 0 {
                sift_inv_fields(inv, c_int::from(fields));
            }
            inv
        })?;
        Ok(Self { inv, runs: Vec::new(), cx })
    }

    fn is_empty(&self) -> bool {
        // SAFETY: the buffer lives as long as `cx`.
        unsafe { sift_inv_empty(self.inv) }
    }

    /// # Safety
    /// Raises an error: call it in a guard.
    unsafe fn spill(&mut self) {
        // SAFETY: the buffer lives as long as `cx`.
        let run = unsafe { sift_inv_spill(self.inv) };
        self.runs.push(run);
    }

    /// Adds a document. A large one that was read from the table goes to a buffer that has room for it.
    ///
    /// # Safety
    /// As [`Self::spill`].
    unsafe fn add(&mut self, key: u64, terms: &mut [SiftTermFreq<'_>], dl: u32, text_len: Option<usize>) {
        // SAFETY: as above.
        unsafe {
            if let Some(length) = text_len
                && length >= sift_inv_small_doc(&*self.inv)
                && !self.is_empty()
                && !sift_inv_fits(self.inv, terms.len() as c_int, length)
            {
                self.spill();
            }
            unwrap_or_raise(inv_add(self.inv, key, terms, dl, RowAttributes::default(), false));
        }
    }

    /// # Safety
    /// As [`Self::spill`].
    unsafe fn spill_when_full(&mut self) {
        // SAFETY: as above.
        unsafe {
            if sift_inv_full(self.inv) {
                self.spill();
            }
        }
    }

    /// Adds the documents of `seg` as they are.
    fn add_segment(&mut self, seg: &TextSegment<'_>, score: &CSiftScoreRef) -> Result<(), SiftError> {
        // SAFETY: the segment is open.
        let run = pg_try(|| unsafe { sift_run_from_segment(seg.as_ptr(), score, self.cx.as_ptr()) })?;
        self.runs.extend((!run.is_null()).then_some(run));
        Ok(())
    }

    /// Writes a segment; `None` when there is no document.
    fn write(
        &mut self,
        index: &TextIndex,
        writer: &HostWriteTarget,
        score: &CSiftScoreRef,
    ) -> Result<Option<SiftSegEntry>, SiftError> {
        let empty = self.is_empty();
        if self.runs.is_empty() && empty {
            return Ok(None);
        }
        let mut written = SiftSegEntry::default();
        // SAFETY: the buffer and the runs live as long as `cx`.
        pg_try(|| unsafe {
            if self.runs.is_empty() {
                let generation = sift_store_new_gen(index.as_ptr());
                sift_inv_write(self.inv, writer.as_ptr(), generation, score, &mut written);
                return;
            }
            if !empty {
                self.spill();
            }
            let (list, count) = (self.runs.as_mut_ptr(), self.runs.len() as c_int);
            sift_runs_write(list, count, writer.as_ptr(), sift_store_new_gen(index.as_ptr()), score, &mut written);
        })?;
        Ok(Some(written))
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
fn gather<'cx>(
    index: &TextIndex,
    docs: &mut SortedDocs<'_>,
    mut texts: Option<&mut RowTexts<'_>>,
    stored: bool,
    cx: McxtRef<'cx>,
) -> Result<GatheredDocs<'cx>, SiftError> {
    let mut prefixes = if stored || texts.is_none() {
        // SAFETY: the index is open.
        let config = unsafe { index_analyzer_config(index.as_ptr()) }?;
        (config.prefix_len > 0).then(|| RsAnalyzer::open(config)).transpose()?
    } else {
        None
    };
    let (space, memory) = (docs.space(), sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
    let left = if space.quick { memory - (memory - memory / 4).min(space.kb as usize * 1024) } else { memory / 2 };
    let mut runs = GatheredDocs::new(index, left, cx, texts.is_some() || stored)?;
    pg_try(|| {
        loop {
            if let Some(texts) = texts.as_mut().filter(|_| !stored) {
                unwrap_or_raise(texts.prime(docs));
            }
            let Some(doc) = unwrap_or_raise(docs.next()) else { break };
            unwrap_or_raise(check_interrupts());
            let (key, mut terms, mut dl, mut text_len) = (doc.key, doc.terms, u32::from(doc.dl), None);
            if let Some(texts) = &mut texts {
                if stored {
                    if !unwrap_or_raise(texts.exists(key)) {
                        continue;
                    }
                } else {
                    let Some(row) = unwrap_or_raise(texts.terms(key)) else { continue };
                    (terms, dl, text_len) = (row.terms, row.dl, Some(row.text_len));
                }
            }
            if let Some(prefixes) = &mut prefixes {
                terms = unwrap_or_raise(prefixes.expand_prefixes(terms));
            }
            // SAFETY: the guard is around this loop.
            unsafe { runs.add(key, terms, dl, text_len) };
            if let Some(texts) = texts.as_mut().filter(|_| text_len.is_some()) {
                texts.reset_analyzer();
            }
            // SAFETY: as above.
            unsafe { runs.spill_when_full() };
            if let Some(prefixes) = &mut prefixes {
                prefixes.reset();
            }
        }
    })?;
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
            sift_lane_flag_sealed(index.as_ptr(), entry);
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
            && bm25a_testing_knob(KNOB_NO_HEAP_POSITIONS) == 0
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
        let written = runs.write(index, writer, &score_ref(index))?;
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

struct Healer<'h, 'a, 'cx> {
    texts: &'h mut RowTexts<'a>,
    runs: &'h mut GatheredDocs<'cx>,
}

unsafe extern "C" fn heal_docs_cb(arg: *mut c_void, keys: *const u64, _dl: *const u16, _fdl: *const u16, n: c_int) {
    // SAFETY: `heal` passes its healer, and the stream `n` keys.
    unsafe {
        let Healer { texts, runs } = &mut *arg.cast::<Healer<'_, '_, '_>>();
        for &key in opt_slice(keys, n.max(0) as usize) {
            unwrap_or_raise(check_interrupts());
            let Some(row) = unwrap_or_raise(texts.terms(key)) else { continue };
            runs.add(key, row.terms, row.dl, Some(row.text_len));
            texts.reset_analyzer();
            runs.spill_when_full();
        }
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
    let mut runs = GatheredDocs::new(index, half, cx, true)?;
    for entry in inputs {
        let mut seg = TextSegment::open(index, entry, cx, true)?;
        if (entry.flags & SIFT_SEG_POSITIONS) != 0 {
            runs.add_segment(&seg, score)?;
            continue;
        }
        let mut sink = CSiftSegSink::new_zeroed();
        sink.docs = Some(heal_docs_cb);
        let mut healer = Healer { texts: &mut texts, runs: &mut runs };
        // SAFETY: the function of the sink takes a healer.
        unsafe { seg.stream(half, &sink, (&raw mut healer).cast()) }?;
        if !runs.is_empty() {
            // SAFETY: in a guard.
            pg_try(|| unsafe { runs.spill() })?;
        }
    }
    texts.close()?;
    runs.write(index, writer, score)
}
