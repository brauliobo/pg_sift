#[cfg(feature = "host-pg")]
use crate::pg::{McxtOps, McxtRef};
use crate::zero::FromZeros;
use core::ffi::c_int;
use core::marker::PhantomData;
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

/// Borrowed view of a [`CountedArray`] whose lifetime is tied to the backing slice.
///
/// Has the exact C ABI layout of `CountedArray<T>` (`int n; const T *items;`), and cannot outlive the
/// slice it was constructed from.
#[repr(C, align(8))]
#[derive(Debug)]
pub struct BorrowedCountedArray<'a, T> {
    count: c_int,
    items: *const T,
    _borrow: PhantomData<&'a [T]>,
}

impl<T> Clone for BorrowedCountedArray<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for BorrowedCountedArray<'_, T> {}

impl<T> Default for BorrowedCountedArray<'_, T> {
    fn default() -> Self {
        Self { count: 0, items: ptr::null(), _borrow: PhantomData }
    }
}

impl<'a, T> BorrowedCountedArray<'a, T> {
    /// Borrows `values` as a C-compatible counted array without copying.
    pub fn from_slice(values: &'a [T]) -> Result<Self, SiftError> {
        let count = c_int::try_from(values.len()).map_err(|_| SiftError::invariant("array too long for its count"))?;
        Ok(Self { count, items: values.as_ptr(), _borrow: PhantomData })
    }

    pub const fn count(&self) -> c_int {
        self.count
    }

    /// Erases the borrow lifetime into a raw-pointer [`CountedArray`].
    ///
    /// # Safety
    /// The backing slice must stay in place and unchanged for as long as the returned `CountedArray`
    /// or any copy of it is read.
    pub const unsafe fn into_raw(self) -> CountedArray<T> {
        CountedArray { count: self.count, items: self.items }
    }
}

impl<T> Deref for BorrowedCountedArray<'_, T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        // SAFETY: `from_slice` ties `'a` to the live backing slice.
        unsafe { crate::guard::opt_slice(self.items, self.count as usize) }
    }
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
    /// Creates a `CountedArray` from a slice allocated in `context` (or otherwise known to outlive the struct).
    ///
    /// Prefer [`Self::copy_in`] when allocating in a PostgreSQL memory context, or
    /// [`BorrowedCountedArray::from_slice`] when the struct does not escape the slice's scope.
    ///
    /// # Safety
    /// `items` must point to `len` initialized `T` values that stay in place and unchanged for as
    /// long as the result or any copy of it is read.
    pub unsafe fn from_raw(items: *const T, len: usize) -> Result<Self, SiftError> {
        let count = c_int::try_from(len).map_err(|_| SiftError::invariant("array too long for its count"))?;
        Ok(Self { count, items })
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
impl<T: Copy> CountedArray<T> {
    /// Copies `values` into `context`, so the array lives as long as `context` rather than `values`.
    ///
    /// # Safety
    /// `context` must live for as long as the returned `CountedArray` or any copy of it is read.
    pub unsafe fn copy_in(context: McxtRef<'_>, values: &[T]) -> Result<Self, SiftError> {
        let count = c_int::try_from(values.len()).map_err(|_| SiftError::invariant("array too long for its count"))?;
        let items = if values.is_empty() { ptr::null() } else { context.alloc_slice(values)?.as_ptr() };
        Ok(Self { count, items })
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
