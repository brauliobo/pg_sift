//! Qual normalization, time-bounds extraction, JSONB cast raise-ordering safety,
//! calendar grain chain algebra, `date_trunc` unit resolution, and aggregate
//! kind/type compatibility FFI (`sift-plan-ir::qual`, `sift-planner::jsonb_safety`).

use core::ffi::c_char;
use core::slice;

use sift_plan_ir::{TimeGrain, pg_oid};

/// Calendar grain cell bitmasks matching `src/agg/qual/grain.h`.
const CELL_DAY: i32 = 0x1;
const CELL_MONTH: i32 = 0x2;
const CELL_YEAR: i32 = 0x4;
const CELL_ALL: i32 = CELL_DAY | CELL_MONTH | CELL_YEAR;

/// `date_trunc` stride encodings matching `src/core/calendar.h`.
const DATEBIN_MINUTE: i64 = 60_000_000;
const DATEBIN_HOUR: i64 = 3_600_000_000;
const DATEBIN_DAY: i64 = 86_400_000_000;
const DATEBIN_MONTH: i64 = -1;
const DATEBIN_WEEK: i64 = -2;
const DATEBIN_QUARTER: i64 = -3;
const DATEBIN_YEAR: i64 = -4;

/// Resolves a `date_trunc` unit name into `SIFT_DATEBIN_*` stride microseconds
/// (replaces `sift_agg_date_trunc_unit` table in `agg/plan/date_trunc.c`).
///
/// # Safety
/// `name_ptr` must be valid for `name_len` bytes; `stride_out` must be valid.
pub unsafe fn sift_rs_date_trunc_unit(
    name_ptr: *const c_char,
    name_len: usize,
    stride_out: *mut i64,
) -> bool {
    if name_ptr.is_null() || name_len == 0 || stride_out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `name_ptr` is valid for `name_len` bytes.
    let bytes = unsafe { slice::from_raw_parts(name_ptr.cast::<u8>(), name_len) };
    let Ok(raw) = core::str::from_utf8(bytes) else {
        return false;
    };
    let lower = raw.to_ascii_lowercase();
    let stride = match lower.as_str() {
        "microseconds" => 1,
        "milliseconds" => 1_000,
        _ => match TimeGrain::from_name(&lower) {
            Some(TimeGrain::Second) => 1_000_000,
            Some(TimeGrain::Minute) => DATEBIN_MINUTE,
            Some(TimeGrain::Hour) => DATEBIN_HOUR,
            Some(TimeGrain::Day) => DATEBIN_DAY,
            Some(TimeGrain::Week) => DATEBIN_WEEK,
            Some(TimeGrain::Month) => DATEBIN_MONTH,
            Some(TimeGrain::Quarter) => DATEBIN_QUARTER,
            Some(TimeGrain::Year) => DATEBIN_YEAR,
            None => return false,
        },
    };
    // SAFETY: caller guarantees `stride_out` is a valid writable pointer.
    unsafe { *stride_out = stride };
    true
}

/// Looks up `(keep, stays)` cell masks for a `date_trunc` (`is_field == false`)
/// or `extract`/`date_part` (`is_field == true`) unit name
/// (replaces `trunc_units` / `field_units` in `agg/qual/grain.c`).
///
/// # Safety
/// `name_ptr` must be valid for `name_len` bytes; `keep_out` and `stays_out` must be valid.
pub unsafe fn sift_rs_calendar_grain_unit(
    is_field: bool,
    name_ptr: *const c_char,
    name_len: usize,
    keep_out: *mut i32,
    stays_out: *mut i32,
) -> bool {
    if name_ptr.is_null() || name_len == 0 || keep_out.is_null() || stays_out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `name_ptr` is valid for `name_len` bytes.
    let bytes = unsafe { slice::from_raw_parts(name_ptr.cast::<u8>(), name_len) };
    let Ok(raw) = core::str::from_utf8(bytes) else {
        return false;
    };
    let lower = raw.to_ascii_lowercase();
    let (keep, stays) = if is_field {
        match lower.as_str() {
            "day" | "dow" | "isodow" | "doy" | "week" | "isoyear" => (CELL_DAY, 0),
            "month" | "quarter" => (CELL_DAY | CELL_MONTH, 0),
            "year" | "decade" | "century" | "millennium" => (CELL_ALL, 0),
            _ => return false,
        }
    } else {
        match lower.as_str() {
            "microseconds" | "milliseconds" | "second" | "minute" | "hour" => (0, CELL_ALL),
            "day" => (CELL_DAY, CELL_ALL),
            "week" => (CELL_DAY, 0),
            "month" => (CELL_DAY | CELL_MONTH, CELL_MONTH | CELL_YEAR),
            "quarter" => (CELL_DAY | CELL_MONTH, CELL_YEAR),
            "year" => (CELL_ALL, CELL_YEAR),
            "decade" | "century" | "millennium" => (CELL_ALL, 0),
            _ => return false,
        }
    };
    // SAFETY: caller guarantees `keep_out` and `stays_out` are valid writable pointers.
    unsafe {
        *keep_out = keep;
        *stays_out = stays;
    }
    true
}

/// Combines one calendar call step over an inner chain (`call_of` in `agg/qual/grain.c`).
///
/// # Safety
/// `out_clock`, `out_keep`, and `out_stays` must be valid writable pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_calendar_grain_step(
    in_clock: u8,
    own_clock: u8,
    own_keep: i32,
    own_stays: i32,
    arg_clock: u8,
    arg_keep: i32,
    arg_stays: i32,
    out_clock: *mut u8,
    out_keep: *mut i32,
    out_stays: *mut i32,
) -> bool {
    if arg_clock != in_clock || out_clock.is_null() || out_keep.is_null() || out_stays.is_null() {
        return false;
    }
    // SAFETY: caller guarantees output pointers are valid and writable.
    unsafe {
        *out_clock = own_clock;
        *out_keep = arg_keep | (own_keep & arg_stays);
        *out_stays = own_stays & arg_stays;
    }
    true
}

/// Validates integer constant bounds for `jsonb_array_length` comparisons
/// (`int4_const` in `agg/qual/jsonb_len.c`).
///
/// # Safety
/// `out_i32` must be a valid writable pointer.
pub unsafe fn sift_rs_json_len_int4_const(typid: u32, val: i64, out_i32: *mut i32) -> bool {
    if out_i32.is_null() {
        return false;
    }
    if !matches!(typid, pg_oid::INT2 | pg_oid::INT4 | pg_oid::INT8) {
        return false;
    }
    let Ok(narrow) = i32::try_from(val) else {
        return false;
    };
    // SAFETY: caller guarantees `out_i32` is a valid writable pointer.
    unsafe { *out_i32 = narrow };
    true
}
