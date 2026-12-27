//! Rust replacement for `plan_agg2_qual_shells.c`:
//! Inverse time-bound extraction (`sift_agg_time_bound_of`) and unnest planner rules
//! (`sift_agg_two_const_double`, `sift_agg_cells_vqual_dict_var`,
//! `sift_agg_cells_month_key_ok`, `sift_agg_table_elems_seed`).

use core::ffi::{c_char, c_int, c_void};

use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INTERVALOID, NUMERICOID, TEXTOID,
    TIMESTAMPOID, TIMESTAMPTZOID, USECS_PER_DAY,
};
use sift_host::SiftError;
use sift_plan_ir::agg2_time_bounds::{END_TIMESTAMP, MIN_TIMESTAMP, TimeInterval};

use crate::c::sift_host_free;
use crate::hooks::{sift_datebin_init, sift_datebin_one};
use crate::plan::qual::time_bounds::{
    sift_rs_tb_extract_year_plan, sift_rs_tb_parse_year_f64, sift_rs_tb_parse_year_numeric,
    sift_rs_tb_peel_cast_ts_date, sift_rs_tb_safe_intersect, sift_rs_tb_trunc_margin_hi,
    sift_rs_tb_trunc_unit,
};
use sift_abi::ffi::CSiftInterval16;
use sift_pg_agg_abi::core_tseries_win::CSiftDateBin;

use crate::plan::bridge::pg::planner;
use crate::plan::bridge::pg::planner::Request;
use crate::plan::bridge::support::leaf_q;
use crate::plan::bridge::support::list_len;
use crate::plan::bridge::support::list_nth;
use crate::plan::bridge::support::node_kind;
use crate::plan::bridge::support::pg_str_eq_ci;
use crate::plan::bridge::support::sift_agg_param_value;
use crate::plan::bridge::support::sift_f4_datum_wide;
use crate::plan::bridge::support::strip_relabel_node;
use crate::plan::pb::exports::join::sift_agg_utc_zone;

pub const SIFT_TB_DATE_MIN: i64 = -2_451_545; // DATETIME_MIN_JULIAN (0) - POSTGRES_EPOCH_JDATE (2451545)
pub const SIFT_TB_DATE_TS_MAX: i64 = 109_203_528 - 2_451_545 - 1; // TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1
pub const SIFT_TB_MAX_DEPTH: usize = 6;
pub use crate::plan::consts::SAGG_E_OBJECT_KEYS;
pub use crate::plan::consts::SDB_OK;
pub use crate::plan::consts::{
    F_DATE_PART_TEXT_DATE, F_DATE_PART_TEXT_TIMESTAMP, F_DATE_PART_TEXT_TIMESTAMPTZ,
    F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMP,
    F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT, F_EXTRACT_TEXT_DATE,
    F_EXTRACT_TEXT_TIMESTAMP, F_EXTRACT_TEXT_TIMESTAMPTZ, F_TIMESTAMP_DATE,
};

pub use crate::plan::consts::F_DATE_MII;
pub use crate::plan::consts::F_DATE_PLI;
pub use crate::plan::consts::F_TIMESTAMPTZ_MI_INTERVAL;
pub use crate::plan::consts::F_TIMESTAMPTZ_PL_INTERVAL;
pub const F_TIMESTAMP_PL_INTERVAL: u32 = 2032;
pub const F_TIMESTAMP_MI_INTERVAL: u32 = 2033;
pub const F_INTERVAL_PL_TIMESTAMP: u32 = 2548;
pub use crate::plan::consts::F_INTEGER_PL_DATE;
pub use crate::plan::consts::F_INTERVAL_PL_TIMESTAMPTZ;
pub const F_DATE_BIN_INTERVAL_TIMESTAMP_TIMESTAMP: u32 = 6177;
pub const F_DATE_BIN_INTERVAL_TIMESTAMPTZ_TIMESTAMPTZ: u32 = 6178;

pub fn tb_not_finite(t: u32, v: i64) -> bool {
    if t == DATEOID {
        v == i64::from(i32::MIN) || v == i64::from(i32::MAX)
    } else {
        v == i64::MIN || v == i64::MAX
    }
}

