use super::Request;
use super::buffered::BufferedValues;
use super::counts::Sums;
use super::search::{IndexState, PageRows, SearchPlan};
use super::stats::{self, Stat};
use crate::chunk::sift_grp_and_count;
use crate::consts::LIMIT_FACET_CHUNK_SBS;
use crate::dict::DictIter;
use crate::dispatch::seg::{seg_read_header, seg_sr_release};
use crate::host::{pg_pfree, unwrap_or_raise};
use crate::index_access::child_context;
use crate::index_access::host::system::{
    bm25a_limit, bm25a_mcxt_mem_allocated, bm25a_phase_visit, bm25a_rel_nblocks_try,
};
use crate::index_access::visible_rows::VisibleRows;
use crate::index_access::{check_interrupts, pack_tid};
use crate::liveness::seg_page_live_rs;
use crate::posting_api::{sift_post_cursor, sift_post_open};
use crate::seg_abi::{CSiftDocChunk, CSiftSegment, SIFT_SEG_DIRTY, SIFT_TERM_INLINE};
use crate::seg_api::sift_seg_open;
use crate::segment::{seg_docs_next_rs, sift_seg_close};
use crate::{SiftCur, SiftTermInfo};
use core::ffi::c_int;
use core::marker::PhantomData;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_bm25::facet_driver::{FacetChunkState, LiveView, ViewRef, merge_facet_dicts};
use sift_bm25::facet_logic::{forward_dict_threshold, qsb_lower_bound};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtRef, PgMemCtx, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;

const VISIT_FACET_RESULTS: c_int = 4;
const VISIT_COUNT_FORWARD: c_int = 5;
const VISIT_COUNT_DICT: c_int = 6;
const VISIT_OPEN_STREAMS: c_int = 7;

/// A segment of the keyword index, and the term that it stands at.
struct Segment<'a> {
    segment: *mut CSiftSegment,
    dirty: bool,
    docs: CSiftDocChunk,
    terms: Option<DictIter>,
    info: SiftTermInfo,
    context: PhantomData<McxtRef<'a>>,
}

struct Segments<'a> {
    open: Vec<Segment<'a>>,
    scratch: PgMemCtx<'a>,
    work_mem: usize,
}

type View = (Option<LiveView>, bool, usize);

impl Drop for Segment<'_> {
    fn drop(&mut self) {
        // SAFETY: this value owns the segment.
        unsafe { sift_seg_close(self.segment) };
    }
}

impl Segment<'_> {
    fn release(&mut self) {
        // SAFETY: this value owns the segment, and nothing points into its pages any more.
        unsafe { seg_sr_release(&raw mut (*self.segment).sr) };
    }

    /// Tells if the superblock has deleted rows, or `None` when the segment has no rows there.
    fn has_deleted(&mut self, superblock: u32) -> Result<Option<bool>, SiftError> {
        // SAFETY: this value owns the segment.
        let found = unsafe { seg_docs_next_rs(&mut *self.segment, superblock, &mut self.docs) }?;
        Ok((found && self.docs.sb == superblock).then_some(self.docs.dirty))
    }

    /// The live rows of a page of the superblock that [`Self::has_deleted`] found.
    fn live_rows(&mut self, page: usize) -> Result<PageRows, SiftError> {
        let mut live = PageRows::default();
        // SAFETY: this value owns the segment, and the rows of a page fit.
        unsafe { seg_page_live_rs(&mut *self.segment, &self.docs, page, core::ptr::from_mut(&mut live).cast()) }?;
        Ok(live)
    }

    /// Moves to the next term.
    fn next_term(&mut self) -> Result<Option<Vec<u8>>, SiftError> {
        // SAFETY: this value owns the segment, and no other borrow of its dictionary is live.
        let dictionary = unsafe { (*self.segment).dict_mut() };
        let terms = match &mut self.terms {
            Some(terms) => terms,
            None => self.terms.insert(dictionary.iter(None)?),
        };
        let next = terms.advance(dictionary, None, None)?.map(|(term, info)| {
            self.info = info;
            term.to_vec()
        });
        self.release();
        stats::add(Stat::Terms, u64::from(next.is_some()));
        Ok(next)
    }
}

