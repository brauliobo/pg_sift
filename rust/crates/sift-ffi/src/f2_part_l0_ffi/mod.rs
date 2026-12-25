//! Live C-ABI FFI cutover for `sift-granule`, `sift-f2-part`,
//! `sift-f2-l0`, `sift-f2-wire`, and `sift-f2-fsm`.

pub mod cfilt_kern;
pub mod cfilt_types;
pub mod cfilt_vert;
pub mod delvec_l0_wire;
pub mod rdep;
pub mod rdep_read;
pub mod rowbuf_reorder;
pub mod rowbuf_sort;
pub mod vers_codec;
pub mod zone_verdict;

use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf};

use crate::c_host::{sift_host_alloc, sift_host_free};

/// Allocates `bytes` (zeroed when `zero` is true) in `cx` (or `CurrentMemoryContext`
/// when `cx` is null) via `sift_host_alloc`, never unwinding or longjmping through Rust.
pub(crate) unsafe fn host_alloc_raw(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    let sz = bytes.max(1);
    // SAFETY: `sift_host_alloc` wraps host allocation in `SIFT_HOST_TRY` and never longjmps.
    unsafe { sift_host_alloc(cx, ptr::null_mut(), sz, align, zero, &mut eb) }
}

/// Allocates and copies `old_len` bytes into a new `new_len`-byte host buffer in `cx`,
/// freeing `old_ptr` when non-null. Avoids depending on `sift_host_realloc` in C shims.
pub(crate) unsafe fn host_grow_copy(
    cx: *mut HostMemCtx,
    old_ptr: *mut c_void,
    old_len: usize,
    new_len: usize,
    align: usize,
) -> *mut c_void {
    // SAFETY: delegates to `host_alloc_raw` in `cx`.
    let dst = unsafe { host_alloc_raw(cx, new_len, align, false) };
    if dst.is_null() {
        return ptr::null_mut();
    }
    if !old_ptr.is_null() && old_len > 0 {
        let copy_len = old_len.min(new_len);
        // SAFETY: `old_ptr` holds at least `copy_len` bytes and `dst` is a disjoint allocation.
        unsafe {
            ptr::copy_nonoverlapping(old_ptr.cast::<u8>(), dst.cast::<u8>(), copy_len);
            sift_host_free(old_ptr);
        }
    } else if !old_ptr.is_null() {
        // SAFETY: `old_ptr` was allocated via host memory context.
        unsafe { sift_host_free(old_ptr) };
    }
    dst
}
