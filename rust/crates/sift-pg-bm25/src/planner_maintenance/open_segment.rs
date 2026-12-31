use super::pg_syms::pg_try;
use crate::SiftSegEntry;
#[cfg(feature = "testing")]
use crate::SiftTermInfo;
use crate::bm25::RowIsDead;
use crate::dispatch::live::seg_live_ndead;
use crate::dispatch::pg_pfree;
use crate::dispatch::seg::seg_read_header;
#[cfg(feature = "testing")]
use crate::dispatch::seg::seg_sr_read;
#[cfg(feature = "testing")]
use crate::liveness::seg_lookup_rs;
use crate::liveness::{
    seg_page_live_rs, sift_rs_r3_seg_bulkdelete, sift_rs_r3_seg_live_docs, sift_rs_r3_seg_refresh_dead,
};
use crate::livestream::{sift_rs_r3_seg_live_stats, sift_rs_r3_seg_stream};
#[cfg(feature = "testing")]
use crate::seg_abi::{CSiftAttrBlock, SIFT_BLK_PAGES};
use crate::seg_abi::{CSiftDocChunk, CSiftLive, CSiftScoreRef, CSiftSegHeaderData, CSiftSegSink, CSiftSegment};
use crate::segment::{seg_docs_next_rs, sift_rs_r3_seg_open, sift_seg_close};
#[cfg(feature = "testing")]
use crate::segment::{seg_page_rs, sift_rs_r3_seg_attr_ncols, sift_rs_r3_seg_block_attr};
use crate::text_index::TextIndex;
use crate::walk_api::{CSiftSegStats, SiftWalkVisitFn, sift_seg_walk};
#[cfg(feature = "testing")]
use core::ffi::c_int;
use core::ffi::c_void;
use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use sift_abi::format::SIFT_OFFMASK_WORDS;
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
        let mut seg = ptr::null_mut();
        // SAFETY: the index and the context live for `'cx`.
        unsafe { host_status!(sift_rs_r3_seg_open, index.as_ptr(), entry, cx.as_ptr(), once, &raw mut seg) }?;
        let seg = NonNull::new(seg).ok_or_else(|| SiftError::invariant("a segment did not open"))?;
        Ok(Self { seg, home: PhantomData })
    }

    pub(crate) const fn as_ptr(&self) -> *mut CSiftSegment {
        self.seg.as_ptr()
    }

    pub(crate) const fn entry(&self) -> &SiftSegEntry {
        // SAFETY: the segment lives as long as this owner.
        unsafe { &(*self.as_ptr()).entry }
    }

    pub(crate) const fn header(&self) -> &CSiftSegHeaderData {
        // SAFETY: as above; an open segment has its header.
        unsafe { &*(*self.as_ptr()).hdr }
    }

    /// Reads the pages through `strategy`.
    ///
    /// # Safety
    /// `strategy` must be null or live as long as the segment.
    pub(crate) const unsafe fn read_through(&mut self, strategy: *mut BufferAccessStrategyData) {
        // SAFETY: this owner has the only reference.
        unsafe { (*self.as_ptr()).sr.bas = strategy.cast() }
    }

    /// Gives back buffers and pages that the segment holds. It can be read again.
    pub(crate) fn release(&mut self) {
        // SAFETY: the segment is open, and this owner has the only reference.
        unsafe { sift_seg_close(self.as_ptr()) }
    }

    pub(crate) fn live_docs(&mut self) -> Result<u64, SiftError> {
        let mut docs = 0;
        // SAFETY: as in `release`.
        unsafe { host_status!(sift_rs_r3_seg_live_docs, self.as_ptr(), &raw mut docs) }?;
        Ok(docs)
    }

    /// The live documents and the sum of their lengths.
    pub(crate) fn live_totals(&mut self) -> Result<(u64, u64), SiftError> {
        let (mut docs, mut length) = (0, 0);
        // SAFETY: as in `release`.
        unsafe { host_status!(sift_rs_r3_seg_live_stats, self.as_ptr(), &raw mut docs, &raw mut length) }?;
        Ok((docs, length))
    }

    /// The first group of pages with documents at or after group `sb`.
    pub(crate) fn docs_from(&mut self, sb: u32) -> Result<Option<CSiftDocChunk>, SiftError> {
        let mut docs = CSiftDocChunk::new_zeroed();
        // SAFETY: as in `release`.
        Ok(unsafe { seg_docs_next_rs(self.seg.as_mut(), sb, &mut docs) }?.then_some(docs))
    }

    /// The live rows of a page of `docs`, which this segment returned.
    pub(crate) fn live_rows(
        &mut self,
        docs: &CSiftDocChunk,
        page: usize,
    ) -> Result<[u64; SIFT_OFFMASK_WORDS], SiftError> {
        let mut rows = [0; SIFT_OFFMASK_WORDS];
        // SAFETY: as in `release`; the function writes one mask.
        unsafe { seg_page_live_rs(self.seg.as_mut(), docs, page, rows.as_mut_ptr()) }?;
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
        unsafe { seg_live_ndead(&raw const live) }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn lookup(&mut self, term: &[u8]) -> Result<Option<SiftTermInfo>, SiftError> {
        let mut info = SiftTermInfo::default();
        // SAFETY: as in `release`.
        let found = unsafe { seg_lookup_rs(self.seg.as_mut(), term.as_ptr(), term.len() as c_int, &raw mut info) }?;
        Ok(found.then_some(info))
    }

    #[cfg(feature = "testing")]
    pub(crate) fn read(&mut self, offset: u64, length: usize) -> Result<Vec<u8>, SiftError> {
        let mut bytes = vec![0; length];
        // SAFETY: as in `release`; the buffer has `length` bytes.
        unsafe { seg_sr_read(&raw mut (*self.as_ptr()).sr, offset, length, bytes.as_mut_ptr()) }?;
        Ok(bytes)
    }

    /// How many columns the segment has values of.
    #[cfg(feature = "testing")]
    pub(crate) fn attributes(&mut self) -> Result<c_int, SiftError> {
        let mut columns = 0;
        // SAFETY: as in `release`.
        unsafe { host_status!(sift_rs_r3_seg_attr_ncols, self.as_ptr(), &raw mut columns) }?;
        Ok(columns)
    }

    /// The rows of a page of `docs`, live or dead; `None` when it has none.
    #[cfg(feature = "testing")]
    pub(crate) fn present_rows(
        &mut self,
        docs: &CSiftDocChunk,
        page: usize,
    ) -> Result<Option<[u64; SIFT_OFFMASK_WORDS]>, SiftError> {
        let mut rows = [0; SIFT_OFFMASK_WORDS];
        // SAFETY: as in `live_rows`.
        let found = unsafe { seg_page_rs(self.seg.as_mut(), docs, page, rows.as_mut_ptr(), ptr::null_mut()) }?;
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
        unsafe { host_status!(sift_rs_r3_seg_block_attr, self.as_ptr(), docs, block, want, column, &raw mut values) }?;
        Ok(values)
    }

    /// Brings the bounds and counts of dead documents up to date.
    pub(crate) fn refresh_dead(&mut self, score: &CSiftScoreRef) -> Result<(), SiftError> {
        // SAFETY: as in `release`.
        unsafe { host_status!(sift_rs_r3_seg_refresh_dead, self.as_ptr(), score) }
    }

    /// Marks the rows dead that VACUUM removes. Returns how many were removed and kept.
    ///
    /// # Safety
    /// `dead` must accept `state`.
    pub(crate) unsafe fn bulkdelete(&mut self, dead: RowIsDead, state: *mut c_void) -> Result<(i64, i64), SiftError> {
        let (mut removed, mut kept) = (0, 0);
        // SAFETY: as in `release`, and the caller's.
        unsafe {
            host_status!(sift_rs_r3_seg_bulkdelete, self.as_ptr(), dead, state, &raw mut removed, &raw mut kept)
        }?;
        Ok((removed, kept))
    }

    /// Measures the segment; `verify` checks everything that it reads.
    pub(crate) fn measure(&mut self, score: &CSiftScoreRef, verify: bool) -> Result<CSiftSegStats, SiftError> {
        // SAFETY: nothing is called for the terms.
        unsafe { self.walk(score, verify, None, ptr::null_mut()) }
    }

    /// As [`Self::measure`], and shows the postings of each term to `visit`.
    ///
    /// # Safety
    /// `visit` must accept `state`.
    pub(crate) unsafe fn walk(
        &mut self,
        score: &CSiftScoreRef,
        verify: bool,
        visit: SiftWalkVisitFn,
        state: *mut c_void,
    ) -> Result<CSiftSegStats, SiftError> {
        let mut stats = CSiftSegStats::new_zeroed();
        // SAFETY: as in `release`, and the caller's.
        pg_try(|| unsafe { sift_seg_walk(self.as_ptr(), score, verify, &mut stats, visit, state) })?;
        Ok(stats)
    }

    /// Shows the live documents and postings to `sink`.
    ///
    /// # Safety
    /// The functions of `sink` must accept `state`.
    pub(crate) unsafe fn stream(
        &mut self,
        budget: usize,
        sink: &CSiftSegSink,
        state: *mut c_void,
    ) -> Result<(), SiftError> {
        // SAFETY: as in `release`, and the caller's.
        unsafe { host_status!(sift_rs_r3_seg_stream, self.as_ptr(), budget, sink, state) }
    }
}

impl Drop for TextSegment<'_> {
    fn drop(&mut self) {
        self.release();
    }
}