fn group_of(rows: &FacetChunkState, view: ViewRef) -> Option<SiftGrp> {
    let (superblock, pages, rows) = match view {
        ViewRef::Empty => return None,
        ViewRef::Query(i) => (rows.qsb[i].sb, rows.qsb[i].pages, rows.query_rows_for(i)),
        ViewRef::Filtered(segment, i) => {
            let view = rows.views[segment][i].as_ref()?;
            (view.sb, view.pages, &view.rows[..])
        }
    };
    Some(SiftGrp { gid: superblock, w: 64, base: 0, n: 0, pages, off: rows.as_ptr().cast() })
}

impl<'a> Segments<'a> {
    fn open(state: &'a IndexState<'_>, work_mem: usize, cx: McxtRef<'a>) -> Result<Self, SiftError> {
        let mut segments = Self { open: Vec::new(), scratch: child_context(cx, c"sift facet value")?, work_mem };
        for entry in state.segments().iter().filter(|entry| entry.kind == SIFT_SEG_IMMUTABLE) {
            // SAFETY: the state keeps the index open for `'a`.
            let segment = guard(|| unsafe { sift_seg_open(state.get().index, entry, cx.as_ptr()) })?;
            segments.open.push(Segment {
                segment,
                dirty: entry.flags & SIFT_SEG_DIRTY != 0,
                docs: CSiftDocChunk::new_zeroed(),
                terms: None,
                info: SiftTermInfo::default(),
                context: PhantomData,
            });
        }
        Ok(segments)
    }

    /// The matches of the superblock `i` that are live in a segment.
    fn view(&mut self, rows: &mut FacetChunkState, at: usize, i: usize, trims: bool) -> Result<View, SiftError> {
        let segment = &mut self.open[at];
        let view = rows.build_live_view(segment, i, self.work_mem, trims, Segment::has_deleted, Segment::live_rows);
        segment.release();
        let view = view?;
        if !trims && view.0.is_some() {
            super::check_memory(rows.mem_bytes(), self.work_mem)?;
        }
        Ok(view)
    }

    fn count_postings(&mut self, rows: &mut FacetChunkState, at: usize) -> Result<i64, SiftError> {
        let (segment, scratch) = (&self.open[at], self.scratch.mcxt().as_ptr());
        // SAFETY: the segment stays open, and the cursor lives until the scratch context is reset.
        let cursor: *mut SiftCur = guard(|| unsafe {
            sift_post_cursor(sift_post_open(&raw mut (*segment.segment).sr, &raw const segment.info, scratch))
        })?;
        // SAFETY: as above, and the groups live until the cursor moves.
        let count = guard(|| unsafe {
            let (mut count, mut i) = (0, 0);
            while let (Some(entry), Some(seek)) = (rows.qsb.get(i), (*cursor).seek) {
                unwrap_or_raise(check_interrupts());
                let superblock = entry.sb;
                let Some(group) = seek(cursor, superblock).as_ref() else { break };
                if group.gid > superblock {
                    i = qsb_lower_bound(&rows.qsb, i + 1, group.gid);
                    continue;
                }
                let view = rows.resolve_view(at, i, |rows, at, i| {
                    self.view(rows, at, i, false).map(|(view, unchanged, _)| (view, unchanged))
                });
                if let Some(matches) = group_of(rows, unwrap_or_raise(view)) {
                    count += sift_grp_and_count(&raw const matches, group) as i64;
                }
                i += 1;
            }
            count
        })?;
        self.open[at].release();
        self.scratch.reset()?;
        Ok(count)
    }

    /// How many matches have the term that a segment stands at.
    fn count(&mut self, rows: &mut FacetChunkState, at: usize) -> Result<i64, SiftError> {
        check_interrupts()?;
        let info = self.open[at].info;
        if info.flags & SIFT_TERM_INLINE == 0 {
            return self.count_postings(rows, at);
        }
        let keys = info.inline_keys.get(..info.df as usize).unwrap_or(&info.inline_keys);
        rows.count_inline(at, keys, |rows, at, i| {
            self.view(rows, at, i, false).map(|(view, unchanged, _)| (view, unchanged))
        })
    }
}

