use core::{
    marker::PhantomData,
    mem::ManuallyDrop,
    ops::{Deref, DerefMut},
    ptr::{self, NonNull},
};
use sift_host::SiftError;

use super::{McxtRef, PgVec, checked_array_bytes, palloc_aligned_in_checked};
use crate::{c::sift_host_free, zero::FromZeros};

/// Owner of one initialized palloc chunk that cannot outlive its context.
///
/// Drop runs the destructor of `T` and frees the chunk. When PostgreSQL jumps over the owner the
/// chunk stays valid until its context is reset, so nothing dangles. For memory that should live as
/// long as the context, use [`McxtRef::alloc`] and its slice forms. A borrow of the owner ends with
/// the owner, not with the context:
///
/// ```compile_fail,E0515
/// use sift_pg_base::pg::McxtRef;
/// fn keep<'cx>(cx: McxtRef<'cx>) -> &'cx mut [u32] {
///     let mut owned = cx.copy_slice(&[1, 2]).unwrap();
///     &mut *owned
/// }
/// ```
///
/// ```no_run
/// use sift_pg_base::pg::McxtRef;
/// fn keep<'cx>(cx: McxtRef<'cx>) -> &'cx mut [u32] {
///     cx.alloc_slice(&[1, 2]).unwrap()
/// }
/// ```
#[derive(Debug)]
pub struct PgBox<'a, T: ?Sized> {
    ptr: NonNull<T>,
    context: PhantomData<McxtRef<'a>>,
    owned: PhantomData<T>,
}

pub type PgSlice<'a, T> = PgBox<'a, [T]>;

impl<'a, T: ?Sized> PgBox<'a, T> {
    /// Takes over a palloc chunk, or returns `None` when `ptr` is null.
    ///
    /// # Safety
    /// A non-null `ptr` must be the start of a live palloc chunk that holds an initialized `T`, has
    /// no other owner or live borrow, and belongs to a context that is not reset for `'a`.
    #[inline]
    pub unsafe fn from_raw(ptr: *mut T) -> Option<Self> {
        NonNull::new(ptr).map(|ptr| Self { ptr, context: PhantomData, owned: PhantomData })
    }

    #[inline]
    pub fn into_raw(self) -> *mut T {
        ManuallyDrop::new(self).ptr.as_ptr()
    }

    /// Hands the chunk to its context, which frees it on reset without running a destructor.
    #[inline]
    pub fn leak(self) -> &'a mut T {
        // SAFETY: ownership ends here, so this is the only reference for the context's lifetime.
        unsafe { &mut *self.into_raw() }
    }
}

impl<T: ?Sized> Deref for PgBox<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: the initialized allocation lives until this owner drops.
        unsafe { self.ptr.as_ref() }
    }
}

impl<T: ?Sized> DerefMut for PgBox<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this is the sole owner and is exclusively borrowed.
        unsafe { self.ptr.as_mut() }
    }
}

impl<T: ?Sized> Drop for PgBox<'_, T> {
    fn drop(&mut self) {
        // SAFETY: the context outlives this uniquely owned host allocation.
        unsafe {
            ptr::drop_in_place(self.ptr.as_ptr());
            sift_host_free(self.ptr.as_ptr().cast::<u8>());
        }
    }
}

impl<'a> McxtRef<'a> {
    /// Returns a fresh chunk with room for `len` values, aligned for `T`.
    pub(super) fn allocate<T>(self, len: usize, zero: bool) -> Result<NonNull<T>, SiftError> {
        let bytes = checked_array_bytes::<T>(len)?;
        let raw = palloc_aligned_in_checked(self.as_ptr(), bytes, align_of::<T>(), zero)?;
        NonNull::new(raw.cast()).ok_or_else(|| SiftError::invariant("null host allocation"))
    }

    /// Moves `value` into the context, which frees it on reset. A value with a destructor needs
    /// [`boxed`](Self::boxed) or [`own`](Self::own).
    pub fn alloc<T>(self, value: T) -> Result<&'a mut T, SiftError> {
        const {
            assert!(!core::mem::needs_drop::<T>(), "a context frees memory without running destructors");
        }
        Ok(self.boxed(value)?.leak())
    }

    /// Copies `values` into the context, which frees the copy on reset.
    pub fn alloc_slice<T: Copy>(self, values: &[T]) -> Result<&'a mut [T], SiftError> {
        Ok(self.copy_slice(values)?.leak())
    }

    /// Returns `len` zeroed values that the context frees on reset.
    pub fn alloc_zeroed_slice<T: FromZeros>(self, len: usize) -> Result<&'a mut [T], SiftError> {
        Ok(self.zeroed_slice(len)?.leak())
    }

    pub fn boxed<T>(self, value: T) -> Result<PgBox<'a, T>, SiftError> {
        let ptr = self.allocate::<T>(1, false)?;
        // SAFETY: one aligned slot is uniquely owned and not yet initialized.
        unsafe { ptr.write(value) };
        Ok(PgBox { ptr, context: PhantomData, owned: PhantomData })
    }

    pub fn zeroed<T: FromZeros>(self) -> Result<PgBox<'a, T>, SiftError> {
        Ok(PgBox { ptr: self.allocate::<T>(1, true)?, context: PhantomData, owned: PhantomData })
    }

    pub fn zeroed_slice<T: FromZeros>(self, len: usize) -> Result<PgSlice<'a, T>, SiftError> {
        let ptr = self.allocate::<T>(len, true)?;
        Ok(PgBox { ptr: NonNull::slice_from_raw_parts(ptr, len), context: PhantomData, owned: PhantomData })
    }

    pub fn copy_slice<T: Copy>(self, values: &[T]) -> Result<PgSlice<'a, T>, SiftError> {
        let mut copy = PgVec::with_capacity_in(self, values.len())?;
        copy.extend_from_slice(values)?;
        copy.into_slice()
    }
}
