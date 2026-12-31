#[cfg(feature = "host-pg")]
use crate::pg::{McxtOps, McxtRef};
use crate::zero::FromZeros;
use core::ffi::c_int;
use core::ops::Deref;
use core::ptr;
use sift_host::SiftError;

/// An array in a struct that C also reads: `int n; T *items;`, with `n` at a multiple of eight bytes.
///
/// Copies of the struct share the array, so there is no mutable access to the items.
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

    /// Refuses a count that C cannot have meant. For a struct that C filled, once, where it enters Rust.
    pub fn check(&self) -> Result<(), SiftError> {
        if self.count < 0 || self.count > 0 && self.items.is_null() {
            return Err(SiftError::invariant(format!("invalid array of {} items", self.count)));
        }
        Ok(())
    }
}

#[cfg(feature = "host-pg")]
impl<T: Copy + FromZeros> CountedArray<T> {
    /// Appends `value`. The array grows by doubling, so its length says how much room it has.
    ///
    /// # Safety
    /// `self` must be empty or made by `push` alone, only one copy of it may be pushed to, and `context` must live for
    /// as long as `self` or a copy of it is read. Copies keep the items they have.
    pub unsafe fn push(&mut self, context: McxtRef<'_>, value: T) -> Result<(), SiftError> {
        let len = self.len();
        let count = c_int::try_from(len + 1).map_err(|_| SiftError::invariant("array too long for its count"))?;
        if len == 0 || len >= 8 && len.is_power_of_two() {
            let grown = context.alloc_zeroed_slice(8.max(len * 2))?;
            grown[..len].copy_from_slice(self);
            self.items = grown.as_mut_ptr();
        }
        // SAFETY: by the length rule above the array has room for this item, and no copy counts it.
        unsafe { self.items.cast_mut().add(len).write(value) };
        self.count = count;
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
