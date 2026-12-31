//! State that every thread of a parallel run keeps for itself, in memory that all of them reach.
use crate::guard::{opt_slice, opt_slice_mut};
/// One entry per thread of a run.
#[repr(C)]
#[derive(Debug)]
pub struct PerWorker<T> {
    entries: *mut T,
    n: usize,
}
// SAFETY: `&PerWorker<T>` only exposes `len()` and raw `*mut T` pointers via `own()`; dereferencing `own()` or
// calling `sealed()` is unsafe and enforces disjoint per-thread writes and read-only sharing.
unsafe impl<T: Send> Sync for PerWorker<T> {}
impl<T> PerWorker<T> {
    /// # Safety
    /// `entries` points to `n` valid entries that live as long as the record holding this value, and nothing else
    /// reaches them.
    pub const unsafe fn from_raw(entries: *mut T, n: usize) -> Self {
        Self { entries, n }
    }
    pub const fn len(&self) -> usize {
        self.n
    }
    /// The entry of thread `t`. Only thread `t` may write through it, and only while no thread reads `sealed`.
    pub fn own(&self, t: usize) -> *mut T {
        assert!(t < self.n, "a thread without an entry");
        self.entries.wrapping_add(t)
    }
    /// # Safety
    /// No thread writes an entry while the slice lives.
    pub unsafe fn sealed(&self) -> &[T] {
        // SAFETY: `from_raw` was promised valid entries, and the caller promises that nobody writes them.
        unsafe { opt_slice(self.entries, self.n) }
    }
    pub fn all_mut(&mut self) -> &mut [T] {
        // SAFETY: the entries are valid, and the unique borrow of `self` excludes `own` and `sealed`.
        unsafe { opt_slice_mut(self.entries, self.n) }
    }
}
