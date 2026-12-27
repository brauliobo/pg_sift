#[cfg(feature = "host-pg")]
pub mod col;
pub mod extent;
pub mod filter;
pub mod format_ux;
pub mod range;
pub mod span;
pub mod tidbridge;
pub mod tidbridge_probe;
pub use crate::abi::consts::{SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};
use crate::c::{sift_host_alloc, sift_host_free, sift_host_realloc};
pub use crate::sys::common::SIFT_SB_SHIFT;
use core::ffi::c_void;
use core::ptr;
pub use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{HostMemCtx, SiftErrBuf};
pub use sift_pg_base::abi::engine::{BLOCK_PAGES as SIFT_BLK_PAGES, SIFT_BLK_SHIFT};
#[inline]
pub unsafe fn host_alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> *mut c_void {
    let mut eb = SiftErrBuf::default();
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), align, zero, &mut eb) }
}
#[inline]
pub unsafe fn host_free_ptr(p: *mut c_void) {
    if !p.is_null() {
        unsafe { sift_host_free(p) };
    }
}
pub unsafe fn host_grow_copy(
    cx: *mut HostMemCtx,
    old_ptr: *mut c_void,
    old_bytes: usize,
    new_bytes: usize,
    align: usize,
) -> *mut c_void {
    unsafe {
        if cx.is_null() && !old_ptr.is_null() {
            let mut eb = SiftErrBuf::default();
            return sift_host_realloc(old_ptr, ptr::null_mut(), new_bytes.max(1), &mut eb);
        }
        let dst = host_alloc_in(cx, new_bytes, align, false);
        if dst.is_null() {
            return ptr::null_mut();
        }
        if !old_ptr.is_null() {
            let copy_len = old_bytes.min(new_bytes);
            if copy_len > 0 {
                ptr::copy_nonoverlapping(old_ptr.cast::<u8>(), dst.cast::<u8>(), copy_len);
            }
            host_free_ptr(old_ptr);
        }
        dst
    }
}
