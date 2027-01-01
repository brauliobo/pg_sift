use super::pg_syms::pg_try;
use crate::SiftSegEntry;
#[cfg(feature = "testing")]
use crate::SiftTermInfo;
use crate::seg_abi::OffsetMask;

use crate::dispatch::live::seg_live_ndead;
use crate::dispatch::pg_pfree;
use crate::dispatch::seg::seg_read_header;
#[cfg(feature = "testing")]
use crate::dispatch::seg::seg_sr_read;
#[cfg(feature = "testing")]
use crate::liveness::seg_lookup_rs;
use crate::liveness::{bulkdelete, live_docs, refresh_dead, seg_page_live_rs};
use crate::livestream::{sift_rs_r3_seg_live_stats, stream_segment};
#[cfg(feature = "testing")]
use crate::seg_abi::{CSiftAttrBlock, SIFT_BLK_PAGES};
use crate::seg_abi::{CSiftDocChunk, CSiftLive, CSiftScoreRef, CSiftSegHeaderData, CSiftSegment};
#[cfg(feature = "testing")]
use crate::segment::{attr_ncols, block_attr, seg_page_rs};
use crate::segment::{open_segment, seg_docs_next_rs, sift_seg_close};
use crate::text_index::TextIndex;
use crate::walk_api::{CSiftSegStats, SiftWalkVisitFn, sift_seg_walk};
#[cfg(feature = "testing")]
use core::ffi::c_int;

use core::marker::PhantomData;
use core::ptr::NonNull;
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::sys::pg::BufferAccessStrategyData;
use sift_pg_base::zero::FromZeros;

/// An immutable segment open for reading. Its memory belongs to the context that it was opened in.
#[derive(Debug)]
pub(crate) struct TextSegment<'cx> {
    seg: NonNull<CSiftSegment>,
    home: PhantomData<(&'cx TextIndex, McxtRef<'cx>)>,
}

impl<'cx> TextSegment<'cx> {
    /// `once` keeps what is read out of the cache of segments.
    pub(crate) fn open(
        index: &'cx TextIndex,
        entry: &SiftSegEntry,
        cx: McxtRef<'cx>,
        once: bool,
    ) -> Result<Self, SiftError> {
        let seg = NonNull::from(unsafe { open_segment(index, entry, cx, once)? });
        Ok(Self { seg, home: PhantomData })
    }

    pub(crate) fn segment(&mut self) -> &mut CSiftSegment {
        unsafe { self.seg.as_mut() }
    }

    pub(crate) const fn entry(&self) -> &SiftSegEntry {
        // SAFETY: the segment lives as long as this owner.
        unsafe { &(*self.seg.as_ptr()).entry }
    }

    pub(crate) const fn header(&self) -> &CSiftSegHeaderData {
        // SAFETY: as above; an open segment has its header.
        unsafe { (*self.seg.as_ptr()).header() }
    }

    /// Reads the pages through `strategy`.
    ///
    /// # Safety
    /// `strategy` must be null or live as long as the segment.
    pub(crate) unsafe fn read_through(
        &mut self,
        strategy: Option<sift_pg_base::pg::borrow::PgRef<'_, BufferAccessStrategyData>>,
    ) {
        // SAFETY: this owner has the only reference.
        unsafe { (*self.seg.as_ptr()).sr.bas = sift_pg_base::pg::borrow::PgRefOpt::as_ptr(strategy).cast() }
    }

    /// Gives back buffers and pages that the segment holds. It can be read again.
    pub(crate) fn release(&mut self) {
        // SAFETY: the segment is open, and this owner has the only reference.
        unsafe { sift_seg_close(self.seg.as_mut()) }
    }

    pub(crate) fn live_docs(&mut self) -> Result<u64, SiftError> {
        unsafe { live_docs(self.seg.as_ref()) }
    }

    /// The live documents and the sum of their lengths.
    pub(crate) fn live_totals(&mut self) -> Result<(u64, u64), SiftError> {
        unsafe { sift_rs_r3_seg_live_stats(self.seg.as_mut()) }
    }

    /// The first group of pages with documents at or after group `sb`.
    pub(crate) fn docs_from(&mut self, sb: u32) -> Result<Option<CSiftDocChunk>, SiftError> {
        let mut docs = CSiftDocChunk::new_zeroed();
        // SAFETY: as in `release`.
        Ok(unsafe { seg_docs_next_rs(self.seg.as_mut(), sb, &mut docs) }?.then_some(docs))
    }

    /// The live rows of a page of `docs`, which this segment returned.
    pub(crate) fn live_rows(&mut self, docs: &CSiftDocChunk, page: usize) -> Result<OffsetMask, SiftError> {
        let mut rows = OffsetMask::default();
        // SAFETY: as in `release`; the function writes one mask.
        unsafe { seg_page_live_rs(self.seg.as_mut(), docs, page, &mut rows) }?;
        Ok(rows)
    }

