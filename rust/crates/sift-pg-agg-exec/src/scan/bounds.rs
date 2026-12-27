//! Thin C-ABI wrappers delegating integer, date, timestamp, and interval range algebra
//! to `#![forbid(unsafe_code)]` `sift_agg_exec::bounds`.

use core::ffi::{CStr, c_char, c_int};
use core::slice;

use sift_agg_exec::bounds::{
    date_apply_strat, date_or_ts_safe, date_pli_window, extract_date_field, int_narrow_by,
    int_op_parse, int_op_range, int_type_range, interval_day_bounds, parse_iso_date,
    trunc_unit_back_days, ts_apply_strat,
};

/// Parses a PostgreSQL builtin integer operator name (`int{2,4,8}{,2,4,8}<op>`).
///
/// # Safety
/// `name` must be a valid NUL-terminated C string; `op_out` (if non-null) must be writable.
pub unsafe extern "C" fn sift_rs_int_op_parse(name: *const c_char, op_out: *mut c_int) -> i64 {
    if name.is_null() {
        return 0;
    }
    // SAFETY: caller passes valid NUL-terminated string.
    let s = unsafe { CStr::from_ptr(name) }.to_bytes();
    let (max_val, op) = int_op_parse(s);
    if max_val != 0 && !op_out.is_null() {
        // SAFETY: caller provides writable `op_out`.
        unsafe { *op_out = op };
    }
    max_val
}

/// Computes signed 64-bit interval bounds for an integer op (`op`: 1=pl,2=mi,3=mul,4=div,6=um,7=abs).
///
/// # Safety
/// `lo_out` and `hi_out` must be writable.
pub unsafe extern "C" fn sift_rs_int_op_range(
    op: c_int,
    a_lo: i64,
    a_hi: i64,
    b_lo: i64,
    b_hi: i64,
    same_nonvolatile: bool,
    lo_out: *mut i64,
    hi_out: *mut i64,
) -> bool {
    let Some((lo, hi)) = int_op_range(op, a_lo, a_hi, b_lo, b_hi, same_nonvolatile) else {
        return false;
    };
    // SAFETY: caller provides writable output pointers.
    unsafe {
        *lo_out = lo;
        *hi_out = hi;
    }
    true
}

/// Returns full domain bounds for `INT2OID`/`INT4OID`/`INT8OID`.
///
/// # Safety
/// `lo_out` and `hi_out` must be writable.
pub unsafe extern "C" fn sift_rs_int_type_range(
    oid: u32,
    lo_out: *mut i64,
    hi_out: *mut i64,
) -> bool {
    let Some((lo, hi)) = int_type_range(oid) else {
        return false;
    };
    // SAFETY: caller provides writable output pointers.
    unsafe {
        *lo_out = lo;
        *hi_out = hi;
    }
    true
}

/// Narrows `[r_lo, r_hi]` by integer comparison `op` (8=lt, 9=le, 10=gt, 11=ge, 12=eq).
///
/// # Safety
/// `r_lo` and `r_hi` must be writable.
pub unsafe extern "C" fn sift_rs_int_narrow_by(
    op: c_int,
    right: bool,
    b_lo: i64,
    b_hi: i64,
    r_lo: *mut i64,
    r_hi: *mut i64,
) {
    // SAFETY: caller provides writable range bounds.
    let (lo, hi) = unsafe { (&mut *r_lo, &mut *r_hi) };
    int_narrow_by(op, right, b_lo, b_hi, lo, hi);
}

/// Validates ISO `YYYY-MM-DD` text bytes and computes PostgreSQL `DateADT`.
///
/// # Safety
/// `p` must hold `len` readable bytes; `out` (if non-null) must be writable.
pub unsafe extern "C" fn sift_rs_parse_iso_date(p: *const u8, len: c_int, out: *mut i32) -> bool {
    if len != 10 || p.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `p` holds 10 readable bytes.
    let s = unsafe { slice::from_raw_parts(p, 10) };
    let Some(day) = parse_iso_date(s) else {
        return false;
    };
    // SAFETY: caller guarantees `out` is writable when non-null.
    unsafe { sift_pg_base::guard::write_opt(out, day) };
    true
}