/// Counts the values of the matches in the keyword index, in pieces that fit into the memory.
struct PostingCounter<'a> {
    request: &'a Request<'a>,
    cx: McxtRef<'a>,
    work_mem: usize,
    sort_kb: i32,
    rows: FacetChunkState,
    buffered: BufferedValues<'a>,
    sums: Sums<'a>,
}

impl<'a> PostingCounter<'a> {
    fn note_memory(&self) {
        // SAFETY: the context is live.
        let bytes = unsafe { bm25a_mcxt_mem_allocated(self.cx.as_ptr(), true) } + self.rows.mem_bytes();
        stats::raise_to(Stat::PeakBytes, bytes as u64);
    }

    /// Reads the matches from the superblock `first` on until the memory is full, and tells how many they are.
    fn collect(&mut self, plan: &SearchPlan<'_>, first: u32) -> Result<i64, SiftError> {
        let cx = child_context(self.cx, c"sift facet collect")?;
        let superblocks = bm25a_limit(LIMIT_FACET_CHUNK_SBS, u64::from(u32::MAX)) as u32;
        let (mut rows, work_mem) = (FacetChunkState::default(), self.work_mem);
        let found = plan.run(self.request.relations, first, cx.mcxt(), &mut |block, page| {
            if !rows.add_page(block, *page, superblocks, work_mem) {
                return Ok(false);
            }
            super::check_memory(rows.mem_bytes(), work_mem)?;
            Ok(true)
        })?;
        self.rows = rows;
        self.note_memory();
        Ok(if self.rows.chunk_cut { self.rows.recompute_total() } else { found })
    }

    /// Tells if it costs less to read the matches than the dictionaries.
    fn reads_rows(&self, values: &IndexState<'_>, first: u32, matches: i64) -> Result<bool, SiftError> {
        let (rows, relations) = (&self.rows, self.request.relations);
        // SAFETY: the table is open.
        let blocks = if rows.chunk_cut { unsafe { bm25a_rel_nblocks_try(relations.table()) }? } else { 0 };
        let start = rows.qsb.first().map_or(0, |entry| entry.sb);
        let (superblocks, end) = (rows.qsb.len() as i64, rows.cutoff_sb);
        let most = forward_dict_threshold(rows.chunk_cut, superblocks, start, end, first, blocks.into(), matches);
        let mut terms = 0;
        for entry in values.segments().iter().filter(|entry| entry.kind == SIFT_SEG_IMMUTABLE) {
            // SAFETY: the index is open, and the header is a copy that is freed here.
            unsafe {
                let header = seg_read_header(relations.values(), entry)?;
                terms += (*header).nterms;
                pg_pfree(header);
            }
            if terms > most {
                break;
            }
        }
        Ok(most < terms)
    }

    fn count_rows(&mut self, values: &IndexState<'_>, cx: McxtRef<'_>) -> Result<(), SiftError> {
        bm25a_phase_visit(VISIT_COUNT_FORWARD);
        let (relations, mut analyzer) = (self.request.relations, values.analyzer()?);
        // SAFETY: the relations stay open, and the function that asks has an active snapshot.
        let mut visible = unsafe { VisibleRows::open(relations.table(), Some(relations.values()), None, cx) }?;
        let sums = &mut self.sums;
        self.rows.walk_tids(|block, offset| {
            check_interrupts()?;
            let Some(document) = visible.document(pack_tid(block, offset))? else {
                return Ok(());
            };
            match analyzer.value(document.bytes(), document.context())? {
                Some(value) => sums.add(value, 1),
                None => Ok(()),
            }
        })?;
        Ok(visible.close()?)
    }

