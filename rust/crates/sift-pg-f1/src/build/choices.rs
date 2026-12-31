use crate::abi::bm::{SIFT_COL_FORMAT_ENDORD, SIFT_COL_FORMAT_SCOPE, SIFT_COL_FORMAT_SEEKORD};

use core::ffi::{c_char, c_int};

pub fn sift_rs_bld_minor_lib(minor: c_int) -> *const c_char {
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
pub(crate) use crate::build::choices_driver::choices_say_impl as sift_rs_col_choices_say;
pub(crate) use crate::build::choices_driver::help_impl as sift_rs_help;
pub(crate) use crate::build::choices_driver::index_choices_impl as sift_rs_col_index_choices;
pub unsafe fn sift_rs_scope_refuse(
    what: *const c_char,
    limit: f64,
    entries: u64,
    rows: u64,
    estimated: bool,
    before: f64,
    added: f64,
) -> Result<(), sift_host::SiftError> {
    let ws = unsafe { sift_pg_base::guard::cstr_or_empty(what) };
    crate::build::spill_orch::scope_refuse(ws, limit, entries, rows, estimated, before, added)
}