/// Maps `extract(field from date)` field name to `[lo, hi]` and `null_on_inf`.
///
/// # Safety
/// `name` must be a valid C string; output pointers must be writable.
pub unsafe extern "C" fn sift_rs_extract_date_field(
    name: *const c_char,
    lo_out: *mut i64,
    hi_out: *mut i64,
    null_on_inf_out: *mut bool,
) -> bool {
    // SAFETY: caller passes valid NUL-terminated string.
    let s = unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("");
    let Some((lo, hi, noi)) = extract_date_field(s) else {
        return false;
    };
    // SAFETY: caller provides writable pointers.
    unsafe {
        *lo_out = lo;
        *hi_out = hi;
        *null_on_inf_out = noi;
    }
    true
}

/// Maps `date_trunc` unit name to maximum backward day shift (`-1` if unrecognized).
///
/// # Safety
/// `name` must be a valid NUL-terminated C string.
pub unsafe extern "C" fn sift_rs_trunc_unit_back_days(name: *const c_char) -> c_int {
    // SAFETY: caller passes valid NUL-terminated string.
    let s = unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("");
    trunc_unit_back_days(s)
}

/// Computes conservative `[min_days, max_days]` bounds for a finite PostgreSQL `Interval`.
///
/// # Safety
/// `min_out` and `max_out` must be writable.
pub unsafe extern "C" fn sift_rs_interval_day_bounds(
    month: i32,
    day: i32,
    time_us: i64,
    min_out: *mut i64,
    max_out: *mut i64,
) -> bool {
    let Some((lo, hi)) = interval_day_bounds(month, day, time_us) else {
        return false;
    };
    // SAFETY: caller provides writable output pointers.
    unsafe {
        *min_out = lo;
        *max_out = hi;
    }
    true
}

/// Checks whether a `DateADT` or `Timestamp` value lies safely inside the non-extreme calendar window.
pub extern "C" fn sift_rs_date_or_ts_safe(typid: u32, val: i64, check_hi: bool) -> bool {
    date_or_ts_safe(typid, val, check_hi)
}

/// Applies a B-tree comparison strategy to date bounds (`date_in_range_depth`).
///
/// # Safety
/// `no_lo_inf`, `no_hi_inf`, `dlo`, and `dhi` must be writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_date_apply_strat(
    strat: c_int,
    blo: i32,
    bhi: i32,
    has_nb: bool,
    has_ne: bool,
    no_lo_inf: *mut bool,
    no_hi_inf: *mut bool,
    dlo: *mut i32,
    dhi: *mut i32,
) {
    // SAFETY: caller provides writable state pointers.
    let (nl, nh, lo, hi) = unsafe { (&mut *no_lo_inf, &mut *no_hi_inf, &mut *dlo, &mut *dhi) };
    date_apply_strat(strat, blo, bhi, has_nb, has_ne, nl, nh, lo, hi);
}

/// Applies a B-tree comparison strategy to timestamp bounds (`agg_time_in_range`).
///
/// # Safety
/// `no_lo_inf`, `no_hi_inf`, `vlo`, and `vhi` must be writable.
pub unsafe extern "C" fn sift_rs_ts_apply_strat(
    strat: c_int,
    ts: i64,
    no_lo_inf: *mut bool,
    no_hi_inf: *mut bool,
    vlo: *mut i64,
    vhi: *mut i64,
) {
    // SAFETY: caller provides writable state pointers.
    let (nl, nh, lo, hi) = unsafe { (&mut *no_lo_inf, &mut *no_hi_inf, &mut *vlo, &mut *vhi) };
    ts_apply_strat(strat, ts, nl, nh, lo, hi);
}

/// Computes safe `[lo, hi]` date window for `date + int` / `date - int` (`agg_date_op_safe`).
///
/// # Safety
/// `lo_out` and `hi_out` must be writable.
pub unsafe extern "C" fn sift_rs_date_pli_window(
    is_mii: bool,
    delta_i32: i32,
    lo_out: *mut i32,
    hi_out: *mut i32,
) -> bool {
    let Some((lo, hi)) = date_pli_window(is_mii, delta_i32) else {
        return false;
    };
    // SAFETY: caller provides writable pointers.
    unsafe {
        *lo_out = lo;
        *hi_out = hi;
    }
    true
}