pub fn tb_eval_const(n: *const c_void, params: *const c_void) -> Option<(u32, usize)> {
    let n = strip_relabel_node(n);
    if n.is_null() {
        return None;
    }
    let k = node_kind(n);
    if k == 2 {
        let mut c = [0u64; 4];
        let _ = leaf_q(2, n, c.as_mut_ptr().cast(), 0);
        if c[0] != 0 {
            return None;
        }
        return Some((c[1] as u32, c[2] as usize));
    }
    if k == 6 {
        let mut val = 0usize;
        let mut isnull = false;
        // SAFETY: `params` and `n` (Param) are valid.
        if unsafe { sift_agg_param_value(params, n, &mut val, &mut isnull) } && !isnull {
            let mut p = [0u64; 3];
            let _ = leaf_q(2, n, p.as_mut_ptr().cast(), 4);
            return Some((p[0] as u32, val));
        }
    }
    None
}

pub fn tb_date_to_tz_exact(d: i32) -> Result<Option<i64>, SiftError> {
    let mut a = planner::DateToTs::default();
    a.number0 = i64::from(d);
    a.value0 = 3;

    a.execute()?;
    Ok((a.value0 != 0).then_some(a.number1))
}

pub fn tb_year_to_bound(typ: u32, year: i64, tz_dep: &mut bool) -> Result<Option<i64>, SiftError> {
    let mut a = planner::DateToTs::default();
    a.number0 = year;
    a.value0 = 0;

    a.execute()?;
    let day = a.number1 as i32;
    if typ == DATEOID {
        return Ok(Some(i64::from(day)));
    }
    if typ == TIMESTAMPOID {
        let mut b = planner::DateToTs::default();
        b.number0 = i64::from(day);
        b.value0 = 1;

        b.execute()?;
        return Ok((b.number2 == 0).then_some(b.number1));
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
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
            let d = if typid == FLOAT4OID {
                sift_f4_datum_wide(val)
            } else {
                f64::from_bits(val as u64)
            };
            let (mut y, mut frac) = (0i64, false);
            return Ok(sift_rs_tb_parse_year_f64(d, &mut y, &mut frac).then_some((y, frac)));
        }
        if typid == NUMERICOID {
            let mut a = planner::DatumGetCstring::default();

            a.value0 = val as u64;
            a.execute()?;
            let s = a.value0 as usize as *mut c_char;
            let (mut y, mut frac) = (0i64, false);
            let ok = sift_rs_tb_parse_year_numeric(s, &mut y, &mut frac);
            sift_host_free(s);
            return Ok(ok.then_some((y, frac)));
        }
        Ok(None)
    }
}

pub fn tb_text_const_cstring(
    node: *const c_void,
) -> Result<Option<(usize, *mut c_char)>, SiftError> {
    let Some(datum) = crate::plan::bridge::support::text_const_datum(strip_relabel_node(node))
    else {
        return Ok(None);
    };
    let mut a = planner::TextDatumGetCstring::default();

    a.value0 = datum;
    a.execute()?;
    Ok(Some((datum as usize, a.value0 as usize as *mut c_char)))
}

pub fn tb_extract_year_init(
    funcid: u32,
    args: *const c_void,
    strat: c_int,
    rhs_type: u32,
    rhs_val: usize,
) -> Result<Option<(*const c_void, TimeInterval)>, SiftError> {
    if list_len(args) != 2 {
        return Ok(None);
    }
    let arg_type = match funcid {
        F_EXTRACT_TEXT_DATE | F_DATE_PART_TEXT_DATE => DATEOID,
        F_EXTRACT_TEXT_TIMESTAMP | F_DATE_PART_TEXT_TIMESTAMP => TIMESTAMPOID,
        F_EXTRACT_TEXT_TIMESTAMPTZ | F_DATE_PART_TEXT_TIMESTAMPTZ => TIMESTAMPTZOID,
        _ => return Ok(None),
    };
    let Some((_, uname)) = tb_text_const_cstring(list_nth(args, 0))? else {
        return Ok(None);
    };
    let is_yr = pg_str_eq_ci(uname, "year") || pg_str_eq_ci(uname, "years");
    // SAFETY: `uname` was palloc'd by `TextDatumGetCString`.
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
    let inner = list_nth(args, 1);
    let (mut has_lo, mut has_hi, mut ylo, mut yhi) = (false, false, 0i64, 0i64);
    let plan = sift_rs_tb_extract_year_plan(
        arg_type,
        strat,
        y,
        has_frac,
        &mut has_lo,
        &mut ylo,
        &mut has_hi,
        &mut yhi,
    );
    if plan == 0 {
        return Ok(None);
    }
    if plan == 1 {
        ti.empty = true;
        return Ok(Some((inner, ti)));
    }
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
    let mut a = planner::DatumGetTimestamp::default();
    a.number0 = v;
    a.value0 = u64::from(funcid);
    a.value1 = unit_d as u64;
    a.value2 = tz_d as u64;
    a.value3 = 0;

    a.execute()?;
    Ok(a.number1)
}

