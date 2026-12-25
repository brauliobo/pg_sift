//! Live C-ABI exports for `src/agg/qual/time_bounds.h`, replacing the core interval algebra of
//! `src/agg/qual/time_bounds.c` (914 LOC) backed by `sift_plan_ir::agg2_time_bounds`.

use core::ffi::{CStr, c_char, c_int};

use sift_plan_ir::agg2_time_bounds::{
    ExtractYearPlan, TimeInterval, extract_year_plan, init_op_interval, parse_year_f64,
    parse_year_numeric_str, peel_cast_ts_to_date, peel_shift_date, peel_shift_ts, safe_intersect,
    time_bound_zone_safe, trunc_margin_hi, trunc_unit_step,
};

/// C-ABI mirror of `SiftTimeBound` (`src/agg/qual/time_bounds.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTimeBound {
    pub attno: c_int,
    pub vartype: u32,
    pub empty: bool,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub exact: bool,
    pub tz_dependent: bool,
    pub may_raise: bool,
    pub safe_allow_inf: bool,
    pub safe_lo: i64,
    pub safe_hi: i64,
}

/// Checks if a granule zone `[zmin, zmax]` cannot raise (`sift_agg_time_bound_zone_safe`).
///
/// # Safety
/// `tb_ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_time_bound_zone_safe(
    tb_ptr: *const CSiftTimeBound,
    zmin: i64,
    zmax: i64,
) -> bool {
    // SAFETY: `tb_ptr` is valid.
    let tb = unsafe { &*tb_ptr };
    time_bound_zone_safe(
        tb.vartype,
        tb.may_raise,
        tb.safe_allow_inf,
        tb.safe_lo,
        tb.safe_hi,
        zmin,
        zmax,
    )
}

/// Intersects non-raising domain proof into `ti`.
///
/// # Safety
/// `ti` must be valid.
pub(crate) unsafe fn sift_rs_tb_safe_intersect(
    ti: *mut TimeInterval,
    slo: i64,
    shi: i64,
    allow_inf: bool,
) {
    // SAFETY: `ti` is valid.
    safe_intersect(unsafe { &mut *ti }, slo, shi, allow_inf);
}

/// Parses a `float8` year constant into `(year, has_frac)`.
///
/// # Safety
/// `year_out` and `has_frac_out` must be writable.
pub(crate) unsafe fn sift_rs_tb_parse_year_f64(
    d: f64,
    year_out: *mut i64,
    has_frac_out: *mut bool,
) -> bool {
    let Some((y, f)) = parse_year_f64(d) else {
        return false;
    };
    // SAFETY: out pointers are writable.
    unsafe {
        *year_out = y;
        *has_frac_out = f;
    }
    true
}

/// Parses a `numeric_out` string into `(year, has_frac)`.
///
/// # Safety
/// `s` must be a valid NUL-terminated C string; out pointers must be writable.
pub unsafe fn sift_rs_tb_parse_year_numeric(
    s: *const c_char,
    year_out: *mut i64,
    has_frac_out: *mut bool,
) -> bool {
    if s.is_null() {
        return false;
    }
    // SAFETY: `s` is a valid C string.
    let Ok(st) = unsafe { CStr::from_ptr(s) }.to_str() else {
        return false;
    };
    let Some((y, f)) = parse_year_numeric_str(st) else {
        return false;
    };
    // SAFETY: out pointers are writable.
    unsafe {
        *year_out = y;
        *has_frac_out = f;
    }
    true
}

/// Computes `EXTRACT(YEAR ...)` bounds plan: returns 0 (unsupported), 1 (empty), 2 (bounds).
///
/// # Safety
/// Out pointers must be writable.
pub(crate) unsafe fn sift_rs_tb_extract_year_plan(
    arg_type: u32,
    strat: c_int,
    y: i64,
    has_frac: bool,
    has_lo_out: *mut bool,
    ylo_out: *mut i64,
    has_hi_out: *mut bool,
    yhi_out: *mut i64,
) -> c_int {
    match extract_year_plan(arg_type, strat, y, has_frac) {
        None => 0,
        Some(ExtractYearPlan::Empty) => 1,
        Some(ExtractYearPlan::Bounds {
            has_lo,
            ylo,
            has_hi,
            yhi,
        }) => {
            // SAFETY: out pointers are writable.
            unsafe {
                *has_lo_out = has_lo;
                *ylo_out = ylo;
                *has_hi_out = has_hi;
                *yhi_out = yhi;
            }
            2
        }
    }
}

/// Looks up `(month, day, time, margin_lo)` for a `date_trunc` unit string.
///
/// # Safety
/// `unit` must be a valid NUL-terminated C string; out pointers must be writable.
pub unsafe fn sift_rs_tb_trunc_unit(
    unit: *const c_char,
    month_out: *mut i32,
    day_out: *mut i32,
    time_out: *mut i64,
    margin_lo_out: *mut i64,
) -> bool {
    if unit.is_null() {
        return false;
    }
    // SAFETY: `unit` is a valid C string.
    let Ok(u) = unsafe { CStr::from_ptr(unit) }.to_str() else {
        return false;
    };
    let Some(st) = trunc_unit_step(u) else {
        return false;
    };
    // SAFETY: out pointers are writable.
    unsafe {
        *month_out = st.month;
        *day_out = st.day;
        *time_out = st.time;
        *margin_lo_out = st.margin_lo;
    }
    true
}

/// Computes `margin_hi` for `date_trunc`.
pub(crate) fn sift_rs_tb_trunc_margin_hi(is_tz: bool, month: i32, day: i32, time: i64) -> i64 {
    trunc_margin_hi(is_tz, month, day, time)
}

/// Initializes a `TimeInterval` for `lhs <strat> k`.
///
/// # Safety
/// `ti_out` must be writable.
pub(crate) unsafe fn sift_rs_tb_init_op(
    typ: u32,
    strat: c_int,
    k: i64,
    ti_out: *mut TimeInterval,
) -> bool {
    let Some(ti) = init_op_interval(typ, strat, k) else {
        return false;
    };
    // SAFETY: `ti_out` is writable.
    unsafe {
        *ti_out = ti;
    }
    true
}

/// Peels `timestamp::date` cast on `ti`.
///
/// # Safety
/// `ti` must be valid.
pub(crate) unsafe fn sift_rs_tb_peel_cast_ts_date(ti: *mut TimeInterval) {
    // SAFETY: `ti` is valid.
    peel_cast_ts_to_date(unsafe { &mut *ti });
}

/// Peels `date +/- int4` shift on `ti`.
///
/// # Safety
/// `ti` must be valid.
pub(crate) unsafe fn sift_rs_tb_peel_shift_date(
    ti: *mut TimeInterval,
    delta_days: i32,
    is_sub: bool,
) -> bool {
    // SAFETY: `ti` is valid.
    peel_shift_date(unsafe { &mut *ti }, delta_days, is_sub)
}

/// Peels `timestamp/timestamptz +/- interval` shift on `ti`.
///
/// # Safety
/// `ti` must be valid.
pub(crate) unsafe fn sift_rs_tb_peel_shift_ts(
    ti: *mut TimeInterval,
    month: i32,
    day: i32,
    time: i64,
    is_sub: bool,
) -> bool {
    // SAFETY: `ti` is valid.
    peel_shift_ts(unsafe { &mut *ti }, month, day, time, is_sub)
}
