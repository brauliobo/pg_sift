use core::ffi::{CStr, c_char, c_int};
use sift_plan_ir::agg2_time_bounds::{
    ExtractYearPlan, TimeInterval, extract_year_plan, init_op_interval, parse_year_f64,
    parse_year_numeric_str, peel_cast_ts_to_date, peel_shift_date, peel_shift_ts, safe_intersect,
    time_bound_zone_safe, trunc_unit_step,
};
/// C-ABI mirror of `SiftTimeBound` (`src/agg/expr/pg.h`).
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
sift_pg_base::from_zeros!(CSiftTimeBound);
pub fn sift_agg_time_bound_zone_safe(tb_ptr: &CSiftTimeBound, zmin: i64, zmax: i64) -> bool {
    let tb = tb_ptr;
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
pub fn sift_rs_tb_safe_intersect(ti: &mut TimeInterval, slo: i64, shi: i64, allow_inf: bool) {
    safe_intersect(ti, slo, shi, allow_inf);
}
pub fn sift_rs_tb_parse_year_f64(d: f64, year_out: &mut i64, has_frac_out: &mut bool) -> bool {
    let Some((y, f)) = parse_year_f64(d) else {
        return false;
    };
    *year_out = y;
    *has_frac_out = f;
    true
}
pub unsafe fn sift_rs_tb_parse_year_numeric(
    s: *const c_char,
    year_out: &mut i64,
    has_frac_out: &mut bool,
) -> bool {
    if s.is_null() {
        return false;
    }
    let Ok(st) = unsafe { CStr::from_ptr(s) }.to_str() else {
        return false;
    };
    let Some((y, f)) = parse_year_numeric_str(st) else {
        return false;
    };
    *year_out = y;
    *has_frac_out = f;
    true
}
#[derive(Debug)]
pub struct SiftRsTbExtractYearPlanArgs<'a0, 'a1, 'a2, 'a3> {
    pub arg_type: u32,
    pub strat: c_int,
    pub y: i64,
    pub has_frac: bool,
    pub has_lo_out: &'a0 mut bool,
    pub ylo_out: &'a1 mut i64,
    pub has_hi_out: &'a2 mut bool,
    pub yhi_out: &'a3 mut i64,
}
pub fn sift_rs_tb_extract_year_plan(
    SiftRsTbExtractYearPlanArgs {
        arg_type,
        strat,
        y,
        has_frac,
        has_lo_out,
        ylo_out,
        has_hi_out,
        yhi_out,
    }: SiftRsTbExtractYearPlanArgs<'_, '_, '_, '_>,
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
            *has_lo_out = has_lo;
            *ylo_out = ylo;
            *has_hi_out = has_hi;
            *yhi_out = yhi;
            2
        }
    }
}
pub unsafe fn sift_rs_tb_trunc_unit(
    unit: *const c_char,
    month_out: &mut i32,
    day_out: &mut i32,
    time_out: &mut i64,
    margin_lo_out: &mut i64,
) -> bool {
    if unit.is_null() {
        return false;
    }
    let Ok(u) = unsafe { CStr::from_ptr(unit) }.to_str() else {
        return false;
    };
    let Some(st) = trunc_unit_step(u) else {
        return false;
    };
    *month_out = st.month;
    *day_out = st.day;
    *time_out = st.time;
    *margin_lo_out = st.margin_lo;
    true
}
pub fn sift_rs_tb_init_op(typ: u32, strat: c_int, k: i64, ti_out: &mut TimeInterval) -> bool {
    let Some(ti) = init_op_interval(typ, strat, k) else {
        return false;
    };
    *ti_out = ti;
    true
}
pub fn sift_rs_tb_peel_cast_ts_date(ti: &mut TimeInterval) {
    peel_cast_ts_to_date(ti);
}
pub fn sift_rs_tb_peel_shift_date(ti: &mut TimeInterval, delta_days: i32, is_sub: bool) -> bool {
    peel_shift_date(ti, delta_days, is_sub)
}
pub fn sift_rs_tb_peel_shift_ts(
    ti: &mut TimeInterval,
    month: i32,
    day: i32,
    time: i64,
    is_sub: bool,
) -> bool {
    peel_shift_ts(ti, month, day, time, is_sub)
}
