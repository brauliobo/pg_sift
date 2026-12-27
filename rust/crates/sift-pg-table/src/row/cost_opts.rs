use crate::host_helpers::{cstr_bytes, host_limit, host_strdup_bytes, write_err};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::options::parse_compression_policy;
use sift_table_am::cost::clamp_row_est;
use sift_table_f1::options::{
    F1OptId, OPTION_NAMES, SIFT_TBL_WBUF_MIN_KB, check_int, format_int_text,
};
use sift_table_f2::options::{
    F2_OPTION_NAMES, SIFT_TBL_F2_OPTIONS, option_default as f2_option_default, option_kind,
};
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_tbl_clamp_row_est(nrows: f64) -> f64 {
    clamp_row_est(nrows)
}
#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub struct CStrPtr(*const c_char);
unsafe impl Sync for CStrPtr {}
#[unsafe(no_mangle)]
pub static sift_tbl_f2_option_names: [CStrPtr; SIFT_TBL_F2_OPTIONS] = [
    CStrPtr(F2_OPTION_NAMES[0].as_ptr()),
    CStrPtr(F2_OPTION_NAMES[1].as_ptr()),
    CStrPtr(F2_OPTION_NAMES[2].as_ptr()),
    CStrPtr(F2_OPTION_NAMES[3].as_ptr()),
    CStrPtr(F2_OPTION_NAMES[4].as_ptr()),
    CStrPtr(F2_OPTION_NAMES[5].as_ptr()),
    CStrPtr(F2_OPTION_NAMES[6].as_ptr()),
    CStrPtr(F2_OPTION_NAMES[7].as_ptr()),
    CStrPtr(F2_OPTION_NAMES[8].as_ptr()),
    CStrPtr(F2_OPTION_NAMES[9].as_ptr()),
    CStrPtr(F2_OPTION_NAMES[10].as_ptr()),
    CStrPtr(F2_OPTION_NAMES[11].as_ptr()),
    CStrPtr(F2_OPTION_NAMES[12].as_ptr()),
];
pub unsafe extern "C" fn sift_tbl_f2_option_known(name: *const c_char) -> bool {
    let Ok(s) = core::str::from_utf8(unsafe { cstr_bytes(name) }) else {
        return false;
    };
    option_kind(s).is_some()
}
pub unsafe fn sift_rs_tbl_f2_option_kind(name: *const c_char) -> c_int {
    let Ok(s) = core::str::from_utf8(unsafe { cstr_bytes(name) }) else {
        return -1;
    };
    option_kind(s).map_or(-1, |i| i as c_int)
}
pub unsafe fn sift_rs_tbl_f2_option_default(
    name: *const c_char,
    dead_rewrite_pct: c_int,
    async_maint: bool,
    setting_out: *mut *const c_char,
) -> *mut c_char {
    unsafe {
        if !setting_out.is_null() {
            *setting_out = ptr::null();
        }
        let s = core::str::from_utf8(cstr_bytes(name)).unwrap_or("");
        let def = f2_option_default(s, dead_rewrite_pct, async_maint);
        if !setting_out.is_null() {
            let guc_ptr = match def.cluster_setting {
                Some("sift.dead_rewrite_pct") => c"sift.dead_rewrite_pct".as_ptr(),
                Some("sift.async_maintenance") => c"sift.async_maintenance".as_ptr(),
                _ => ptr::null(),
            };
            *setting_out = guc_ptr;
        }
        host_strdup_bytes(ptr::null_mut(), def.value.as_bytes())
    }
}
pub unsafe fn sift_rs_tbl_f2_check_compression(value: *const c_char) -> bool {
    let Ok(s) = core::str::from_utf8(unsafe { cstr_bytes(value) }) else {
        return false;
    };
    if s.contains(';') {
        sift_codec::validate_policy_list(s).is_ok()
    } else {
        parse_compression_policy(s).is_ok()
    }
}
pub unsafe fn sift_rs_tbl_f1_opt_find(name: *const c_char) -> c_int {
    let bytes = unsafe { cstr_bytes(name) };
    OPTION_NAMES
        .iter()
        .position(|n| n.to_bytes() == bytes)
        .map_or(-1, |i| i as c_int)
}
pub fn sift_rs_tbl_f1_opt_name(id: c_int) -> *const c_char {
    OPTION_NAMES
        .get(id as usize)
        .map_or(ptr::null(), |n| n.as_ptr())
}
pub unsafe fn sift_rs_tbl_f1_opt_int_text(v: c_int, unit_kind: c_int) -> *mut c_char {
    let text = format_int_text(v, unit_kind);
    unsafe { host_strdup_bytes(ptr::null_mut(), text.as_bytes()) }
}
pub unsafe fn sift_rs_tbl_f1_opt_check_int(
    id: c_int,
    v: c_int,
    min_default: c_int,
    max_val: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let min_eff = if id == F1OptId::WriteBufferLimit as c_int {
        host_limit(c"tbl_wbuf_min_kb", i64::from(SIFT_TBL_WBUF_MIN_KB)) as c_int
    } else {
        min_default
    };
    if let Err(detail) = check_int(id, v, min_eff, max_val) {
        unsafe { write_err(err, SiftStatus::ErrInvalidParam, "", &detail, "") };
        return SiftStatus::ErrInvalidParam;
    }
    SiftStatus::Ok
}
