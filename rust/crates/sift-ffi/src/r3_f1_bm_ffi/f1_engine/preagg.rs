//! Format 1 range-count FFI (`f1_pg_pagg.c`).

use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};

unsafe extern "C" {
    fn sift_r3_eng_range_count_begin(
        a: *const c_void,
        scan: *const c_void,
        cx: *mut c_void,
        next: *mut c_void,
        out_sink: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// # Safety
/// `a`, `scan`, `cx`, `next`, `out_sink`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_range_count_begin(
    a: *const c_void,
    scan: *const c_void,
    cx: *mut c_void,
    next: *mut c_void,
    out_sink: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: constructs F1 range-count unit sink.
        crate::guard::host_try(|heb| unsafe {
            sift_r3_eng_range_count_begin(a, scan, cx, next, out_sink, heb)
        })
    })
}
