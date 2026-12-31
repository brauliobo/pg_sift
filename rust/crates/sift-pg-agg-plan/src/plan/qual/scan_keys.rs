use crate::c::sift_host_free;
use crate::hooks::{sift_datebin_init, sift_datebin_one};
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::{
    pg_str_eq_ci, sift_agg_param_value, sift_f4_datum_wide, strip_relabel_node, text_const_datum,
};
use crate::plan::pb::exports::join::sift_agg_utc_zone;
use crate::plan::qual::time_bounds::{
    sift_rs_tb_parse_year_f64, sift_rs_tb_parse_year_numeric, sift_rs_tb_peel_cast_ts_date, sift_rs_tb_safe_intersect,
    sift_rs_tb_trunc_unit,
};
use core::ffi::{CStr, c_char, c_int};
use sift_abi::ffi::CSiftInterval16;
use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INTERVALOID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID,
    USECS_PER_DAY,
};
use sift_host::SiftError;
use sift_pg_agg_abi::core_tseries_win::CSiftDateBin;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as pg_sys;
use sift_plan_ir::agg2_time_bounds::{END_TIMESTAMP, ExtractYearPlan, MIN_TIMESTAMP, TimeInterval, extract_year_plan};
pub const SIFT_TB_DATE_MIN: i64 = -2_451_545; // DATETIME_MIN_JULIAN (0) - POSTGRES_EPOCH_JDATE (2451545)
pub const SIFT_TB_DATE_TS_MAX: i64 = 109_203_528 - 2_451_545 - 1; // TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1
pub const SIFT_TB_MAX_DEPTH: usize = 6;
pub use crate::plan::consts::{F_DATE_MII, F_DATE_PLI, F_TIMESTAMPTZ_MI_INTERVAL, F_TIMESTAMPTZ_PL_INTERVAL};
pub use crate::plan::consts::{
    F_DATE_PART_TEXT_DATE, F_DATE_PART_TEXT_TIMESTAMP, F_DATE_PART_TEXT_TIMESTAMPTZ, F_DATE_TIMESTAMP,
    F_DATE_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMP, F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT,
    F_EXTRACT_TEXT_DATE, F_EXTRACT_TEXT_TIMESTAMP, F_EXTRACT_TEXT_TIMESTAMPTZ, F_TIMESTAMP_DATE,
};
pub use crate::plan::consts::{SAGG_E_OBJECT_KEYS, SDB_OK};
pub const F_TIMESTAMP_PL_INTERVAL: u32 = 2032;
pub const F_TIMESTAMP_MI_INTERVAL: u32 = 2033;
pub const F_INTERVAL_PL_TIMESTAMP: u32 = 2548;
pub use crate::plan::consts::{F_INTEGER_PL_DATE, F_INTERVAL_PL_TIMESTAMPTZ};
pub const F_DATE_BIN_INTERVAL_TIMESTAMP_TIMESTAMP: u32 = 6177;
pub const F_DATE_BIN_INTERVAL_TIMESTAMPTZ_TIMESTAMPTZ: u32 = 6178;
pub fn tb_not_finite(t: u32, v: i64) -> bool {
    if t == DATEOID { v == i64::from(i32::MIN) || v == i64::from(i32::MAX) } else { v == i64::MIN || v == i64::MAX }
}
pub fn tb_eval_const(n: PgRef<'_, pg_sys::Node>, params: Option<PgRef<'_, sift_abi::PgNode>>) -> Option<(u32, usize)> {
    let n = strip_relabel_node(n);
    if let Some(c) = n.cast::<pg_sys::Const>() {
        return (!c.constisnull()).then(|| (c.consttype(), c.constvalue()));
    }
    if let Some(p) = n.cast::<pg_sys::Param>() {
        let (mut val, mut isnull) = (0usize, false);
        if unsafe { sift_agg_param_value(params.map_or(core::ptr::null(), |p| p.as_ptr().cast_const()), p.as_ptr().cast(), &mut val, &mut isnull) } && !isnull {
            return Some((p.paramtype(), val));
        }
    }
    None
}
pub fn tb_date_to_tz_exact(d: i32) -> Result<Option<i64>, SiftError> {
    let (ts, _, ok) = planner::date_to_ts(i64::from(d), 3)?;
    Ok((ok != 0).then_some(ts))
}
pub fn tb_year_to_bound(typ: u32, year: i64, tz_dep: &mut bool) -> Result<Option<i64>, SiftError> {
    let (day_i, _, _) = planner::date_to_ts(year, 0)?;
    let day = day_i as i32;
    if typ == DATEOID {
        return Ok(Some(i64::from(day)));
    }
    if typ == TIMESTAMPOID {
        let (ts, ovf, _) = planner::date_to_ts(i64::from(day), 1)?;
        return Ok((ovf == 0).then_some(ts));
    }
    if typ == TIMESTAMPTZOID {
        if let Some(tz) = tb_date_to_tz_exact(day)? {
            *tz_dep = true;
            return Ok(Some(tz));
        }
    }
    Ok(None)
}
pub fn tb_parse_year_const(typid: u32, val: usize) -> Result<Option<(i64, bool)>, SiftError> {
    unsafe {
        if typid == INT2OID {
            return Ok(Some((i64::from(val as i16), false)));
        }
        if typid == INT4OID {
            return Ok(Some((i64::from(val as i32), false)));
        }
        if typid == INT8OID {
            return Ok(Some((val as i64, false)));
        }
        if typid == FLOAT4OID || typid == FLOAT8OID {
            let d = if typid == FLOAT4OID { sift_f4_datum_wide(val) } else { f64::from_bits(val as u64) };
            let (mut y, mut frac) = (0i64, false);
            return Ok(sift_rs_tb_parse_year_f64(d, &mut y, &mut frac).then_some((y, frac)));
        }
        if typid == NUMERICOID {
            let mut v = val as u64;
            planner::call_host(|e| planner::sift_pg_plan_datum_get_cstring(&raw mut v, e))?;
            let s = crate::pg::u64_ptr::<c_char>(v);
            let (mut y, mut frac) = (0i64, false);
            let ok = sift_rs_tb_parse_year_numeric(s, &mut y, &mut frac);
            sift_host_free(s);
            return Ok(ok.then_some((y, frac)));
        }
        Ok(None)
    }
}
pub fn tb_text_const_cstring(node: PgRef<'_, pg_sys::Node>) -> Result<Option<(usize, *mut c_char)>, SiftError> {
    let Some(datum) = text_const_datum(strip_relabel_node(node)) else {
        return Ok(None);
    };
    let s = planner::text_datum_get_cstring(datum)?;
    Ok(Some((datum as usize, s)))
}
pub fn tb_extract_year_init<'a>(
    funcid: u32,
    args: PgListRef<'a, pg_sys::Node>,
    strat: c_int,
    rhs_type: u32,
    rhs_val: usize,
) -> Result<Option<(PgRef<'a, pg_sys::Node>, TimeInterval)>, SiftError> {
    if args.len() != 2 {
        return Ok(None);
    }
    let arg_type = match funcid {
        F_EXTRACT_TEXT_DATE | F_DATE_PART_TEXT_DATE => DATEOID,
        F_EXTRACT_TEXT_TIMESTAMP | F_DATE_PART_TEXT_TIMESTAMP => TIMESTAMPOID,
        F_EXTRACT_TEXT_TIMESTAMPTZ | F_DATE_PART_TEXT_TIMESTAMPTZ => TIMESTAMPTZOID,
        _ => return Ok(None),
    };
    let (Some(arg0), Some(inner)) = (args.get(0), args.get(1)) else {
        return Ok(None);
    };
    let Some((_, uname)) = tb_text_const_cstring(arg0)? else {
        return Ok(None);
    };
    let is_yr = !uname.is_null() && {
        let cs = unsafe { CStr::from_ptr(uname) };
        pg_str_eq_ci(cs, "year") || pg_str_eq_ci(cs, "years")
    };
    unsafe { sift_host_free(uname) };
    if !is_yr {
        return Ok(None);
    }
    let Some((y, has_frac)) = tb_parse_year_const(rhs_type, rhs_val)? else {
        return Ok(None);
    };
    let mut ti = TimeInterval {
        typ: arg_type,
        empty: false,
        has_lo: false,
        has_hi: false,
        lo: 0,
        hi: 0,
        exact: true,
        tz_dependent: false,
        may_raise: false,
        safe_allow_inf: false,
        safe_lo: 0,
        safe_hi: 0,
    };
    let (has_lo, ylo, has_hi, yhi) = match extract_year_plan(arg_type, strat, y, has_frac) {
        None => return Ok(None),
        Some(ExtractYearPlan::Empty) => {
            ti.empty = true;
            return Ok(Some((inner, ti)));
        }
        Some(ExtractYearPlan::Bounds { has_lo, ylo, has_hi, yhi }) => (has_lo, ylo, has_hi, yhi),
    };
    ti.has_lo = has_lo;
    ti.has_hi = has_hi;
    if has_lo {
        let Some(b) = tb_year_to_bound(arg_type, ylo, &mut ti.tz_dependent)? else {
            return Ok(None);
        };
        ti.lo = b;
    }
    if has_hi {
        let Some(b) = tb_year_to_bound(arg_type, yhi, &mut ti.tz_dependent)? else {
            return Ok(None);
        };
        ti.hi = b;
    }
    Ok(Some((inner, ti)))
}
pub fn tb_call_trunc(funcid: u32, unit_d: usize, tz_d: usize, v: i64) -> Result<i64, SiftError> {
    Ok(planner::datum_get_timestamp(v, 0, 0, 0, u64::from(funcid), unit_d as u64, tz_d as u64, 0)?.1)
}
pub fn tb_trunc_bucket(
    funcid: u32,
    unit_d: usize,
    tz_d: usize,
    step: (i32, i32, i64),
    margin_lo: i64,
    margin_hi: i64,
    val: i64,
) -> Result<Option<(i64, i64)>, SiftError> {
    if val < MIN_TIMESTAMP + margin_lo || val > END_TIMESTAMP - 1 - margin_hi {
        return Ok(None);
    }
    let fl = tb_call_trunc(funcid, unit_d, tz_d, val)?;
    if tb_not_finite(TIMESTAMPOID, fl) || fl < MIN_TIMESTAMP + USECS_PER_DAY || fl > END_TIMESTAMP - 1 - margin_hi {
        return Ok(None);
    }
    let (nxt, _) = planner::datum_get_timestamp(
        fl,
        i64::from(step.0),
        i64::from(step.1),
        step.2,
        u64::from(funcid),
        tz_d as u64,
        0,
        1,
    )?;
    if tb_not_finite(TIMESTAMPOID, nxt) || nxt <= fl || nxt > END_TIMESTAMP - 1 - USECS_PER_DAY {
        return Ok(None);
    }
    if tb_call_trunc(funcid, unit_d, tz_d, fl)? != fl
        || tb_call_trunc(funcid, unit_d, tz_d, fl - 1)? == fl
        || tb_call_trunc(funcid, unit_d, tz_d, nxt - 1)? != fl
        || tb_call_trunc(funcid, unit_d, tz_d, nxt)? == fl
    {
        return Ok(None);
    }
    Ok(Some((fl, nxt)))
}
pub fn tb_peel_trunc<'a>(
    funcid: u32,
    args: PgListRef<'a, pg_sys::Node>,
    ti: &mut TimeInterval,
) -> Result<Option<PgRef<'a, pg_sys::Node>>, SiftError> {
    unsafe {
        let mut tz_d = 0usize;
        let nargs = args.len();
        let next = if funcid == F_DATE_TRUNC_TEXT_TIMESTAMP && ti.typ == TIMESTAMPOID && nargs == 2 {
            args.get(1)
        } else if funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ && ti.typ == TIMESTAMPTZOID && nargs == 2 {
            ti.tz_dependent = true;
            args.get(1)
        } else if funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT && ti.typ == TIMESTAMPTZOID && nargs == 3 {
            let Some(tzc) = args.get(2).map(strip_relabel_node) else {
                return Ok(None);
            };
            let Some(datum) = text_const_datum(tzc) else {
                return Ok(None);
            };
            if !sift_agg_utc_zone(tzc.as_ptr().cast()) {
                return Ok(None);
            }
            tz_d = datum as usize;
            args.get(1)
        } else {
            return Ok(None);
        };
        let (Some(arg0), Some(next)) = (args.get(0), next) else {
            return Ok(None);
        };
        let Some((unit_d, us)) = tb_text_const_cstring(arg0)? else {
            return Ok(None);
        };
        let (mut month, mut day, mut time, mut margin_lo) = (0i32, 0i32, 0i64, 0i64);
        let ok = sift_rs_tb_trunc_unit(us, &mut month, &mut day, &mut time, &mut margin_lo);
        sift_host_free(us);
        if !ok {
            return Ok(None);
        }
        let mut c = [0u64; 4];
        let _ = const_fields(tzc, c.as_mut_ptr().cast());
        // SAFETY: `tzc` is a non-null TEXT `Const` node.
        if c[0] != 0 || (c[1] as u32) != TEXTOID || !unsafe { sift_agg_utc_zone(tzc.cast_mut()) } {
            return Ok(None);
        }
        tz_d = c[2] as usize;
        list_nth(args, 1)
    } else {
        return Ok(None);
    };
    let Some((unit_d, us)) = tb_text_const_cstring(list_first(args))? else {
        return Ok(None);
    };
    let (mut month, mut day, mut time, mut margin_lo) = (0i32, 0i32, 0i64, 0i64);
    // SAFETY: `us` is a NUL-terminated C string from `tb_text_const_cstring`.
    let ok = unsafe { sift_rs_tb_trunc_unit(us, &mut month, &mut day, &mut time, &mut margin_lo) };
    // SAFETY: `us` was allocated by `text_datum_get_cstring`.
    unsafe { sift_host_free(us) };
    if !ok {
        return Ok(None);
    }
    let is_tz = funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ;
    let margin_hi = sift_plan_ir::agg2_time_bounds::trunc_margin_hi(is_tz, month, day, time);
    sift_rs_tb_safe_intersect(
        ti,
        MIN_TIMESTAMP + margin_lo,
        END_TIMESTAMP - 1 - if is_tz { USECS_PER_DAY } else { 0 },
        true,
    );
    if ti.empty {
        return Ok(Some(next));
    }
    let align = |v: &mut i64| -> Result<bool, SiftError> {
        let Some((fl, nxt)) = tb_trunc_bucket(funcid, unit_d, tz_d, (month, day, time), margin_lo, margin_hi, *v)?
        else {
            return Ok(false);
        };
        *v = if fl == *v { fl } else { nxt };
        Ok(true)
    };
    if (ti.has_lo && !align(&mut ti.lo)?) || (ti.has_hi && !align(&mut ti.hi)?) {
        return Ok(None);
    }
    if ti.has_lo && ti.has_hi && ti.lo >= ti.hi {
        ti.empty = true;
    }
    Ok(Some(next))
}
pub fn tb_ceil_datebin(db: &CSiftDateBin, bound: &mut i64) -> bool {
    let mut fl = 0i64;
    if unsafe { sift_datebin_one(db, *bound, &mut fl) } != SDB_OK {
        return false;
    }
    let Some(nxt) = fl.checked_add(db.stride_us) else {
        return false;
    };
    if nxt > END_TIMESTAMP {
        return false;
    }
    *bound = if fl == *bound { fl } else { nxt };
    true
}
pub fn tb_peel_datebin<'a>(
    funcid: u32,
    args: PgListRef<'a, pg_sys::Node>,
    params: Option<PgRef<'_, sift_abi::PgNode>>,
    ti: &mut TimeInterval,
) -> Result<Option<PgRef<'a, pg_sys::Node>>, SiftError> {
    if args.len() != 3 {
        return Ok(None);
    }
    if !((funcid == F_DATE_BIN_INTERVAL_TIMESTAMP_TIMESTAMP && ti.typ == TIMESTAMPOID)
        || (funcid == F_DATE_BIN_INTERVAL_TIMESTAMPTZ_TIMESTAMPTZ && ti.typ == TIMESTAMPTZOID))
    {
        return Ok(None);
    }
    let (Some(a0), Some(next), Some(a2)) = (args.get(0), args.get(1), args.get(2)) else {
        return Ok(None);
    };
    let Some((st_t, st_v)) = tb_eval_const(a0, params) else {
        return Ok(None);
    };
    let Some((or_t, or_v)) = tb_eval_const(a2, params) else {
        return Ok(None);
    };
    if st_t != INTERVALOID || or_t != ti.typ {
        return Ok(None);
    }
    let Some((month, day, time)) = planner::datum_get_interval(st_v as u64)? else {
        return Ok(None);
    };
    let siv = CSiftInterval16 { time, day, month };
    let mut db = CSiftDateBin::default();
    sift_datebin_init(&mut db, &siv, or_v as i64);
    if db.stride_status != SDB_OK {
        return Ok(None);
    }
    let (Some(slo), Some(shi)) =
        (MIN_TIMESTAMP.checked_add(db.stride_us), (END_TIMESTAMP - 1).checked_sub(db.stride_us))
    else {
        return Ok(None);
    };
    if slo > shi {
        return Ok(None);
    }
    sift_rs_tb_safe_intersect(ti, slo, shi, true);
    if ti.empty {
        return Ok(Some(next));
    }
    if (ti.has_lo && !tb_ceil_datebin(&db, &mut ti.lo)) || (ti.has_hi && !tb_ceil_datebin(&db, &mut ti.hi)) {
        return Ok(None);
    }
    if ti.has_lo && ti.has_hi && ti.lo >= ti.hi {
        ti.empty = true;
    }
    Ok(Some(next))
}
fn date_bounds(ti: &mut TimeInterval, lower: i64, upper: i64, mode: u64) -> Result<bool, SiftError> {
    let lo = planner::date_to_ts(lower, mode)?;
    let hi = planner::date_to_ts(upper, mode)?;
    if lo.1 != 0 || hi.1 != 0 {
        return Ok(false);
    }
    ti.safe_lo = lo.0;
    ti.safe_hi = hi.0 - 1;
    Ok(true)
}
pub fn tb_peel_cast<'a>(
    funcid: u32,
    args: PgListRef<'a, pg_sys::Node>,
    ti: &mut TimeInterval,
) -> Result<Option<PgRef<'a, pg_sys::Node>>, SiftError> {
    if args.len() != 1 {
        return Ok(None);
    }
    let Some(next) = args.get(0) else {
        return Ok(None);
    };
    if funcid == F_DATE_TIMESTAMP && ti.typ == DATEOID {
        if ti.may_raise {
            let (lo, hi) = (ti.safe_lo.max(SIFT_TB_DATE_MIN), (ti.safe_hi + 1).min(SIFT_TB_DATE_TS_MAX));
            if !date_bounds(ti, lo, hi, 1)? {
                return Ok(None);
            }
        }
        if !ti.empty {
            if ti.has_lo {
                let (ts, ovf, _) = planner::date_to_ts(ti.lo, 1)?;
                if ovf != 0 {
                    return Ok(None);
                }
                ti.lo = ts;
            }
            if ti.has_hi {
                let (ts, ovf, _) = planner::date_to_ts(ti.hi, 1)?;
                if ovf != 0 {
                    return Ok(None);
                }
                ti.hi = ts;
            }
        }
        ti.typ = TIMESTAMPOID;
        return Ok(Some(next));
    }
    if funcid == F_DATE_TIMESTAMPTZ && ti.typ == DATEOID {
        ti.tz_dependent = true;
        if ti.may_raise {
            let (lo, hi) = ((ti.safe_lo + 1).max(SIFT_TB_DATE_MIN + 1), ti.safe_hi.min(SIFT_TB_DATE_TS_MAX - 1));
            if !date_bounds(ti, lo, hi, 2)? {
                return Ok(None);
            }
        }
        if !ti.empty {
            if ti.has_lo {
                let Some(v) = tb_date_to_tz_exact(ti.lo as i32)? else {
                    return Ok(None);
                };
                ti.lo = v;
            }
            if ti.has_hi {
                let Some(v) = tb_date_to_tz_exact(ti.hi as i32)? else {
                    return Ok(None);
                };
                ti.hi = v;
            }
            if ti.has_lo && ti.has_hi && ti.lo >= ti.hi {
                ti.empty = true;
            }
        }
        ti.typ = TIMESTAMPTZOID;
        return Ok(Some(next));
    }
    if funcid == F_TIMESTAMP_DATE && ti.typ == TIMESTAMPOID {
        sift_rs_tb_peel_cast_ts_date(ti);
        return Ok(Some(next));
    }
    Ok(None)
}
pub use crate::plan::qual::scan_bounds::*;
