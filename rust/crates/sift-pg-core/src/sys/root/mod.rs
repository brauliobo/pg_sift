#[cfg(feature = "host-pg")]
pub mod col;
pub mod extent;
pub mod filter;
pub mod format_ux;
pub mod range;
pub mod tidbridge;
pub mod tidbridge_probe;
pub use crate::abi::consts::{SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};
use crate::c::{sift_host_alloc, sift_host_realloc};
pub use crate::sys::common::SIFT_SB_SHIFT;
use core::ptr;
pub use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{HostMemCtx, SiftErrBuf};
pub use sift_pg_base::abi::engine::{BLOCK_PAGES as SIFT_BLK_PAGES, SIFT_BLK_SHIFT};
#[inline]
pub unsafe fn host_alloc_in(cx: *mut HostMemCtx, bytes: usize, align: usize, zero: bool) -> *mut u8 {
    let mut eb = SiftErrBuf::default();
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), align, zero, &mut eb) }
}

/// Exclusive access to a host allocation through its owning record.
#[derive(Debug)]
pub struct HostArray<'a, T> {
    storage: &'a mut *mut T,
    context: Option<&'a HostMemCtx>,
    len: usize,
}
impl<'a, T> HostArray<'a, T> {
    /// The slot owns at least len elements (possibly uninitialized). Its context must outlive the array.
    pub unsafe fn borrow(context: *mut HostMemCtx, storage: &'a mut *mut T, len: usize) -> Self {
        Self { storage, context: unsafe { context.as_ref() }, len }
    }
    pub fn grow(&mut self, cap: usize) -> bool {
        let Ok(layout) = core::alloc::Layout::array::<T>(cap) else {
            return false;
        };
        if cap < self.len {
            return false;
        }
        let old = *self.storage;
        unsafe {
            let dst = if self.context.is_none() && !old.is_null() {
                let mut eb = SiftErrBuf::default();
                sift_host_realloc(old.cast(), ptr::null_mut(), layout.size().max(1), &mut eb).cast()
            } else {
                let cx = self.context.map_or(ptr::null_mut(), |cx| ptr::from_ref(cx).cast_mut());
                let dst = host_alloc_in(cx, layout.size(), layout.align(), false).cast::<T>();
                if !dst.is_null() && !old.is_null() {
                    crate::guard::copy_opt(old.cast::<core::mem::MaybeUninit<T>>(), dst.cast(), self.len);
                    crate::guard::free_opt(old);
                }
                dst
            };
            if dst.is_null() {
                return false;
            }
            *self.storage = dst;
            true
        }
    }
    fn reserve_one<C: Copy + TryFrom<usize> + TryInto<usize>>(&mut self, cap: &mut C) -> bool {
        let Ok(current) = (*cap).try_into() else {
            return false;
        };
        if self.len < current {
            return true;
        }
        let next = current.saturating_mul(2).max(64);
        let Ok(new_cap) = C::try_from(next) else {
            return false;
        };
        if next <= self.len || !self.grow(next) {
            return false;
        }
        *cap = new_cap;
        true
    }
}