#[allow(clippy::too_many_arguments)]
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
    if tb_not_finite(TIMESTAMPOID, fl)
        || fl < MIN_TIMESTAMP + USECS_PER_DAY
        || fl > END_TIMESTAMP - 1 - margin_hi
    {
        return Ok(None);
    }
    let mut a = planner::DatumGetTimestamp::default();
    a.number0 = fl;
    a.value0 = u64::from(funcid);
    a.value1 = tz_d as u64;
    a.value3 = 1;

    a.number1 = i64::from(step.0);
    a.number2 = i64::from(step.1);
    a.number3 = step.2;
    a.execute()?;
    let nxt = a.number0;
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

pub fn tb_peel_trunc(
    funcid: u32,
    args: *const c_void,
    ti: &mut TimeInterval,
) -> Result<Option<*const c_void>, SiftError> {
    let mut tz_d = 0usize;
    let nargs = list_len(args);
    let next = if funcid == F_DATE_TRUNC_TEXT_TIMESTAMP && ti.typ == TIMESTAMPOID && nargs == 2 {
        list_nth(args, 1)
    } else if funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ && ti.typ == TIMESTAMPTZOID && nargs == 2 {
        ti.tz_dependent = true;
        list_nth(args, 1)
    } else if funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT && ti.typ == TIMESTAMPTZOID && nargs == 3
    {
        let tzc = strip_relabel_node(list_nth(args, 2));
        if tzc.is_null() || node_kind(tzc) != 2 {
            return Ok(None);
        }
        let mut c = [0u64; 4];
        let _ = leaf_q(2, tzc, c.as_mut_ptr().cast(), 0);
        // SAFETY: `tzc` is a valid PG Const node.
        if c[0] != 0 || (c[1] as u32) != TEXTOID || !unsafe { sift_agg_utc_zone(tzc.cast_mut()) } {
            return Ok(None);
        }
        tz_d = c[2] as usize;
        list_nth(args, 1)
    } else {
        return Ok(None);
    };
    let Some((unit_d, us)) = tb_text_const_cstring(list_nth(args, 0))? else {
        return Ok(None);
    };
    let (mut month, mut day, mut time, mut margin_lo) = (0i32, 0i32, 0i64, 0i64);
    // SAFETY: `us` is a valid C string.
    let ok = unsafe { sift_rs_tb_trunc_unit(us, &mut month, &mut day, &mut time, &mut margin_lo) };
    // SAFETY: `us` was palloc'd.
    unsafe { sift_host_free(us) };
    if !ok {
        return Ok(None);
    }
    let is_tz = funcid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ;
    let margin_hi = sift_rs_tb_trunc_margin_hi(is_tz, month, day, time);
    // SAFETY: `ti` is valid.
    unsafe {
        sift_rs_tb_safe_intersect(
            ti,
            MIN_TIMESTAMP + margin_lo,
            END_TIMESTAMP - 1 - if is_tz { USECS_PER_DAY } else { 0 },
            true,
        );
    }
    if ti.empty {
        return Ok(Some(next));
    }
    let align = |v: &mut i64| -> Result<bool, SiftError> {
        let Some((fl, nxt)) = tb_trunc_bucket(
            funcid,
            unit_d,
            tz_d,
            (month, day, time),
            margin_lo,
            margin_hi,
            *v,
        )?
        else {
            return Ok(false);
        };
        *v = if fl == *v { fl } else { nxt };
        Ok(true)
    };
    if ti.has_lo && !align(&mut ti.lo)? {
        return Ok(None);
    }
    if ti.has_hi && !align(&mut ti.hi)? {
        return Ok(None);
    }
    if ti.has_lo && ti.has_hi && ti.lo >= ti.hi {
        ti.empty = true;
    }
    Ok(Some(next))
}

