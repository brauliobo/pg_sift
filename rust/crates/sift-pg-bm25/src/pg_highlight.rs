//! `SiftTokenC` layout shared with `index_access::host_funcs`.

use core::ffi::c_char;

/// C-ABI mirror of `SiftToken` in `src/bm25/analyze/analyze.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTokenC {
    pub str_ptr: *const c_char,
    pub len: u16,
    pub pos: u32,
    pub start: u32,
    pub end: u32,
}
