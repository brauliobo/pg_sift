pub mod api;
pub mod codes;
pub mod core;
pub mod dec;
pub mod enc;
pub mod enc_str;
pub mod filter;
pub mod frame;
pub mod fsst;
pub mod part;
pub mod promo;
pub mod put;
pub mod str_simd;
pub mod vec;

/// An owned chunk of `scope_alloc`: in the arena of the scope, or in the current memory context.
pub(crate) struct ScopeSlice<T> {
    at: ::core::ptr::NonNull<T>,
    len: usize,
}
impl<T: sift_pg_base::zero::FromZeros> ScopeSlice<T> {
    pub(crate) fn zeroed(len: usize) -> Result<Self, sift_host::SiftError> {
        let at = crate::f2::storage::common::scope_alloc_t::<T>(len, true)?;
        // SAFETY: the chunk was just allocated, zeroed, for `len` values.
        unsafe { Self::adopt(at, len) }
    }
    /// # Safety
    /// `at` is a chunk of `scope_alloc` that holds `len` initialized values and that nothing else owns.
    pub(crate) unsafe fn adopt(at: *mut T, len: usize) -> Result<Self, sift_host::SiftError> {
        let at = ::core::ptr::NonNull::new(at).ok_or_else(|| sift_host::SiftError::invariant("missing allocation"))?;
        Ok(Self { at, len })
    }
    /// Hands the chunk to its context.
    pub(crate) fn into_raw(self) -> *mut T {
        ::core::mem::ManuallyDrop::new(self).at.as_ptr()
    }
}
impl<T> ::core::ops::Deref for ScopeSlice<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        // SAFETY: the chunk holds `len` values and this is its only owner.
        unsafe { sift_pg_base::guard::opt_slice(self.at.as_ptr(), self.len) }
    }
}
impl<T> ::core::ops::DerefMut for ScopeSlice<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: the chunk holds `len` values and this is its only owner.
        unsafe { sift_pg_base::guard::opt_slice_mut(self.at.as_ptr(), self.len) }
    }
}
impl<T> Drop for ScopeSlice<T> {
    fn drop(&mut self) {
        // SAFETY: nothing else holds the chunk.
        unsafe { crate::f2::storage::common::scope_free(self.at.as_ptr()) }
    }
}
