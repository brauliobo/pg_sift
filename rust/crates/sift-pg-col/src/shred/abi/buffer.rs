use super::{ShredContext, pay_limit_err};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{err_from_buf, opt_slice, opt_slice_mut};
use sift_pg_base::view::counted_mut;
use sift_pg_core::c::{sift_host_free, sift_host_realloc};

/// Zero-initialized in the C record. The context reclaims any allocation left at teardown.
#[repr(transparent)]
#[derive(Debug)]
pub(super) struct ShredBuffer<T>(*mut T);

impl<T: Copy> ShredBuffer<T> {
    pub(super) fn is_null(&self) -> bool {
        self.0.is_null()
    }

    pub(super) fn grow(&mut self, cx: &ShredContext, count: usize) -> Result<(), SiftError> {
        if self.is_null() {
            self.0 = cx.alloc(count, false)?;
        } else {
            let bytes = count.checked_mul(size_of::<T>()).ok_or_else(pay_limit_err)?;
            let mut eb = SiftErrBuf::default();
            // SAFETY: only this buffer owns the allocation, and failure leaves it intact.
            let q = unsafe { sift_host_realloc(self.0.cast(), ptr::null_mut(), bytes.max(1), &mut eb) };
            if q.is_null() {
                return Err(err_from_buf(SiftStatus::from_u32(eb.status), &eb));
            }
            self.0 = q.cast();
        }
        Ok(())
    }

    pub(super) fn release(&mut self) {
        if !self.is_null() {
            unsafe { sift_host_free(core::mem::replace(&mut self.0, ptr::null_mut())) };
        }
    }

    pub(super) fn release_large(&mut self, cap: &mut u32, retain: u32) {
        if *cap > retain {
            self.release();
            *cap = 0;
        }
    }

    /// The caller has initialized the first n slots.
    pub(super) fn slice(&self, n: usize) -> &[T] {
        unsafe { opt_slice(self.0, n) }
    }

    pub(super) fn slice_mut(&mut self, n: usize) -> &mut [T] {
        unsafe { opt_slice_mut(self.0, n) }
    }

    /// The caller has reserved slot i, which may still be uninitialized.
    pub(super) fn write(&mut self, i: usize, value: T) {
        unsafe {
            counted_mut(self.0.cast::<MaybeUninit<T>>(), i + 1)[i].write(value);
        }
    }

    pub(super) fn copy_at(&mut self, offset: usize, values: &[T]) {
        unsafe {
            let dst = counted_mut(self.0.cast::<MaybeUninit<T>>(), offset + values.len());
            for (slot, &v) in dst[offset..].iter_mut().zip(values) {
                slot.write(v);
            }
        }
    }
}

impl ShredBuffer<u32> {
    pub(super) fn clear_slots(&mut self, count: usize) {
        unsafe { self.0.write_bytes(0, count) }
    }
}
