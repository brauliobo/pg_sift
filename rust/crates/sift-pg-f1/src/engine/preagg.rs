//! Format 1 range-count FFI (`f1_pg_pagg.c`).

use core::ffi::c_void;

use crate::engine::pg::pagg_rc::sift_r3_eng_range_count_begin;

/// # Safety
/// `a`, `scan`, `cx`, `next`, `out_sink` must be valid per the C-ABI contract.
pub(crate) unsafe fn sift_rs_f1_range_count_begin(
    a: *const c_void,
    scan: *const c_void,
    cx: *mut c_void,
    next: *mut c_void,
    out_sink: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: constructs F1 range-count unit sink.
    unsafe { sift_r3_eng_range_count_begin(a, scan, cx, next, out_sink) }
}