    /// How many documents of a segment are dead. Reads its header and the count, but does not open it.
    pub(crate) fn dead_docs(index: &TextIndex, entry: &SiftSegEntry) -> Result<u64, SiftError> {
        // SAFETY: the index is open.
        let header = unsafe { seg_read_header(index.as_ptr(), entry) }?;
        // SAFETY: the function returned a header of its own.
        let live = unsafe {
            let h = &*header;
            CSiftLive {
                index: index.as_ptr(),
                seg_gen: entry.seg_gen,
                first: h.live_first,
                npages: h.live_npages,
                nsb: h.sb_hi.wrapping_sub(h.sb_lo).wrapping_add(1),
                nbits: h.ndocs,
            }
        };
        // SAFETY: as above, and nothing refers to it any more.
        unsafe { pg_pfree(header) };
        // SAFETY: the index is open.
        seg_live_ndead(&live)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn lookup(&mut self, term: &[u8]) -> Result<Option<SiftTermInfo>, SiftError> {
        unsafe { seg_lookup_rs(self.seg.as_mut(), term) }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn read(&mut self, offset: u64, length: usize) -> Result<Vec<u8>, SiftError> {
        let mut bytes = vec![0; length];
        // SAFETY: as in `release`; the buffer has `length` bytes.
        unsafe { seg_sr_read(&mut (*self.seg.as_ptr()).sr, offset, &mut bytes) }?;
        Ok(bytes)
    }

    /// How many columns the segment has values of.
    #[cfg(feature = "testing")]
    pub(crate) fn attributes(&mut self) -> Result<c_int, SiftError> {
        unsafe { attr_ncols(self.seg.as_mut()) }
    }

    /// The rows of a page of `docs`, live or dead; `None` when it has none.
    #[cfg(feature = "testing")]
    pub(crate) fn present_rows(&mut self, docs: &CSiftDocChunk, page: usize) -> Result<Option<OffsetMask>, SiftError> {
        let mut rows = OffsetMask::default();
        // SAFETY: as in `live_rows`.
        let found = unsafe { seg_page_rs(self.seg.as_mut(), docs, page, Some(&mut rows)) }?.is_some();
        Ok(found.then_some(rows))
    }

    /// The values of a column in the block of a page.
    #[cfg(feature = "testing")]
    pub(crate) fn page_values(
        &mut self,
        docs: &CSiftDocChunk,
        page: usize,
        column: c_int,
    ) -> Result<CSiftAttrBlock, SiftError> {
        let mut values = CSiftAttrBlock::new_zeroed();
        let (block, want) = ((page / SIFT_BLK_PAGES) as c_int, 1 << (page % SIFT_BLK_PAGES));
        // SAFETY: as in `live_rows`.
        unsafe { block_attr(self.seg.as_mut(), docs, block, want, column, &mut values) }?;
        Ok(values)
    }

    /// Brings the bounds and counts of dead documents up to date.
    pub(crate) fn refresh_dead(&mut self, score: &CSiftScoreRef) -> Result<(), SiftError> {
        // SAFETY: as in `release`.
        unsafe { refresh_dead(self.seg.as_mut(), score) }
    }

    /// Marks the rows dead that VACUUM removes. Returns how many were removed and kept.
    pub(crate) fn bulkdelete(
        &mut self,
        dead: impl FnMut(&mut crate::seg_abi::CItemPointerData) -> Result<bool, SiftError>,
    ) -> Result<crate::liveness::VacuumCounts, SiftError> {
        unsafe { bulkdelete(self.seg.as_mut(), dead) }
    }

    /// Measures the segment; `verify` checks everything that it reads.
    pub(crate) fn measure(&mut self, score: &CSiftScoreRef, verify: bool) -> Result<CSiftSegStats, SiftError> {
        // SAFETY: nothing is called for the terms.
        unsafe { self.walk(score, verify, None, &mut ()) }
    }

    /// As [`Self::measure`], and shows the postings of each term to `visit`.
    ///
    /// # Safety
    /// `visit` must accept `state`.
    pub(crate) unsafe fn walk<T>(
        &mut self,
        score: &CSiftScoreRef,
        verify: bool,
        visit: SiftWalkVisitFn,
        state: &mut T,
    ) -> Result<CSiftSegStats, SiftError> {
        let mut stats = CSiftSegStats::new_zeroed();
        // SAFETY: as in `release`, and the caller's.
        pg_try(|| unsafe { sift_seg_walk(self.segment(), score, verify, &mut stats, visit, state) })?;
        Ok(stats)
    }

    pub(crate) fn stream(
        &mut self,
        budget: usize,
        sink: &mut dyn crate::livestream::SegmentSink,
    ) -> Result<(), SiftError> {
        // SAFETY: this open segment remains exclusively borrowed throughout the scan.
        pg_try(|| unsafe { stream_segment(&mut *self.seg.as_ptr(), budget, sink) })?
    }
}

impl Drop for TextSegment<'_> {
    fn drop(&mut self) {
        self.release();
    }
}
