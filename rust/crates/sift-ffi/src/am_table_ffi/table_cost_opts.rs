//! C-ABI FFI exports for `sift_table` fetch pricing (`src/table/fetch_price.c`),
//! Format 2 options (`src/table/f2/options.c`), and Format 1 options (`src/table/f1/options.c`).
//! Backed by `sift-table-am`, `sift-table-f2`, `sift-table-f1`, and `sift-col-am`.

use core::ffi::{CStr, c_char, c_int};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_am::options::parse_compression_policy;
use sift_table_am::cost::clamp_row_est;
use sift_table_f1::options::{F1_OPT_COUNT, F1OptId, SIFT_TBL_WBUF_MIN_KB};
use sift_table_f2::options::{
    F2_HIDDEN_OPTION_NAMES, F2_OPTION_NAMES, SIFT_TBL_F2_OPTIONS,
    option_default as f2_option_default, option_known as f2_option_known,
};

use crate::am_table_ffi::host_helpers::{cstr_bytes, host_limit, host_strdup_bytes, write_err};

// ============================================================================
// 1. `table/fetch_price.c` -> `sift_rs_tbl_clamp_row_est`
// ============================================================================

/// Clamps an estimated row count identically to PostgreSQL `clamp_row_est`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_tbl_clamp_row_est(nrows: f64) -> f64 {
    clamp_row_est(nrows)
}

// ============================================================================
// 2. `table/f2/options.c` -> option tables, defaults, validation
// ============================================================================

const F2_OPT_CSTRS: [&CStr; SIFT_TBL_F2_OPTIONS] = [
    c"compression",
    c"key_order",
    c"paths",
    c"dead_rewrite_pct",
    c"auto_defrag",
    c"scope",
    c"connect",
    c"preagg",
    c"sketches",
    c"time_slice",
    c"skip_index",
    c"compact_l0_threshold",
    c"dead_scale_factor",
];

/// Sync-wrapper for exporting static `*const c_char` pointer tables to C.
#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub struct CStrPtr(*const c_char);

// SAFETY: pointers refer exclusively to immutable `'static` C string literals.
unsafe impl Sync for CStrPtr {}

/// Exported `const char *const sift_tbl_f2_option_names[13]` matching `src/table/f2/tbl.h`.
#[unsafe(no_mangle)]
pub static sift_tbl_f2_option_names: [CStrPtr; SIFT_TBL_F2_OPTIONS] = [
    CStrPtr(F2_OPT_CSTRS[0].as_ptr()),
    CStrPtr(F2_OPT_CSTRS[1].as_ptr()),
    CStrPtr(F2_OPT_CSTRS[2].as_ptr()),
    CStrPtr(F2_OPT_CSTRS[3].as_ptr()),
    CStrPtr(F2_OPT_CSTRS[4].as_ptr()),
    CStrPtr(F2_OPT_CSTRS[5].as_ptr()),
    CStrPtr(F2_OPT_CSTRS[6].as_ptr()),
    CStrPtr(F2_OPT_CSTRS[7].as_ptr()),
    CStrPtr(F2_OPT_CSTRS[8].as_ptr()),
    CStrPtr(F2_OPT_CSTRS[9].as_ptr()),
    CStrPtr(F2_OPT_CSTRS[10].as_ptr()),
    CStrPtr(F2_OPT_CSTRS[11].as_ptr()),
    CStrPtr(F2_OPT_CSTRS[12].as_ptr()),
];

/// Returns true when `name` is a documented or hidden Format 2 `sift_table` option.
///
/// # Safety
/// `name` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_option_known(name: *const c_char) -> bool {
    // SAFETY: caller guarantees valid C string when non-null.
    let Ok(s) = core::str::from_utf8(unsafe { cstr_bytes(name) }) else {
        return false;
    };
    f2_option_known(s)
}

/// Returns the documented option index `0..12`, hidden index `100..112`, or `-1` if unknown.
///
/// # Safety
/// `name` must be null or a valid NUL-terminated C string.
pub(crate) unsafe fn sift_rs_tbl_f2_option_kind(name: *const c_char) -> c_int {
    // SAFETY: caller guarantees valid C string when non-null.
    let Ok(s) = core::str::from_utf8(unsafe { cstr_bytes(name) }) else {
        return -1;
    };
    if let Some(idx) = F2_OPTION_NAMES.iter().position(|&n| n == s) {
        return idx as c_int;
    }
    if let Some(idx) = F2_HIDDEN_OPTION_NAMES.iter().position(|&n| n == s) {
        return 100 + idx as c_int;
    }
    -1
}

/// Computes the default text and optional backing cluster GUC name for a Format 2 option.
///
/// # Safety
/// `name` must be a valid C string; `setting_out` must be a valid writable pointer.
pub(crate) unsafe fn sift_rs_tbl_f2_option_default(
    name: *const c_char,
    dead_rewrite_pct: c_int,
    async_maint: bool,
    setting_out: *mut *const c_char,
) -> *mut c_char {
    if !setting_out.is_null() {
        // SAFETY: caller guarantees `setting_out` is writable.
        unsafe { *setting_out = ptr::null() };
    }
    // SAFETY: caller guarantees valid C string.
    let s = core::str::from_utf8(unsafe { cstr_bytes(name) }).unwrap_or("");
    let def = f2_option_default(s, dead_rewrite_pct, async_maint);
    if !setting_out.is_null() {
        let guc_ptr = match def.cluster_setting {
            Some("sift.dead_rewrite_pct") => c"sift.dead_rewrite_pct".as_ptr(),
            Some("sift.async_maintenance") => c"sift.async_maintenance".as_ptr(),
            _ => ptr::null(),
        };
        // SAFETY: caller guarantees `setting_out` is writable.
        unsafe { *setting_out = guc_ptr };
    }
    // SAFETY: allocates in `CurrentMemoryContext`.
    unsafe { host_strdup_bytes(ptr::null_mut(), def.value.as_bytes()) }
}