    fn count_terms(&mut self, values: &IndexState<'_>, segments: &mut Segments<'_>) -> Result<(), SiftError> {
        bm25a_phase_visit(VISIT_COUNT_DICT);
        stats::add(Stat::DictionaryChunks, 1);
        let Self { rows, sums, buffered, .. } = self;
        if segments.open.len() < values.segments().len() {
            let end = if rows.chunk_cut { rows.cutoff_sb } else { u32::MAX };
            buffered.visit_before(values, end, self.sort_kb, self.cx, &mut |row, value| {
                if !rows.query_has_key(row) {
                    return Ok(());
                }
                sums.start(true, 0)?;
                sums.add(value, 1)
            })?;
        }
        sums.start(false, 0)?;
        bm25a_phase_visit(VISIT_OPEN_STREAMS);
        let count = segments.open.len();
        merge_facet_dicts(
            segments,
            count,
            |segments, at| segments.open[at].next_term(),
            |segments, at| segments.count(rows, at),
            |value, count| sums.add(value, count),
        )
    }

    /// Counts the matches that were collected, and returns how many they are.
    fn count(&mut self, values: &IndexState<'_>, first: u32, mut matches: i64) -> Result<i64, SiftError> {
        let cx = child_context(self.cx, c"sift facet chunk")?;
        let mut segments = None;
        if !self.reads_rows(values, first, matches)? {
            let mut opened = Segments::open(values, self.work_mem, cx.mcxt())?;
            let dirty: Vec<bool> = opened.open.iter().map(|segment| segment.dirty).collect();
            let view = |rows: &mut _, at, i, trims| opened.view(rows, at, i, trims);
            if let Some(more) = self.rows.prepare_segments(&dirty, self.work_mem, view)? {
                super::check_memory(self.rows.mem_bytes() + more, self.work_mem)?;
            }
            if self.rows.chunk_cut {
                matches = self.rows.recompute_total();
            }
            segments = Some(opened);
        }
        let opened = segments.as_ref().map_or(0, |segments| segments.open.len());
        let cut_again = segments.is_some() && self.rows.chunk_cut && !self.rows.qsb.is_empty();
        let reads_rows = segments.is_none() || (cut_again && self.reads_rows(values, first, matches)?);
        if reads_rows || self.rows.chunk_cut {
            let buffers = self.rows.chunk_cut && opened < values.segments().len();
            self.sums.start(true, if buffers { self.sort_kb } else { 0 })?;
        }
        stats::add(Stat::Chunks, 1);
        stats::add(Stat::Superblocks, self.rows.qsb.len() as u64);
        match segments.as_mut().filter(|_| !reads_rows) {
            Some(segments) => self.count_terms(values, segments)?,
            None => self.count_rows(values, cx.mcxt())?,
        }
        self.note_memory();
        Ok(matches)
    }
}

/// Counts the values of the rows that match in the keyword index.
pub(super) fn count(request: &Request<'_>, cx: McxtRef<'_>) -> Result<(), SiftError> {
    bm25a_phase_visit(VISIT_FACET_RESULTS);
    let relations = request.relations;
    let searched = IndexState::of_searched(relations, cx)?;
    let plan = searched.plan(request.query)?;
    relations.lock_reads()?;
    stats::add(Stat::Binds, 1);
    let mut counter = PostingCounter {
        request,
        cx,
        work_mem: request.work_mem_kb as usize,
        sort_kb: crate::bm25::sift_mem_sort_kb(256.min(request.work_mem_kb / 4)),
        rows: FacetChunkState::default(),
        buffered: BufferedValues::default(),
        sums: Sums::new(request, cx),
    };
    let (mut first, mut total) = (0, 0);
    let mut matches = counter.collect(&plan, first)?;
    if matches == 0 {
        return Ok(());
    }
    let values = IndexState::of_values(relations, cx)?;
    while matches > 0 {
        total += counter.count(&values, first, matches)?;
        if !counter.rows.chunk_cut {
            break;
        }
        if counter.rows.cutoff_sb <= first {
            return Err(SiftError::invariant(format!("sift.facets chunk made no progress at sb {first}")));
        }
        first = counter.rows.cutoff_sb;
        matches = counter.collect(&plan, first)?;
    }
    counter.sums.finish(total)
}
