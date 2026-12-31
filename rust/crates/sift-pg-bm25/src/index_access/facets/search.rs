use super::relations::Relations;
use crate::SiftSegEntry;
use crate::SiftTermFreq;
use crate::analyze::RsAnalyzer;
use crate::dispatch::live::index_analyzer_config;
use crate::dispatch::live::pg_dir_segs;
use crate::eval::sift_state_close;
use crate::eval_abi::{CSiftIndexState, CSiftPlan};
use crate::eval_api::{
    sift_eval_pages_ranges, sift_plan_bind, sift_plan_dir_version, sift_state_open, sift_state_query,
};
use crate::guard::opt_slice;
use crate::host::unwrap_or_raise;
use crate::index_access::facets::readable::ReadableRows;
use crate::index_access::visible_rows::{ReadDirectory, VisibleRows, verify_row};
use core::ffi::{c_int, c_void};
use core::marker::PhantomData;
use sift_abi::HostRel;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, guard};

/// The rows of one page: bit `i` is offset `i + 1`.
pub(super) type PageRows = [u64; SIFT_OFFMASK_WORDS];

/// An index that is open for reading.
pub(super) struct IndexState<'a> {
    state: *mut CSiftIndexState,
    context: PhantomData<McxtRef<'a>>,
}

/// A query that is ready to run.
pub(super) struct SearchPlan<'s> {
    plan: *mut CSiftPlan,
    state: PhantomData<&'s CSiftIndexState>,
}

/// Finds the one value of a keyword index in the text of a row.
pub(super) struct ValueAnalyzer(RsAnalyzer);

impl<'a> IndexState<'a> {
    /// # Safety
    /// `index` must be a text index that stays open for `'a`.
    unsafe fn open(index: *mut HostRel, cx: McxtRef<'a>) -> Result<Self, PgError> {
        // SAFETY: the caller holds the index open.
        let state = guard(|| unsafe { sift_state_open(index, cx.as_ptr()) })?;
        Ok(Self { state, context: PhantomData })
    }

    pub(super) fn of_searched(relations: &'a Relations, cx: McxtRef<'a>) -> Result<Self, PgError> {
        // SAFETY: the relations stay open while they are borrowed.
        unsafe { Self::open(relations.index(), cx) }
    }

    pub(super) fn of_values(relations: &'a Relations, cx: McxtRef<'a>) -> Result<Self, PgError> {
        // SAFETY: the relations stay open while they are borrowed.
        unsafe { Self::open(relations.values(), cx) }
    }

    pub(super) const fn get(&self) -> &CSiftIndexState {
        // SAFETY: this value keeps the state open.
        unsafe { &*self.state }
    }

    pub(super) fn segments(&self) -> &[SiftSegEntry] {
        let mut count = 0;
        // SAFETY: the state keeps its directory, which has `count` entries.
        unsafe { opt_slice(pg_dir_segs(self.get().dir.cast(), &mut count), count.max(0) as usize) }
    }

    pub(super) fn plan(&self, query: &[u8]) -> Result<SearchPlan<'_>, PgError> {
        let length = query.len() as c_int;
        // SAFETY: the plan lives in the context of the state, which copies the query.
        let plan = guard(|| unsafe {
            let mut query = sift_state_query(self.state, query.as_ptr().cast(), length);
            sift_plan_bind(self.state, &raw mut query, 1, 0)
        })?;
        Ok(SearchPlan { plan, state: PhantomData })
    }

    pub(super) fn analyzer(&self) -> Result<ValueAnalyzer, SiftError> {
        // SAFETY: the state keeps its analyzer, whose options never change.
        let config = unsafe { (*self.get().analyzer.cast::<RsAnalyzer>()).config };
        RsAnalyzer::open(config).map(ValueAnalyzer)
    }
}

impl Drop for IndexState<'_> {
    fn drop(&mut self) {
        // SAFETY: this value owns the state, and no plan or segment borrows it any more.
        unsafe { sift_state_close(self.state) };
    }
}

impl ValueAnalyzer {
    pub(super) fn of_values(relations: &Relations) -> Result<Self, SiftError> {
        // SAFETY: the relations are open.
        let config = unsafe { index_analyzer_config(relations.values()) }?;
        RsAnalyzer::open(config).map(Self)
    }

    /// The value in `text`, or `None` when the index holds none for it.
    pub(super) fn value(&mut self, text: &[u8], scratch: McxtRef<'_>) -> Result<Option<&[u8]>, SiftError> {
        let document = scratch.switch(|| self.0.document(text, None))?;
        Ok(document.and_then(|document| document.terms.first().map(SiftTermFreq::term)))
    }
}

struct MatchPages<'c, 'a> {
    readable: Option<ReadableRows<'a>>,
    emit: &'c mut dyn FnMut(u32, &PageRows) -> Result<bool, SiftError>,
}

impl MatchPages<'_, '_> {
    fn add(&mut self, block: u32, rows: &PageRows) -> Result<bool, SiftError> {
        match &mut self.readable {
            Some(readable) => readable.add_page(block, rows, self.emit),
            None => (self.emit)(block, rows),
        }
    }
}

unsafe extern "C" fn next_page(pages: *mut c_void, block: u32, rows: *const u64) -> bool {
    // SAFETY: the search passes the pages of `SearchPlan::run`, and the rows of one page.
    let (pages, rows) = unsafe { (&mut *pages.cast::<MatchPages<'_, '_>>(), &*rows.cast::<PageRows>()) };
    unwrap_or_raise(pages.add(block, rows))
}

unsafe extern "C" fn next_range(first: *mut c_void, low: *mut u32, high: *mut u32) -> bool {
    // SAFETY: the search passes the start of `SearchPlan::run`, and two places for the range.
    let (first, low, high) = unsafe { (&mut *first.cast::<Option<u32>>(), &mut *low, &mut *high) };
    let Some(start) = first.take() else { return false };
    (*low, *high) = (start, u32::MAX);
    true
}

impl SearchPlan<'_> {
    /// Passes the rows that match and that the user can read to `emit`, page by page from the superblock
    /// `first` on, until it returns false. Returns how many they are, with those of the page it refused.
    pub(super) fn run(
        &self,
        relations: &Relations,
        first: u32,
        cx: McxtRef<'_>,
        emit: &mut dyn FnMut(u32, &PageRows) -> Result<bool, SiftError>,
    ) -> Result<i64, SiftError> {
        let (index, table) = (relations.index(), relations.table());
        // SAFETY: the relations stay open, and the function that asks has an active snapshot.
        let mut rows = unsafe {
            let directory = ReadDirectory { index, version: sift_plan_dir_version(self.plan) };
            VisibleRows::open(table, Some(index), Some(directory), cx)
        }?;
        let visibility = rows.visibility().cast();
        let mut pages = MatchPages { readable: ReadableRows::open(relations, cx)?, emit };
        let mut start = Some(first);
        let found = cx.switch(|| {
            // SAFETY: each callback gets the value it expects, and none of them is used here meanwhile.
            guard(|| unsafe {
                sift_eval_pages_ranges(
                    self.plan,
                    visibility,
                    Some(verify_row),
                    (&raw mut rows).cast(),
                    Some(next_page),
                    (&raw mut pages).cast(),
                    Some(next_range),
                    (&raw mut start).cast(),
                )
            })
        })?;
        let found = match pages.readable {
            Some(readable) => readable.finish(pages.emit)?,
            None => found,
        };
        rows.close()?;
        Ok(found)
    }
}