/// Validates a Format 2 `compression` option string via `sift-col-am` / `sift-codec`.
///
/// # Safety
/// `value` must be a valid NUL-terminated C string.
pub(crate) unsafe fn sift_rs_tbl_f2_check_compression(value: *const c_char) -> bool {
    // SAFETY: caller guarantees valid C string.
    let Ok(s) = core::str::from_utf8(unsafe { cstr_bytes(value) }) else {
        return false;
    };
    if s.contains(';') {
        sift_codec::validate_policy_list(s).is_ok()
    } else {
        parse_compression_policy(s).is_ok()
    }
}

// ============================================================================
// 3. `table/f1/options.c` -> option lookup, canonical int formatting, range check
// ============================================================================

const F1_OPT_CSTRS: [&CStr; F1_OPT_COUNT] = [
    c"write_buffer_limit",
    c"wide_rows",
    c"inline_promote",
    c"async_promote",
    c"backpressure",
    c"hot_update",
    c"bulk_groups",
    c"dict_lookup",
    c"key_table",
    c"compression",
    c"dead_rewrite_pct",
    c"auto_defrag",
    c"auto_defrag_free_pct",
    c"auto_defrag_budget",
    c"auto_defrag_coalesce",
    c"auto_defrag_indexes",
    c"key_order",
];

/// Returns the `SiftTblOptId` (`0..16`) for `name`, or `-1` if unknown.
///
/// # Safety
/// `name` must be null or a valid NUL-terminated C string.
pub(crate) unsafe fn sift_rs_tbl_f1_opt_find(name: *const c_char) -> c_int {
    // SAFETY: caller guarantees valid C string when non-null.
    let Ok(s) = core::str::from_utf8(unsafe { cstr_bytes(name) }) else {
        return -1;
    };
    match F1OptId::from_name(s) {
        Ok(id) => id as c_int,
        Err(_) => -1,
    }
}

/// Returns the static C string name for `SiftTblOptId` (`0..16`), or null if out of range.
pub(crate) fn sift_rs_tbl_f1_opt_name(id: c_int) -> *const c_char {
    if id < 0 || (id as usize) >= F1_OPT_COUNT {
        ptr::null()
    } else {
        F1_OPT_CSTRS[id as usize].as_ptr()
    }
}

/// Formats an integer option value using PostgreSQL GUC unit conventions (`kB`/`MB`/`GB`).
///
/// `unit_kind`: `0` = plain, `1` = KB, `2` = MB.
///
/// # Safety
/// Allocates in `CurrentMemoryContext`.
pub(crate) unsafe fn sift_rs_tbl_f1_opt_int_text(v: c_int, unit_kind: c_int) -> *mut c_char {
    let text = if unit_kind == 1 && v != 0 {
        if v % (1024 * 1024) == 0 {
            format!("{}GB", v / (1024 * 1024))
        } else if v % 1024 == 0 {
            format!("{}MB", v / 1024)
        } else {
            format!("{v}kB")
        }
    } else if unit_kind == 2 && v != 0 {
        if v % 1024 == 0 {
            format!("{}GB", v / 1024)
        } else {
            format!("{v}MB")
        }
    } else {
        format!("{v}")
    };
    // SAFETY: allocates in `CurrentMemoryContext`.
    unsafe { host_strdup_bytes(ptr::null_mut(), text.as_bytes()) }
}

/// Validates integer range and special rules for Format 1 option `id`.
///
/// Returns `SiftStatus::Ok` on success, or writes detail message to `err` and returns
/// `SiftStatus::ErrInvalidParam`.
///
/// # Safety
/// `err` must be null or a valid writable `SiftErrBuf`.
pub(crate) unsafe fn sift_rs_tbl_f1_opt_check_int(
    id: c_int,
    v: c_int,
    min_default: c_int,
    max_val: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let min_eff = if id == F1OptId::WriteBufferLimit as c_int {
        host_limit(c"tbl_wbuf_min_kb", i64::from(SIFT_TBL_WBUF_MIN_KB)) as c_int
    } else {
        min_default
    };
    if v < min_eff || v > max_val {
        let detail = format!("Valid values are between {min_eff} and {max_val}.");
        // SAFETY: `err` is null or writable.
        unsafe { write_err(err, SiftStatus::ErrInvalidParam, "", &detail, "") };
        return SiftStatus::ErrInvalidParam;
    }
    if id == F1OptId::Backpressure as c_int && v > 0 && v <= 50 {
        // SAFETY: `err` is null or writable.
        unsafe {
            write_err(
                err,
                SiftStatus::ErrInvalidParam,
                "",
                "The value is 0 (off) or a percent above 50, where the directory is already filling.",
                "",
            );
        }
        return SiftStatus::ErrInvalidParam;
    }
    SiftStatus::Ok
}
