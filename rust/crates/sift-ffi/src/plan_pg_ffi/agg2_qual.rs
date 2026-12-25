//! Rust replacement for `plan_agg2_qual_shells.c`:
//! Inverse time-bound extraction (`sift_agg_time_bound_of`) and unnest planner rules
//! (`sift_agg_two_const_double`, `sift_agg_cells_vqual_dict_var`,
//! `sift_agg_cells_month_key_ok`, `sift_agg_table_elems_seed`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::pg::{
    BTGREATER_STRATEGY_NUMBER, BTLESS_STRATEGY_NUMBER, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID,
    INT4OID, INT8OID, INTERVALOID, JSONBOID, NUMERICOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
    USECS_PER_DAY,
};
use sift_host::SiftError;
use sift_plan_ir::agg2_time_bounds::{END_TIMESTAMP, MIN_TIMESTAMP, TimeInterval};

use crate::agg_exec_f2_ffi::CSiftInterval16;
use crate::agg_exec_f2_ffi::tseries_win::CSiftDateBin;
use crate::agg1_exec_ffi::win_datebin::{sift_datebin_init, sift_datebin_one};
use crate::agg2_planner_ffi::time_bounds_ffi::{
    CSiftTimeBound, sift_rs_tb_extract_year_plan, sift_rs_tb_init_op, sift_rs_tb_parse_year_f64,
    sift_rs_tb_parse_year_numeric, sift_rs_tb_peel_cast_ts_date, sift_rs_tb_peel_shift_date,
    sift_rs_tb_peel_shift_ts, sift_rs_tb_safe_intersect, sift_rs_tb_trunc_margin_hi,
    sift_rs_tb_trunc_unit,
};
use crate::agg2_planner_ffi::unnest_rules::{
    sift_agg_table_elem_type, sift_rs_cells_month_key_ok, sift_rs_table_elems_seed_kind,
    sift_rs_two_i64_exact_f64,
};
use crate::c_host::sift_host_free;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_tbl2_ffi::col_am_preds::xtime_pair;

use super::agg2_shells::{CSiftAggElemRte, CSiftAggXElem};
use super::{
    SiftPmLeafArgs, leaf_op, leaf_q, list_len, list_nth, list_nth_oid, node_kind, pg_str_eq_ci,
    sift_agg_class, sift_agg_key_bin, sift_agg_param_value, sift_agg_utc_zone, sift_f4_datum_wide,
    sift_strip_relabel_const, strip_relabel_node,
};

pub(super) const SIFT_TB_DATE_MIN: i64 = -2_451_545; // DATETIME_MIN_JULIAN (0) - POSTGRES_EPOCH_JDATE (2451545)
pub(super) const SIFT_TB_DATE_TS_MAX: i64 = 109_203_528 - 2_451_545 - 1; // TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1
pub(super) const SIFT_TB_MAX_DEPTH: usize = 6;
pub(super) const SDB_OK: u32 = 0;
pub(super) const SAGG_E_OBJECT_KEYS: u32 = 4;

pub(super) const F_DATE_PLI: u32 = 1141;
pub(super) const F_DATE_MII: u32 = 1142;
pub(super) const F_DATE_PART_TEXT_TIMESTAMPTZ: u32 = 1171;
pub(super) const F_DATE_TIMESTAMPTZ: u32 = 1178;
pub(super) const F_TIMESTAMPTZ_PL_INTERVAL: u32 = 1189;
pub(super) const F_TIMESTAMPTZ_MI_INTERVAL: u32 = 1190;
pub(super) const F_DATE_TRUNC_TEXT_TIMESTAMPTZ: u32 = 1217;
pub(super) const F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT: u32 = 1284;
pub(super) const F_DATE_PART_TEXT_DATE: u32 = 1384;
pub(super) const F_DATE_TRUNC_TEXT_TIMESTAMP: u32 = 2020;
pub(super) const F_DATE_PART_TEXT_TIMESTAMP: u32 = 2021;
pub(super) const F_TIMESTAMP_DATE: u32 = 2024;
pub(super) const F_DATE_TIMESTAMP: u32 = 2029;
pub(super) const F_TIMESTAMP_PL_INTERVAL: u32 = 2032;
pub(super) const F_TIMESTAMP_MI_INTERVAL: u32 = 2033;
pub(super) const F_INTERVAL_PL_TIMESTAMP: u32 = 2548;
pub(super) const F_INTERVAL_PL_TIMESTAMPTZ: u32 = 2549;
pub(super) const F_INTEGER_PL_DATE: u32 = 2550;
pub(super) const F_DATE_BIN_INTERVAL_TIMESTAMP_TIMESTAMP: u32 = 6177;
pub(super) const F_DATE_BIN_INTERVAL_TIMESTAMPTZ_TIMESTAMPTZ: u32 = 6178;
pub(super) const F_EXTRACT_TEXT_DATE: u32 = 6199;
pub(super) const F_EXTRACT_TEXT_TIMESTAMP: u32 = 6202;
pub(super) const F_EXTRACT_TEXT_TIMESTAMPTZ: u32 = 6203;

