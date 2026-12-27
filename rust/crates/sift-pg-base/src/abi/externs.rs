//! Canonical host-independent libc / embedded-compatible `extern "C"` declarations.
//!
//! Shared across both `host-pg` and `host-embed` builds.

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf};

unsafe extern "C" {
    pub fn MemoryContextDelete(cx: *mut HostMemCtx);
    pub fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    pub fn dlclose(handle: *mut c_void) -> c_int;
    pub fn getpid() -> c_int;
    pub fn sift_host_current_mcxt() -> *mut HostMemCtx;
    pub fn sift_host_alloc_huge(
        cx: *mut HostMemCtx,
        bytes: usize,
        align: usize,
        zero: bool,
        err: *mut SiftErrBuf,
    ) -> *mut c_void;
}
