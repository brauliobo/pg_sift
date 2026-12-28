use core::ffi::{CStr, c_char, c_int};
use core::slice;
use sift_agg_exec::bounds::{
    DateApplyStratArgs, date_apply_strat, date_or_ts_safe, date_pli_window, extract_date_field,
    int_narrow_by, int_op_parse, int_op_range, int_type_range, interval_day_bounds, parse_iso_date,
    trunc_unit_back_days, ts_apply_strat,
};
pub unsafe fn sift_rs_int_op_parse(name: *const c_char, op_out: &mut c_int) -> i64 {
    unsafe {
        if name.is_null() {
            return 0;
        }
        let s = CStr::from_ptr(name).to_bytes();
        let (max_val, op) = int_op_parse(s);
        if max_val != 0 {
            *op_out = op;
        }
        max_val
    }
}
#[derive(Debug)]
pub struct SiftRsIntOpRangeArgs {
    pub op: c_int,
    pub a_lo: i64,
    pub a_hi: i64,
    pub b_lo: i64,
    pub b_hi: i64,
    pub same_nonvolatile: bool,
    pub lo_out: *mut i64,
    pub hi_out: *mut i64,
}
pub unsafe fn sift_rs_int_op_range(
    SiftRsIntOpRangeArgs {
        op,
        a_lo,
        a_hi,
        b_lo,
        b_hi,
        same_nonvolatile,
        lo_out,
        hi_out,
    }: SiftRsIntOpRangeArgs,
) -> bool {
    let Some((lo, hi)) = int_op_range(op, a_lo, a_hi, b_lo, b_hi, same_nonvolatile) else {
        return false;
    };
    unsafe {
        *lo_out = lo;
        *hi_out = hi;
    }
    true
}
pub fn sift_rs_int_type_range(oid: u32, lo_out: &mut i64, hi_out: &mut i64) -> bool {
    let Some((lo, hi)) = int_type_range(oid) else {
        return false;
    };

    *lo_out = lo;
    *hi_out = hi;

    true
}
pub unsafe fn sift_rs_int_narrow_by(
    op: c_int,
    right: bool,
    b_lo: i64,
    b_hi: i64,
    r_lo: *mut i64,
    r_hi: *mut i64,
) {
    let (lo, hi) = unsafe { (&mut *r_lo, &mut *r_hi) };
    int_narrow_by(op, right, b_lo, b_hi, lo, hi);
}
pub unsafe fn sift_rs_parse_iso_date(p: *const u8, len: c_int, out: &mut i32) -> bool {
    unsafe {
        if len != 10 || p.is_null() {
            return false;
        }
        let s = slice::from_raw_parts(p, 10);
        let Some(day) = parse_iso_date(s) else {
            return false;
        };
        *out = day;
        true
    }
}
pub unsafe fn sift_rs_extract_date_field(
    name: *const c_char,
    lo_out: &mut i64,
    hi_out: &mut i64,
    null_on_inf_out: &mut bool,
) -> bool {
    unsafe {
        let s = CStr::from_ptr(name).to_str().unwrap_or("");
        let Some((lo, hi, noi)) = extract_date_field(s) else {
            return false;
        };
        *lo_out = lo;
        *hi_out = hi;
        *null_on_inf_out = noi;
        true
    }
}
pub unsafe fn sift_rs_trunc_unit_back_days(name: *const c_char) -> c_int {
    let s = unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("");
    trunc_unit_back_days(s)
}
pub fn sift_rs_interval_day_bounds(
    month: i32,
    day: i32,
    time_us: i64,
    min_out: &mut i64,
    max_out: &mut i64,
) -> bool {
    let Some((lo, hi)) = interval_day_bounds(month, day, time_us) else {
        return false;
    };

    *min_out = lo;
    *max_out = hi;

    true
}
pub fn sift_rs_date_or_ts_safe(typid: u32, val: i64, check_hi: bool) -> bool {
    date_or_ts_safe(typid, val, check_hi)
}
#[derive(Debug)]
pub struct SiftRsDateApplyStratArgs<'a0, 'a1, 'a2, 'a3> {
    pub strat: c_int,
    pub blo: i32,
    pub bhi: i32,
    pub has_nb: bool,
    pub has_ne: bool,
    pub no_lo_inf: &'a0 mut bool,
    pub no_hi_inf: &'a1 mut bool,
    pub dlo: &'a2 mut i32,
    pub dhi: &'a3 mut i32,
}
pub fn sift_rs_date_apply_strat(
    SiftRsDateApplyStratArgs {
        strat,
        blo,
        bhi,
        has_nb,
        has_ne,
        no_lo_inf,
        no_hi_inf,
        dlo,
        dhi,
    }: SiftRsDateApplyStratArgs<'_, '_, '_, '_>,
) {
    let (nl, nh, lo, hi) = (&mut *no_lo_inf, &mut *no_hi_inf, &mut *dlo, &mut *dhi);
    date_apply_strat(DateApplyStratArgs {
        strat,
        blo,
        bhi,
        has_nb,
        has_ne,
        no_lo_inf: nl,
        no_hi_inf: nh,
        dlo: lo,
        dhi: hi,
    });
}
pub fn sift_rs_ts_apply_strat(
    strat: c_int,
    ts: i64,
    no_lo_inf: &mut bool,
    no_hi_inf: &mut bool,
    vlo: &mut i64,
    vhi: &mut i64,
) {
    let (nl, nh, lo, hi) = (&mut *no_lo_inf, &mut *no_hi_inf, &mut *vlo, &mut *vhi);
    ts_apply_strat(strat, ts, nl, nh, lo, hi);
}
pub fn sift_rs_date_pli_window(
    is_mii: bool,
    delta_i32: i32,
    lo_out: &mut i32,
    hi_out: &mut i32,
) -> bool {
    let Some((lo, hi)) = date_pli_window(is_mii, delta_i32) else {
        return false;
    };

    *lo_out = lo;
    *hi_out = hi;

    true
}