pub fn tb_ceil_datebin(db: &CSiftDateBin, bound: &mut i64) -> bool {
    let mut fl = 0i64;
    // SAFETY: `db` and `&mut fl` are valid.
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

pub fn tb_peel_datebin(
    funcid: u32,
    args: *const c_void,
    params: *const c_void,
    ti: &mut TimeInterval,
) -> Result<Option<*const c_void>, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if list_len(args) != 3 {
            return Ok(None);
        }
        if !((funcid == F_DATE_BIN_INTERVAL_TIMESTAMP_TIMESTAMP && ti.typ == TIMESTAMPOID)
            || (funcid == F_DATE_BIN_INTERVAL_TIMESTAMPTZ_TIMESTAMPTZ && ti.typ == TIMESTAMPTZOID))
        {
            return Ok(None);
        }
        let Some((st_t, st_v)) = tb_eval_const(list_nth(args, 0), params) else {
            return Ok(None);
        };
        let Some((or_t, or_v)) = tb_eval_const(list_nth(args, 2), params) else {
            return Ok(None);
        };
        if st_t != INTERVALOID || or_t != ti.typ {
            return Ok(None);
        }
        let mut a = planner::DatumGetIntervalP::default();

        a.value0 = st_v as u64;
        a.execute()?;
        if a.value1 == 0 {
            return Ok(None);
        }
        let siv = CSiftInterval16 {
            time: a.number3,
            day: a.number2 as i32,
            month: a.number1 as i32,
        };
        let mut db: CSiftDateBin = core::mem::zeroed();
        sift_datebin_init(&mut db, &siv, or_v as i64);
        if db.stride_status != SDB_OK {
            return Ok(None);
        }
        let (Some(slo), Some(shi)) = (
            MIN_TIMESTAMP.checked_add(db.stride_us),
            (END_TIMESTAMP - 1).checked_sub(db.stride_us),
        ) else {
            return Ok(None);
        };
        if slo > shi {
            return Ok(None);
        }
        sift_rs_tb_safe_intersect(ti, slo, shi, true);
        let next = list_nth(args, 1);
        if ti.empty {
            return Ok(Some(next));
        }
        if (ti.has_lo && !tb_ceil_datebin(&db, &mut ti.lo))
            || (ti.has_hi && !tb_ceil_datebin(&db, &mut ti.hi))
        {
            return Ok(None);
        }
        if ti.has_lo && ti.has_hi && ti.lo >= ti.hi {
            ti.empty = true;
        }
        Ok(Some(next))
    }
}

fn date_bounds(
    ti: &mut TimeInterval,
    lower: i64,
    upper: i64,
    mode: u64,
) -> Result<bool, SiftError> {
    let convert = |day| {
        let mut result = planner::DateToTs {
            number0: day,
            value0: mode,
            ..Default::default()
        };
        result.execute()?;
        Ok::<_, SiftError>(result)
    };
    let lo = convert(lower)?;
    let hi = convert(upper)?;
    if lo.number2 != 0 || hi.number2 != 0 {
        return Ok(false);
    }
    ti.safe_lo = lo.number1;
    ti.safe_hi = hi.number1 - 1;
    Ok(true)
}

pub fn tb_peel_cast(
    funcid: u32,
    args: *const c_void,
    ti: &mut TimeInterval,
) -> Result<Option<*const c_void>, SiftError> {
    if list_len(args) != 1 {
        return Ok(None);
    }
    let next = list_nth(args, 0);
    if funcid == F_DATE_TIMESTAMP && ti.typ == DATEOID {
        if ti.may_raise {
            let (lo, hi) = (
                ti.safe_lo.max(SIFT_TB_DATE_MIN),
                (ti.safe_hi + 1).min(SIFT_TB_DATE_TS_MAX),
            );
            if !date_bounds(ti, lo, hi, 1)? {
                return Ok(None);
            }
        }
        if !ti.empty {
            if ti.has_lo {
                let mut a = planner::DateToTs::default();
                a.number0 = ti.lo;
                a.value0 = 1;

                a.execute()?;
                if a.number2 != 0 {
                    return Ok(None);
                }
                ti.lo = a.number1;
            }
            if ti.has_hi {
                let mut a = planner::DateToTs::default();
                a.number0 = ti.hi;
                a.value0 = 1;

                a.execute()?;
                if a.number2 != 0 {
                    return Ok(None);
                }
                ti.hi = a.number1;
            }
        }
        ti.typ = TIMESTAMPOID;
        return Ok(Some(next));
    }
    if funcid == F_DATE_TIMESTAMPTZ && ti.typ == DATEOID {
        ti.tz_dependent = true;
        if ti.may_raise {
            let (lo, hi) = (
                (ti.safe_lo + 1).max(SIFT_TB_DATE_MIN + 1),
                ti.safe_hi.min(SIFT_TB_DATE_TS_MAX - 1),
            );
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
        // SAFETY: `ti` is valid.
        unsafe { sift_rs_tb_peel_cast_ts_date(ti) };
        return Ok(Some(next));
    }
    Ok(None)
}

pub use crate::plan::qual::scan_bounds::*;
