//! Format 1 build choices, scope reports & help entrypoints
//! (`src/col/f1/build/{choices,scope}.c` cutover).

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_FORMAT_ENDORD, SIFT_COL_FORMAT_SCOPE, SIFT_COL_FORMAT_SEEKORD,
};

unsafe extern "C" {
    fn sift_r3_ch_scope_report(
        index: *mut c_void,
        r: *const c_void,
        s: c_int,
        rows: u64,
        entries: u64,
        before: u64,
        added: u64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bld_minor_lib(minor: c_int) -> *const c_char {
    if minor >= i32::from(SIFT_COL_FORMAT_SCOPE) {
        c"5.0".as_ptr()
    } else if minor >= i32::from(SIFT_COL_FORMAT_SEEKORD) {
        c"4.3".as_ptr()
    } else if minor >= i32::from(SIFT_COL_FORMAT_ENDORD) {
        c"4.0".as_ptr()
    } else {
        c"3.7".as_ptr()
    }
}

/// # Safety
/// `heap`, `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_choices_say(
    heap: *mut c_void,
    index: *mut c_void,
    kinds: c_int,
    build: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        crate::r3_f1_bm_ffi::build::choices_driver::choices_say_impl(heap, index, kinds, build)
    })
}

/// # Safety
/// `fcinfo`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_index_choices(
    fcinfo: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        crate::r3_f1_bm_ffi::build::choices_driver::index_choices_impl(fcinfo)
    })
}

/// # Safety
/// `fcinfo`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_help(fcinfo: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, {
        crate::r3_f1_bm_ffi::build::choices_driver::help_impl(fcinfo)
    })
}

/// # Safety
/// `what`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_refuse(
    what: *const c_char,
    limit: f64,
    entries: u64,
    rows: u64,
    estimated: bool,
    before: f64,
    added: f64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let ws = unsafe { core::ffi::CStr::from_ptr(what) }
            .to_str()
            .unwrap_or("");
        Err(crate::r3_f1_bm_ffi::build::spill_orch::scope_refuse_err(
            ws, limit, entries, rows, estimated, before, added,
        ))
    })
}

/// # Safety
/// `index`, `r`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_report(
    index: *mut c_void,
    r: *const c_void,
    s: c_int,
    rows: u64,
    entries: u64,
    before: u64,
    added: u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: checks multiplicity limit and emits scope build NOTICE.
        crate::guard::host_try(|heb| unsafe {
            sift_r3_ch_scope_report(index, r, s, rows, entries, before, added, heb)
        })
    })
}