pub(super) fn tb_not_finite(t: u32, v: i64) -> bool {
    if t == DATEOID {
        v == i64::from(i32::MIN) || v == i64::from(i32::MAX)
    } else {
        v == i64::MIN || v == i64::MAX
    }
}

pub(super) fn tb_eval_const(n: *const c_void, params: *const c_void) -> Option<(u32, usize)> {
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

pub(super) fn tb_date_to_tz_exact(d: i32) -> Result<Option<i64>, SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.u[0] = 3;
    a.i[0] = i64::from(d);
    leaf_op(4, &mut a)?;
    Ok((a.u[0] != 0).then_some(a.i[1]))
}

pub(super) fn tb_year_to_bound(
    typ: u32,
    year: i64,
    tz_dep: &mut bool,
) -> Result<Option<i64>, SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.u[0] = 0;
    a.i[0] = year;
    leaf_op(4, &mut a)?;
    let day = a.i[1] as i32;
    if typ == DATEOID {
        return Ok(Some(i64::from(day)));
    }
    if typ == TIMESTAMPOID {
        let mut b = SiftPmLeafArgs::default();
        b.u[0] = 1;
        b.i[0] = i64::from(day);
        leaf_op(4, &mut b)?;
        return Ok((b.i[2] == 0).then_some(b.i[1]));
    }
    if typ == TIMESTAMPTZOID {
        if let Some(tz) = tb_date_to_tz_exact(day)? {
            *tz_dep = true;
            return Ok(Some(tz));
        }
    }
    Ok(None)
}

pub(super) fn tb_parse_year_const(
    typid: u32,
    val: usize,
) -> Result<Option<(i64, bool)>, SiftError> {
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
        // SAFETY: `val` is a valid float4/float8 Datum.
        let d = if typid == FLOAT4OID {
            unsafe { sift_f4_datum_wide(val) }
        } else {
            f64::from_bits(val as u64)
        };
        let (mut y, mut frac) = (0i64, false);
        // SAFETY: out pointers are valid.
        return Ok(unsafe { sift_rs_tb_parse_year_f64(d, &mut y, &mut frac) }.then_some((y, frac)));
    }
    if typid == NUMERICOID {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 13;
        a.u[0] = val as u64;
        leaf_op(6, &mut a)?;
        let s = a.u[0] as usize as *mut c_char;
        let (mut y, mut frac) = (0i64, false);
        // SAFETY: `s` is a valid C string returned by `numeric_out`.
        let ok = unsafe { sift_rs_tb_parse_year_numeric(s, &mut y, &mut frac) };
        // SAFETY: `s` was palloc'd by `numeric_out`.
        unsafe { sift_host_free(s.cast()) };
        return Ok(ok.then_some((y, frac)));
    }
    Ok(None)
}

pub(super) fn tb_text_const_cstring(
    node: *const c_void,
) -> Result<Option<(usize, *mut c_char)>, SiftError> {
    let Some(datum) = super::text_const_datum(strip_relabel_node(node)) else {
        return Ok(None);
    };
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 14;
    a.u[0] = datum;
    leaf_op(6, &mut a)?;
    Ok(Some((datum as usize, a.u[0] as usize as *mut c_char)))
}

pub(super) fn tb_extract_year_init(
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
    unsafe { sift_host_free(uname.cast()) };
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
    // SAFETY: out pointers are writable.
    let plan = unsafe {
        sift_rs_tb_extract_year_plan(
            arg_type,
            strat,
            y,
            has_frac,
            &mut has_lo,
            &mut ylo,
            &mut has_hi,
            &mut yhi,
        )
    };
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

pub(super) fn tb_call_trunc(
    funcid: u32,
    unit_d: usize,
    tz_d: usize,
    v: i64,
) -> Result<i64, SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.u[0] = u64::from(funcid);
    a.u[1] = unit_d as u64;
    a.u[2] = tz_d as u64;
    a.u[3] = 0;
    a.i[0] = v;
    leaf_op(5, &mut a)?;
    Ok(a.i[1])
}

