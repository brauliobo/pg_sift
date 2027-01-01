#[cfg(feature = "testing")]
use crate::bm25::{sift_mem_assert_within, sift_mem_end, sift_mem_init_sub};
use crate::bm25::{sift_mem_budget_bytes, sift_mem_trim_if_free};
use crate::index_access::in_context;
use core::ffi::CStr;
use core::marker::PhantomData;
#[cfg(feature = "testing")]
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_BUDGET_MAINT_MEM;
#[cfg(feature = "testing")]
use sift_pg_base::abi::engine::CMemTracker;
#[cfg(feature = "testing")]
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::{McxtRef, guard};

/// The memory that a step of maintenance may use in a context. Test builds check that it does.
pub(super) struct Budget<'cx> {
    pub bytes: usize,
    #[cfg(feature = "testing")]
    tracker: *mut CMemTracker,
    cx: PhantomData<McxtRef<'cx>>,
}

impl<'cx> Budget<'cx> {
    #[cfg(feature = "testing")]
    pub(super) fn new(name: &'static CStr, cx: McxtRef<'cx>) -> Result<Self, SiftError> {
        Self::track(name, cx, cx.alloc(CMemTracker::default())?)
    }

    #[cfg(feature = "testing")]
    pub(super) fn check_context(name: &'static CStr, cx: McxtRef<'_>) -> Result<(), SiftError> {
        let mut tracker = CMemTracker::default();
        let checked = Budget::track(name, cx, &mut tracker)?.check();
        // SAFETY: the tracker borrows its context. Only its memory reservation is released.
        unsafe { sift_mem_end(&mut tracker) };
        checked
    }

    #[cfg(feature = "testing")]
    fn track(name: &'static CStr, cx: McxtRef<'cx>, tracker: &'cx mut CMemTracker) -> Result<Self, SiftError> {
        let bytes = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
        let tracker = ptr::from_mut(tracker);
        // SAFETY: the tracker and its context both live for the borrow.
        guard(|| unsafe { sift_mem_init_sub(tracker, name.as_ptr(), cx.as_ptr(), false, bytes) })?;
        Ok(Self { bytes, tracker, cx: PhantomData })
    }

    #[cfg(not(feature = "testing"))]
    pub(super) fn new(_name: &'static CStr, _cx: McxtRef<'cx>) -> Result<Self, SiftError> {
        Ok(Self { bytes: sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1), cx: PhantomData })
    }

    /// Samples the context while a merge goes over its terms.
    fn watch(&self) -> Result<(), SiftError> {
        #[cfg(feature = "testing")]
        // SAFETY: the watch ends when the context that holds the tracker is deleted.
        guard(|| unsafe { super::exports_plan::mem_watch_tracker(self.tracker.cast()) })?;
        Ok(())
    }

    pub(super) fn check(&self) -> Result<(), SiftError> {
        #[cfg(feature = "testing")]
        // SAFETY: the budget borrows both the tracker and its context.
        guard(|| unsafe { sift_mem_assert_within(self.tracker.cast()) })?;
        Ok(())
    }
}

/// Runs a merge in a memory context of its own, and gives its memory back to the system.
pub(super) fn in_merge_context<T>(
    name: &'static CStr,
    tracked: bool,
    merge: impl FnOnce(McxtRef<'_>, &Budget<'_>) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let (merged, bytes) = in_context(name, tracked, |cx| {
        let budget = Budget::new(c"bm25_merge", cx)?;
        budget.watch()?;
        let merged = merge(cx, &budget)?;
        budget.check()?;
        Ok((merged, budget.bytes))
    })?;
    guard(|| sift_mem_trim_if_free(bytes))?;
    Ok(merged)
}
