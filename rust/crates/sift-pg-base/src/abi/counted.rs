#[cfg(feature = "host-pg")]
use crate::pg::{McxtRef, PgVec};
use crate::zero::FromZeros;
use core::ffi::c_int;
use core::ops::Deref;
use core::ptr;
use sift_host::SiftError;

/// An array in a struct that C also reads: `int n; T *items;`, with `n` at a multiple of eight bytes.
///
/// Copies of the struct share the array, so there is no mutable access: [`push`](Self::push) makes a new array.
#[repr(C, align(8))]
#[derive(Debug)]
pub struct CountedArray<T> {
    count: c_int,
    items: *const T,
}

impl<T> Clone for CountedArray<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for CountedArray<T> {}

impl<T> Default for CountedArray<T> {
    fn default() -> Self {
        Self { count: 0, items: ptr::null() }
    }
}

// SAFETY: a zero count is an empty array whatever the pointer is.
unsafe impl<T> FromZeros for CountedArray<T> {}

impl<T> CountedArray<T> {
    /// # Safety
    /// `values` must stay in place and unchanged for as long as the result or a copy of it is read.
    pub unsafe fn from_slice(values: &[T]) -> Result<Self, SiftError> {
        let count = c_int::try_from(values.len()).map_err(|_| SiftError::invariant("array too long for its count"))?;
        Ok(Self { count, items: values.as_ptr() })
    }

    pub const fn count(&self) -> c_int {
        self.count
    }
}

#[cfg(feature = "host-pg")]
impl<T: Copy> CountedArray<T> {
    /// Replaces the array by a copy in `context` that ends with `value`.
    ///
    /// # Safety
    /// `context` must live for as long as `self` or a copy of it is read.
    pub unsafe fn push(&mut self, context: McxtRef<'_>, value: T) -> Result<(), SiftError> {
        let mut values = PgVec::with_capacity_in(context, self.len() + 1)?;
        values.extend_from_slice(self)?;
        values.push(value)?;
        // SAFETY: the context keeps the leaked array for as long as the caller promises.
        *self = unsafe { Self::from_slice(values.into_slice()?.leak()) }?;
        Ok(())
    }
}

impl<T> Deref for CountedArray<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        // SAFETY: the count comes from `from_slice` or from C, which counts the items it wrote.
        unsafe { crate::guard::opt_slice(self.items, self.count as usize) }
    }
}
