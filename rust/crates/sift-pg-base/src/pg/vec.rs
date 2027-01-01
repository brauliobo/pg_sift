use core::{
    mem::{ManuallyDrop, MaybeUninit},
    ops::{Deref, DerefMut},
    ptr::{self, NonNull},
};
use sift_host::SiftError;

use super::{McxtRef, PgBox, PgSlice, checked_array_bytes, checked_grow_cap, repalloc_checked, scratch::allocate};
use crate::c::sift_host_free;

/// Growable array whose storage is one palloc chunk charged to its context.
///
/// An empty vector owns no chunk. Growth doubles the capacity and keeps the chunk in its context,
/// whichever context is current.
#[derive(Debug)]
pub struct PgVec<'a, T> {
    ptr: NonNull<T>,
    len: usize,
    cap: usize,
    context: McxtRef<'a>,
}

impl<'a, T> PgVec<'a, T> {
    #[inline]
    pub const fn new_in(context: McxtRef<'a>) -> Self {
        Self { ptr: NonNull::dangling(), len: 0, cap: 0, context }
    }

    pub fn with_capacity_in(context: McxtRef<'a>, cap: usize) -> Result<Self, SiftError> {
        let mut vec = Self::new_in(context);
        if cap > 0 {
            vec.set_capacity(cap)?;
        }
        Ok(vec)
    }

    #[inline]
    pub const fn capacity(&self) -> usize {
        self.cap
    }

    /// Makes room for `extra` more values, at least doubling the capacity when it grows.
    #[inline]
    pub fn reserve(&mut self, extra: usize) -> Result<(), SiftError> {
        if extra <= self.cap - self.len {
            return Ok(());
        }
        self.grow(extra)
    }

    #[inline]
    pub fn push(&mut self, value: T) -> Result<(), SiftError> {
        self.reserve(1)?;
        // SAFETY: reserve left at least one uninitialized slot at `len`.
        unsafe { self.ptr.add(self.len).write(value) };
        self.len += 1;
        Ok(())
    }

    pub fn extend_from_slice(&mut self, values: &[T]) -> Result<(), SiftError>
    where
        T: Copy,
    {
        self.reserve(values.len())?;
        // SAFETY: the reserved tail is exclusively owned and cannot overlap a borrowed source.
        unsafe {
            self.ptr.add(self.len).as_ptr().copy_from_nonoverlapping(values.as_ptr(), values.len());
        }
        self.len += values.len();
        Ok(())
    }

    /// Makes the vector `len` values long. New ones are copies of `value`.
    pub fn resize(&mut self, len: usize, value: T) -> Result<(), SiftError>
    where
        T: Copy,
    {
        let extra = len.saturating_sub(self.len);
        self.reserve(extra)?;
        // SAFETY: the reserved tail is exclusively owned.
        unsafe { NonNull::slice_from_raw_parts(self.ptr.add(self.len).cast::<MaybeUninit<T>>(), extra).as_mut() }
            .fill(MaybeUninit::new(value));
        self.len = len;
        Ok(())
    }

    /// Drops the values and keeps the chunk.
    pub fn clear(&mut self) {
        let values = ptr::from_mut::<[T]>(self);
        self.len = 0;
        // SAFETY: the length is already zero, so a panicking destructor cannot cause a second drop.
        unsafe { ptr::drop_in_place(values) };
    }

    /// Turns the vector into a slice that owns the same chunk.
    pub fn into_slice(self) -> Result<PgSlice<'a, T>, SiftError> {
        let ptr = if self.cap == 0 { allocate(self.context, 0, false)? } else { self.ptr };
        let vec = ManuallyDrop::new(self);
        let values = NonNull::slice_from_raw_parts(ptr, vec.len);
        // SAFETY: the vector gives up its only claim on the chunk and its `len` initialized values.
        unsafe { PgBox::from_raw(values.as_ptr()) }.ok_or_else(|| SiftError::invariant("null host allocation"))
    }

    /// Moves the values into memory of Rust.
    pub fn into_vec(mut self) -> Vec<T> {
        let len = core::mem::take(&mut self.len);
        // SAFETY: this vector no longer counts its `len` values, and each of them moves once.
        (0..len).map(|at| unsafe { self.ptr.add(at).read() }).collect()
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self, extra: usize) -> Result<(), SiftError> {
        let needed = self
            .len
            .checked_add(extra)
            .ok_or_else(|| SiftError::oom("vector length overflow", "Reduce requested element count."))?;
        self.set_capacity(checked_grow_cap(self.cap, needed, usize::MAX)?)
    }

    fn set_capacity(&mut self, cap: usize) -> Result<(), SiftError> {
        self.ptr = if self.cap == 0 {
            allocate(self.context, cap, false)?
        } else {
            let bytes = checked_array_bytes::<T>(cap)?;
            // SAFETY: a non-zero capacity owns a live chunk, which stays valid when growth fails.
            let raw = unsafe { repalloc_checked(self.ptr.as_ptr().cast(), bytes) }?;
            NonNull::new(raw.cast()).ok_or_else(|| SiftError::invariant("null host reallocation"))?
        };
        self.cap = cap;
        Ok(())
    }
}

impl<T> Deref for PgVec<'_, T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        // SAFETY: the first `len` values are initialized and borrowed with the vector.
        unsafe { NonNull::slice_from_raw_parts(self.ptr, self.len).as_ref() }
    }
}

impl<T> DerefMut for PgVec<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: the first `len` values are initialized and exclusively borrowed.
        unsafe { NonNull::slice_from_raw_parts(self.ptr, self.len).as_mut() }
    }
}

impl<T> Drop for PgVec<'_, T> {
    fn drop(&mut self) {
        self.clear();
        if self.cap > 0 {
            // SAFETY: a non-zero capacity owns one live chunk.
            unsafe { sift_host_free(self.ptr.as_ptr()) };
        }
    }
}
