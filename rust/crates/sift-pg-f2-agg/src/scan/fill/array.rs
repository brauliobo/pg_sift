use core::ffi::c_int;
use core::ops::{Deref, DerefMut};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;

/// An array of a scan that C also reads: `int n; int cap; T *items;`.
///
/// The room is fixed when it is made, so an item never moves and a pointer to it stays valid while others are added.
#[repr(C)]
#[derive(Debug)]
pub struct ScanArray<T> {
    count: c_int,
    cap: c_int,
    items: *mut T,
}

// SAFETY: a zero count is an empty array whatever the pointer is.
unsafe impl<T> FromZeros for ScanArray<T> {}

impl<T: FromZeros> ScanArray<T> {
    /// # Safety
    /// `context` must live for as long as the array is read.
    pub unsafe fn with_capacity_in(context: McxtRef<'_>, cap: usize) -> Result<Self, SiftError> {
        let room = c_int::try_from(cap).map_err(|_| SiftError::invariant("array too long for its count"))?;
        Ok(Self { count: 0, cap: room, items: context.alloc_zeroed_slice(cap)?.as_mut_ptr() })
    }

    /// An array of `len` zero values.
    ///
    /// # Safety
    /// `context` must live for as long as the array is read.
    pub unsafe fn zeroed_in(context: McxtRef<'_>, len: usize) -> Result<Self, SiftError> {
        // SAFETY: as the caller promises.
        let empty = unsafe { Self::with_capacity_in(context, len) }?;
        Ok(Self { count: empty.cap, ..empty })
    }

    pub fn push(&mut self, value: T) -> Result<&mut T, SiftError> {
        if self.count >= self.cap {
            return Err(SiftError::invariant("sift agg scan array slot overflow"));
        }
        let slot = self.slot(self.len());
        self.count += 1;
        // SAFETY: the slot is inside the room of the array, which holds a value in each slot, and is borrowed with it.
        unsafe {
            *slot = value;
            Ok(&mut *slot)
        }
    }
}

impl<T> ScanArray<T> {
    pub const EMPTY: Self = Self { count: 0, cap: 0, items: core::ptr::null_mut() };

    pub const fn count(&self) -> c_int {
        self.count
    }

    /// The address of item `index`, for the records that keep one.
    pub const fn slot(&self, index: usize) -> *mut T {
        self.items.wrapping_add(index)
    }
}

impl<T> Deref for ScanArray<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        // SAFETY: the first `count` items are values; without room for one the count is zero.
        unsafe { opt_slice(self.items, usize::try_from(self.count).unwrap_or(0)) }
    }
}

impl<T> DerefMut for ScanArray<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: as in `deref`, and the array is borrowed exclusively.
        unsafe { opt_slice_mut(self.items, usize::try_from(self.count).unwrap_or(0)) }
    }
}
