use super::relations::Relations;
use crate::SiftSegEntry;
use crate::SiftTermFreq;
use crate::analyze::RsAnalyzer;
use crate::dispatch::live::index_analyzer_config;
use crate::dispatch::live::pg_dir_segs;
use crate::eval::{bind_plan, sift_state_close};
use crate::eval_abi::{CSiftIndexState, CSiftPlan};
use crate::eval_api::sift_plan_dir_version;
use crate::index_access::facets::readable::ReadableRows;
use crate::index_access::visible_rows::{ReadDirectory, VisibleRows};
use crate::seg_abi::OffsetMask;
use core::ffi::c_int;

use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};

/// The rows of one page: bit `i` is offset `i + 1`.
pub(super) type PageRows = OffsetMask;

/// An index that is open for reading.
pub(super) struct IndexState<'a> {
    state: &'a mut CSiftIndexState,
}

/// A query that is ready to run.
pub(super) struct SearchPlan<'s> {
    plan: &'s mut CSiftPlan,
}

/// Finds the one value of a keyword index in the text of a row.
pub(super) struct ValueAnalyzer(RsAnalyzer);

impl<'a> IndexState<'a> {
    fn open(index: &'a HostRel, cx: McxtRef<'a>) -> Result<Self, SiftError> {
        let state =
            guard(|| unsafe { crate::dispatch::eval::eval_state_open_dir_raw(index, Some(cx), core::ptr::null()) })??;
        Ok(Self { state: unsafe { &mut *state } })
    }
    pub(super) fn of_searched(relations: &'a Relations, cx: McxtRef<'a>) -> Result<Self, SiftError> {
        Self::open(relations.index(), cx)
    }
    pub(super) fn of_values(relations: &'a Relations, cx: McxtRef<'a>) -> Result<Self, SiftError> {
        Self::open(relations.values(), cx)
    }
    pub(super) const fn get(&self) -> &CSiftIndexState {
        self.state
    }
    pub(super) fn segments(&self) -> &[SiftSegEntry] {
        // SAFETY: the state keeps its directory.
        unsafe { pg_dir_segs(self.get().dir.cast()) }
    }

    pub(super) fn plan(&mut self, query: &[u8]) -> Result<SearchPlan<'_>, SiftError> {
        let plan = guard(|| unsafe {
            let parsed = crate::eval_abi::eval_state_query(self.state, query.as_ptr().cast(), query.len() as c_int);
            bind_plan(self.state, &[parsed], 0, None, None)
        })??;
        Ok(SearchPlan { plan })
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
        let config = unsafe { index_analyzer_config(relations.values().as_ptr()) }?;
        RsAnalyzer::open(config).map(Self)
    }

    /// The value in `text`, or `None` when the index holds none for it.
    pub(super) fn value(&mut self, text: &[u8], scratch: McxtRef<'_>) -> Result<Option<&[u8]>, SiftError> {
        let document = scratch.switch(|| self.0.document(text, None))?;
        Ok(document.and_then(|document| document.terms.first().map(SiftTermFreq::term)))
    }
}

impl SearchPlan<'_> {
    /// Passes the rows that match and that the user can read to `emit`, page by page from the superblock
    /// `first` on, until it returns false. Returns how many they are, with those of the page it refused.
    pub(super) fn run(
        &mut self,
        relations: &Relations,
        first: u32,
        cx: McxtRef<'_>,
        emit: &mut dyn FnMut(u32, &PageRows) -> Result<bool, SiftError>,
    ) -> Result<i64, SiftError> {
        let (index, table) = (relations.index(), relations.table());
        // SAFETY: this value keeps the plan.
        let directory = ReadDirectory { index, version: unsafe { sift_plan_dir_version(self.plan) } };
        let mut rows = VisibleRows::open(table, Some(index), Some(directory), cx)?;
        let visibility = rows.visibility().cast();
        let mut readable = ReadableRows::open(relations, cx)?;
        let found = cx.switch(|| {
            guard(|| unsafe {
                crate::count::pages_from(
                    self.plan,
                    visibility,
                    first,
                    |plan, tid, needs_doc| {
                        let key = tid.to_u64();
                        if !needs_doc {
                            return Ok(rows.fetch(key)?.is_some());
                        }
                        Ok(rows
                            .document(key)?
                            .is_some_and(|doc| crate::phrase_api::doc_pass(plan, doc.as_ptr(), core::ptr::null_mut())))
                    },
                    |block, mask| match &mut readable {
                        Some(reader) => reader.add_page(block, mask, emit),
                        None => emit(block, mask),
                    },
                )
            })
        })??;
        let found = match readable {
            Some(reader) => reader.finish(emit)?,
            None => found,
        };
        rows.close()?;
        Ok(found)
    }
}
