use crate::host_helpers::{cstr_bytes, host_limit};
use core::ffi::{CStr, c_char, c_int};

use sift_col_am::options::parse_compression_policy;
use sift_table_am::cost::clamp_row_est;
pub use sift_table_f1::options::format_int_text as sift_rs_tbl_f1_opt_int_text;
use sift_table_f1::options::{F1OptId, OPTION_NAMES, SIFT_TBL_WBUF_MIN_KB, check_int};
use sift_table_f2::options::option_kind;
pub extern "C" fn sift_rs_tbl_clamp_row_est(nrows: f64) -> f64 {
    clamp_row_est(nrows)
}
pub unsafe extern "C" fn sift_tbl_f2_option_known(name: *const c_char) -> bool {
    let Ok(s) = core::str::from_utf8(unsafe { cstr_bytes(name) }) else {
        return false;
    };
    option_kind(s).is_some()
}
pub fn sift_rs_tbl_f2_option_kind(name: &CStr) -> c_int {
    name.to_str().ok().and_then(option_kind).map_or(-1, |i| i as i32)
}
pub fn sift_rs_tbl_f2_check_compression(value: &CStr) -> bool {
    let Ok(s) = value.to_str() else {
        return false;
    };
    if s.contains(';') { sift_codec::validate_policy_list(s).is_ok() } else { parse_compression_policy(s).is_ok() }
}
pub fn sift_rs_tbl_f1_opt_find(name: &CStr) -> c_int {
    OPTION_NAMES.iter().position(|&n| n == name).map_or(-1, |i| i as i32)
}
pub fn sift_rs_tbl_f1_opt_check_int(id: c_int, v: c_int, min_default: c_int, max_val: c_int) -> Result<(), String> {
    let min_eff = if id == F1OptId::WriteBufferLimit as i32 {
        host_limit(c"tbl_wbuf_min_kb", i64::from(SIFT_TBL_WBUF_MIN_KB)) as i32
    } else {
        min_default
    };
    check_int(id, v, min_eff, max_val)
}