#[allow(clippy::too_many_arguments)]
pub(super) fn tb_trunc_bucket(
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
    let mut a = SiftPmLeafArgs::default();
    a.u[0] = u64::from(funcid);
    a.u[1] = tz_d as u64;
    a.u[3] = 1;
    a.i[0] = fl;
    a.i[1] = i64::from(step.0);
    a.i[2] = i64::from(step.1);
    a.i[3] = step.2;
    leaf_op(5, &mut a)?;
    let nxt = a.i[0];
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

pub(super) fn tb_peel_trunc(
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
        if c[0] != 0 || (c[1] as u32) != TEXTOID || !unsafe { sift_agg_utc_zone(tzc) } {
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
    unsafe { sift_host_free(us.cast()) };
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

pub(super) fn tb_ceil_datebin(db: &CSiftDateBin, bound: &mut i64) -> bool {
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

pub(super) fn tb_peel_datebin(
    funcid: u32,
    args: *const c_void,
    params: *const c_void,
    ti: &mut TimeInterval,
) -> Result<Option<*const c_void>, SiftError> {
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
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 1;
    a.u[0] = st_v as u64;
    leaf_op(7, &mut a)?;
    if a.u[1] == 0 {
        return Ok(None);
    }
    let siv = CSiftInterval16 {
        time: a.i[3],
        day: a.i[2] as i32,
        month: a.i[1] as i32,
    };
    // SAFETY: `CSiftDateBin` is POD.
    let mut db: CSiftDateBin = unsafe { core::mem::zeroed() };
    // SAFETY: `db` and `siv` are valid.
    unsafe { sift_datebin_init(&mut db, &siv, or_v as i64) };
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
    // SAFETY: `ti` is valid.
    unsafe { sift_rs_tb_safe_intersect(ti, slo, shi, true) };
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

pub(super) fn tb_peel_cast(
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
            let mut a1 = SiftPmLeafArgs::default();
            a1.u[0] = 1;
            a1.i[0] = ti.safe_lo.max(SIFT_TB_DATE_MIN);
            leaf_op(4, &mut a1)?;
            let mut a2 = SiftPmLeafArgs::default();
            a2.u[0] = 1;
            a2.i[0] = (ti.safe_hi + 1).min(SIFT_TB_DATE_TS_MAX);
            leaf_op(4, &mut a2)?;
            if a1.i[2] != 0 || a2.i[2] != 0 {
                return Ok(None);
            }
            ti.safe_lo = a1.i[1];
            ti.safe_hi = a2.i[1] - 1;
        }
        if !ti.empty {
            if ti.has_lo {
                let mut a = SiftPmLeafArgs::default();
                a.u[0] = 1;
                a.i[0] = ti.lo;
                leaf_op(4, &mut a)?;
                if a.i[2] != 0 {
                    return Ok(None);
                }
                ti.lo = a.i[1];
            }
            if ti.has_hi {
                let mut a = SiftPmLeafArgs::default();
                a.u[0] = 1;
                a.i[0] = ti.hi;
                leaf_op(4, &mut a)?;
                if a.i[2] != 0 {
                    return Ok(None);
                }
                ti.hi = a.i[1];
            }
        }
        ti.typ = TIMESTAMPOID;
        return Ok(Some(next));
    }
    if funcid == F_DATE_TIMESTAMPTZ && ti.typ == DATEOID {
        ti.tz_dependent = true;
        if ti.may_raise {
            let mut a1 = SiftPmLeafArgs::default();
            a1.u[0] = 2;
            a1.i[0] = (ti.safe_lo + 1).max(SIFT_TB_DATE_MIN + 1);
            leaf_op(4, &mut a1)?;
            let mut a2 = SiftPmLeafArgs::default();
            a2.u[0] = 2;
            a2.i[0] = ti.safe_hi.min(SIFT_TB_DATE_TS_MAX - 1);
            leaf_op(4, &mut a2)?;
            if a1.i[2] != 0 || a2.i[2] != 0 {
                return Ok(None);
            }
            ti.safe_lo = a1.i[1];
            ti.safe_hi = a2.i[1] - 1;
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

pub use super::agg2_qual_bounds::*;
