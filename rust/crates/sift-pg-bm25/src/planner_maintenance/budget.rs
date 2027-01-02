#[cfg(feature = "testing")]
use crate::bm25::{sift_mem_assert_within, sift_mem_end};
use crate::bm25::{sift_mem_budget_bytes, sift_mem_init_sub, sift_mem_trim_if_free};
use crate::index_access::in_context;
use core::ffi::CStr;
use core::marker::PhantomData;
use core::ptr::NonNull;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_BUDGET_MAINT_MEM;
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::{McxtRef, guard};

/// The memory that a step of maintenance may use in a context. Test builds check that it does.
pub(crate) struct Budget<'cx> {
    pub bytes: usize,
    #[cfg(feature = "testing")]
    tracker: NonNull<CMemTracker>,
    cx: PhantomData<McxtRef<'cx>>,
}

impl<'cx> Budget<'cx> {
    #[cfg(feature = "testing")]
    pub(super) fn new(name: &'static CStr, cx: McxtRef<'cx>) -> Result<Self, SiftError> {
        Self::build(name, cx, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1))
    }

    #[cfg(feature = "testing")]
    pub(super) fn check_context(name: &'static CStr, cx: McxtRef<'_>) -> Result<(), SiftError> {
        let mut tracker = CMemTracker::default();
        let checked =
            Budget::track(name, cx, &mut tracker, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1))?.check();
        // SAFETY: the tracker borrows its context. Only its memory reservation is released.
        unsafe { sift_mem_end(&mut tracker) };
        checked
    }

    pub(crate) fn build(name: &'static CStr, cx: McxtRef<'cx>, bytes: usize) -> Result<Self, SiftError> {
        Self::track(name, cx, cx.alloc(CMemTracker::default())?, bytes)
    }
    fn track(
        name: &'static CStr,
        cx: McxtRef<'cx>,
        tracker: &'cx mut CMemTracker,
        bytes: usize,
    ) -> Result<Self, SiftError> {
        let tracker = NonNull::from(tracker);
        // SAFETY: the tracker and its context both live for the borrow.
        crate::pg_guard! { sift_mem_init_sub(tracker.as_ptr(), name.as_ptr(), cx.as_ptr(), false, bytes) }?;
        Ok(Self {
            bytes,
            #[cfg(feature = "testing")]
            tracker,
            cx: PhantomData,
        })
    }

    #[cfg(not(feature = "testing"))]
    pub(super) fn new(_name: &'static CStr, _cx: McxtRef<'cx>) -> Result<Self, SiftError> {
        Ok(Self { bytes: sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1), cx: PhantomData })
    }

    /// Samples the context while a merge goes over its terms.
    fn watch(&self) -> Result<(), SiftError> {
        #[cfg(feature = "testing")]
        // SAFETY: the watch ends when the context that holds the tracker is deleted.
        crate::pg_guard! { super::exports_plan::mem_watch_tracker(self.tracker.as_ptr().as_ref()) }?;
        Ok(())
    }

    pub(crate) fn check(&self) -> Result<(), SiftError> {
        #[cfg(feature = "testing")]
        // SAFETY: the budget borrows both the tracker and its context.
        crate::pg_guard! { sift_mem_assert_within(self.tracker.as_ptr().cast()) }?;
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
