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
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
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
    pub fn grow(&mut self, cap: usize) -> Result<(), SiftError> {
        if cap < self.len {
            return Err(SiftError::invariant("host array would truncate live elements"));
        }
        let bytes = sift_pg_base::pg::mem::checked_array_bytes::<T>(cap)?.max(1);
        let old = *self.storage;
        let cx = sift_pg_base::pg::mem::context_ptr(self.context);
        let realloc = cx.is_null() && !old.is_null();
        let mut eb = SiftErrBuf::default();
        unsafe {
            let dst = if realloc {
                sift_host_realloc(old.cast(), ptr::null_mut(), bytes, &mut eb)
            } else {
                sift_host_alloc(cx, ptr::null_mut(), bytes, align_of::<T>(), false, &mut eb)
            };
            if dst.is_null() {
                let status = SiftStatus::from_u32(eb.status);
                return Err(sift_pg_base::guard::err_from_buf(
                    if status.is_ok() { SiftStatus::ErrOom } else { status },
                    &eb,
                ));
            }
            if !realloc && !old.is_null() {
                crate::guard::copy_opt(old.cast::<core::mem::MaybeUninit<T>>(), dst.cast(), self.len);
                crate::guard::free_opt(old);
            }
            *self.storage = dst.cast();
        }
        Ok(())
    }
    fn reserve_one<C: Copy + TryFrom<usize> + TryInto<usize>>(&mut self, cap: &mut C) -> Result<(), SiftError> {
        let current = (*cap).try_into().map_err(|_| SiftError::invariant("invalid host array capacity"))?;
        if self.len < current {
            return Ok(());
        }
        let next = current
            .checked_mul(2)
            .map(|n| n.max(64))
            .filter(|&n| n > self.len)
            .ok_or_else(|| SiftError::range("host array capacity overflow"))?;
        let new_cap = C::try_from(next).map_err(|_| SiftError::range("host array capacity overflow"))?;
        self.grow(next)?;
        *cap = new_cap;
        Ok(())
    }
}
