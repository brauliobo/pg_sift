use core::ffi::c_char;
use core::slice;
use sift_abi::agg::{CELL_DAY, CELL_MONTH, CELL_YEAR};
use sift_plan_ir::{TimeGrain, pg_oid};
pub const CELL_ALL: i32 = CELL_DAY | CELL_MONTH | CELL_YEAR;
const DATEBIN_MINUTE: i64 = 60_000_000;
const DATEBIN_HOUR: i64 = 3_600_000_000;
const DATEBIN_DAY: i64 = 86_400_000_000;
const DATEBIN_MONTH: i64 = -1;
const DATEBIN_WEEK: i64 = -2;
const DATEBIN_QUARTER: i64 = -3;
const DATEBIN_YEAR: i64 = -4;
pub unsafe fn sift_rs_date_trunc_unit(
    name_ptr: *const c_char,
    name_len: usize,
    stride_out: *mut i64,
) -> bool {
    unsafe {
        if name_ptr.is_null() || name_len == 0 || stride_out.is_null() {
            return false;
        }
        let bytes = slice::from_raw_parts(name_ptr.cast::<u8>(), name_len);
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
        *stride_out = stride;
        true
    }
}
pub unsafe fn sift_rs_calendar_grain_unit(
    is_field: bool,
    name_ptr: *const c_char,
    name_len: usize,
    keep_out: &mut i32,
    stays_out: &mut i32,
) -> bool {
    if name_ptr.is_null() || name_len == 0 {
        return false;
    }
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
    *keep_out = keep;
    *stays_out = stays;
    true
}
#[derive(Debug)]
pub struct SiftRsCalendarGrainStepArgs<'a0, 'a1, 'a2> {
    pub in_clock: u8,
    pub own_clock: u8,
    pub own_keep: i32,
    pub own_stays: i32,
    pub arg_clock: u8,
    pub arg_keep: i32,
    pub arg_stays: i32,
    pub out_clock: &'a0 mut u8,
    pub out_keep: &'a1 mut i32,
    pub out_stays: &'a2 mut i32,
}
pub fn sift_rs_calendar_grain_step(
    SiftRsCalendarGrainStepArgs {
        in_clock,
        own_clock,
        own_keep,
        own_stays,
        arg_clock,
        arg_keep,
        arg_stays,
        out_clock,
        out_keep,
        out_stays,
    }: SiftRsCalendarGrainStepArgs<'_, '_, '_>,
) -> bool {
    if arg_clock != in_clock {
        return false;
    }
    *out_clock = own_clock;
    *out_keep = arg_keep | (own_keep & arg_stays);
    *out_stays = own_stays & arg_stays;
    true
}
pub fn sift_rs_json_len_int4_const(typid: u32, val: i64, out_i32: &mut i32) -> bool {
    if !matches!(typid, pg_oid::INT2 | pg_oid::INT4 | pg_oid::INT8) {
        return false;
    }
    let Ok(narrow) = i32::try_from(val) else {
        return false;
    };
    *out_i32 = narrow;
    true
}
