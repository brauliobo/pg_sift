use core::{
    marker::PhantomData,
    ops::{Deref, DerefMut},
    ptr::{self, NonNull},
};
use sift_host::SiftError;

use super::{PgMemCtx, checked_array_bytes, palloc_aligned_in_checked, pg_try_call};
use crate::zero::FromZeros;

#[derive(Debug)]
pub struct PgBox<'ctx, T: ?Sized> {
    ptr: NonNull<T>,
    context: PhantomData<&'ctx PgMemCtx>,
    owned: PhantomData<T>,
}

pub type PgSlice<'ctx, T> = PgBox<'ctx, [T]>;

impl<T: ?Sized> Deref for PgBox<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the initialized allocation lives until this owner drops.
        unsafe { self.ptr.as_ref() }
    }
}

impl<T: ?Sized> DerefMut for PgBox<'_, T> {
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
            crate::c::sift_host_free(self.ptr.cast::<u8>().as_ptr());
        }
    }
}

impl PgMemCtx {
    fn allocate<T>(&self, len: usize, zero: bool) -> Result<NonNull<T>, SiftError> {
        let bytes = checked_array_bytes::<T>(len)?;
        let cx = self.as_ptr();
        // SAFETY: the live context is borrowed and only scalar arguments cross PG_TRY.
        let raw = unsafe {
            pg_try_call(|| palloc_aligned_in_checked(cx, bytes, align_of::<T>(), zero))
        }??;
        NonNull::new(raw.cast()).ok_or_else(|| SiftError::invariant("null host allocation"))
    }

    pub fn boxed<T>(&self, value: T) -> Result<PgBox<'_, T>, SiftError> {
        let ptr = self.allocate::<T>(1, false)?;
        // SAFETY: one aligned slot is uniquely owned and not yet initialized.
        unsafe { ptr.write(value) };
        Ok(PgBox {
            ptr,
            context: PhantomData,
            owned: PhantomData,
        })
    }

    pub fn copy_slice<T: Copy>(&self, values: &[T]) -> Result<PgSlice<'_, T>, SiftError> {
        let ptr = self.allocate::<T>(values.len(), false)?;
        // SAFETY: the fresh allocation cannot overlap the initialized source.
        unsafe {
            ptr.as_ptr()
                .copy_from_nonoverlapping(values.as_ptr(), values.len())
        };
        Ok(PgBox {
            ptr: NonNull::slice_from_raw_parts(ptr, values.len()),
            context: PhantomData,
            owned: PhantomData,
        })
    }
}

pub fn alloc_slice_in<T: FromZeros>(
    cx: &PgMemCtx,
    len: usize,
) -> Result<PgSlice<'_, T>, SiftError> {
    let ptr = cx.allocate::<T>(len, true)?;
    Ok(PgBox {
        ptr: NonNull::slice_from_raw_parts(ptr, len),
        context: PhantomData,
        owned: PhantomData,
    })
}

pub fn alloc_val_in<T: FromZeros>(cx: &PgMemCtx) -> Result<PgBox<'_, T>, SiftError> {
    cx.boxed(T::new_zeroed())
}
