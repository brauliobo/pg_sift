//! Rust implementation of `agg_exec_call_raises.c` (builtin/extension function
//! raise safety, user-compared types, regex/jsonb/calendar safety, hashed-test
//! and op-support checks, and `agg_inner_quals`).

use super::native;
use crate::abi::consts::{RELKIND_MATVIEW, RTE_RELATION};
use crate::ile::leaf;
use crate::plan::consts::RELKIND_FOREIGN_TABLE;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_pg_agg_exec::shared::fields;
use sift_pg_base::abi::consts::F_TIMESTAMP_DATE;

use sift_abi::pg::{
    BOOLOID, BPCHAROID, BYTEAOID, CHAROID, DATEOID, FIRST_NORMAL_OID, FLOAT4OID, FLOAT8OID,
    INT2OID, INT4OID, INT8OID, INTERVALOID, JSONBOID, JSONOID, NAMEOID, NUMERICOID, OIDOID,
    TEXTOID, TIMEOID, TIMESTAMPOID, TIMESTAMPTZOID, TIMETZOID, USECS_PER_DAY, UUIDOID, VARCHAROID,
};
use sift_agg_vexpr::agg_root::{
    agg_json_value_type_safe as json_value_type_safe,
    is_raising_builtin_name as call_is_raising_name,
    is_volatile_quiet_name as volatile_call_quiet_name,
};
use sift_host::SiftError;

use crate::guard::cstr_or_empty;
use crate::hooks::pg_op;
use crate::ile_pg_entry;

use super::bounds::{
    date_op_safe_impl, extract_date_range_impl, int_const_in_impl, int_op_overflows_impl,
    interval_day_bounds_impl, series_raises_impl, time_in_range_impl, ts_arg_safe_in_quals_impl,
};
use super::safety::cast_raises_impl;
use crate::ile::pg::TAG_CASE_EXPR;
use crate::ile::pg::TAG_COERCE_VIA_IO;
use crate::ile::pg::TAG_CONST;
use crate::ile::pg::TAG_FUNCEXPR;
use crate::ile::pg::TAG_JSON_EXPR;
use crate::ile::pg::TAG_NEXT_VALUE_EXPR;
use crate::ile::pg::TAG_VAR;
use crate::ile::pg::expr_type;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::node_tag;
use crate::ile::pg::pg_free;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::u64_ptr;

const INT2ARRAYOID: u32 = 1005;
use crate::abi::consts::INT4ARRAYOID;
const FLOAT8ARRAYOID: u32 = 1022;
use crate::abi::consts::RECORDOID;
const TYPTYPE_COMPOSITE: u64 = b'c' as u64;
use sift_abi::pg::ENUM_TYPE_CODE as TYPTYPE_ENUM;
const RTE_TABLEFUNC: u64 = 4;
const COMPARED_DEPTH: i32 = 8;

const F_GENERATE_SERIES_TS: u32 = 938;
const F_GENERATE_SERIES_TSTZ: u32 = 939;
use crate::abi::consts::F_TIMESTAMPTZ_DATE;
const F_JSONB_BUILD_ARRAY_: u32 = 3272;
const F_JSONB_BUILD_OBJECT_: u32 = 3274;

const TAG_COERCE_TO_DOMAIN: i32 = 32;
const CALL_RAISES_TAG_ARRAY_EXPR: i32 = 53;
const TAG_SUBSCRIPTING_REF: i32 = 54;
const TAG_JSON_CTOR_EXPR: i32 = 55;
const TAG_JSON_IS_PRED: i32 = 56;
const TAG_XML_EXPR: i32 = 57;
const TAG_TABLE_FUNC: i32 = 58;

const BASE_CAL_UNITS: &[&str] = &[
    "microsecond",
    "microseconds",
    "millisecond",
    "milliseconds",
    "second",
    "seconds",
    "minute",
    "minutes",
    "hour",
    "hours",
    "day",
    "days",
    "week",
    "weeks",
    "month",
    "months",
    "quarter",
    "quarters",
    "year",
    "years",
    "decade",
    "decades",
    "century",
    "centuries",
    "millennium",
    "millennia",
];
const PEXT_CAL_UNITS: &[&str] = &[
    "epoch",
    "dow",
    "isodow",
    "doy",
    "isoyear",
    "julian",
    "timezone",
    "timezone_hour",
    "timezone_minute",
];
pub const REGEX_OPS: &[&str] = &[
    "textregexeq",
    "textregexne",
    "nameregexeq",
    "nameregexne",
    "texticregexeq",
    "texticregexne",
    "nameicregexeq",
    "nameicregexne",
];

fn safe_int_divisor(name: &str, args: *mut c_void) -> Result<bool, SiftError> {
    if !name.starts_with("int") || (!name.contains("div") && !name.contains("mod")) {
        return Ok(false);
    }
    if list_len(args)? != 2 {
        return Ok(false);
    }
    let k = list_nth(args, 1)?;
    if node_tag(k)? != TAG_CONST {
        return Ok(false);
    }
    let kv = pg_op(11, ptr_u64(k), 0, 0)?;
    if (kv >> 32) != 0 || !matches!(kv as u32, INT2OID | INT4OID | INT8OID) {
        return Ok(false);
    }
    let v = pg_op(11, ptr_u64(k), 0, 1)? as i64;
    Ok(v != 0 && v != -1)
}

fn path_call_raises(args: *mut c_void) -> Result<bool, SiftError> {
    let n = list_len(args)?;
    let path = if n >= 2 {
        list_nth(args, 1)?
    } else {
        ptr::null_mut()
    };
    let vars = if n >= 3 {
        list_nth(args, 2)?
    } else {
        ptr::null_mut()
    };
    let silent = if n >= 4 {
        list_nth(args, 3)?
    } else {
        ptr::null_mut()
    };
    let no_object = if !vars.is_null() {
        if node_tag(vars)? != TAG_CONST {
            true
        } else {
            let kv = pg_op(11, ptr_u64(vars), 0, 0)?;
            (kv >> 32) == 0 && (leaf::json_flags(vars)? & 1) == 0
        }
    } else {
        false
    };
    let quiet = !silent.is_null()
        && node_tag(silent)? == TAG_CONST
        && (pg_op(11, ptr_u64(silent), 0, 0)? >> 32) == 0
        && (leaf::constant_value(ptr_u64(silent))? != 0);
    if no_object {
        return Ok(true);
    }
    if quiet {
        return Ok(false);
    }
    if path.is_null()
        || node_tag(path)? != TAG_CONST
        || (pg_op(11, ptr_u64(path), 0, 0)? >> 32) != 0
    {
        return Ok(true);
    }
    super::jsonb::jsp_raises_const(path)
}

fn field_raises(args: *mut c_void) -> Result<bool, SiftError> {
    if list_len(args)? != 3 {
        return Ok(true);
    }
    let k = list_nth(args, 2)?;
    if node_tag(k)? != TAG_CONST {
        return Ok(true);
    }
    let kv = pg_op(11, ptr_u64(k), 0, 0)?;
    Ok((kv >> 32) == 0 && (pg_op(11, ptr_u64(k), 0, 1)? as i64 as i32) == 0)
}

fn text_const_arg(args: *mut c_void, idx: i32) -> Result<Option<Option<*mut c_void>>, SiftError> {
    let n = list_nth(args, idx)?;
    if node_tag(n)? != TAG_CONST {
        return Ok(None);
    }
    let kv = pg_op(11, ptr_u64(n), 0, 0)?;
    if (kv >> 32) != 0 {
        return Ok(Some(None));
    }
    if kv as u32 != TEXTOID {
        return Ok(None);
    }
    Ok(Some(Some(native::text_ptr(n as *mut _)?)))
}

fn cal_unit_raises(
    src: &str,
    args: *mut c_void,
    part: bool,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
    queries: *mut sift_abi::PgList,
    ignore_bc_trunc: bool,
) -> Result<bool, SiftError> {
    if !matches!(
        src,
        "timestamp_trunc"
            | "timestamptz_trunc"
            | "timestamptz_trunc_zone"
            | "timestamp_part"
            | "timestamptz_part"
    ) {
        return Ok(true);
    }
    let nargs = list_len(args)?;
    let max_args = if part { 2 } else { 3 };
    if nargs < 2 || nargs > max_args {
        return Ok(true);
    }
    let Some(u_opt) = text_const_arg(args, 0)? else {
        return Ok(true);
    };
    let Some(us_ptr) = u_opt else {
        return Ok(false);
    };
    // SAFETY: `us_ptr` is a valid C string from `TextDatumGetCString`.
    let us = unsafe { cstr_or_empty(us_ptr.cast()) }.to_ascii_lowercase();
    pg_free(us_ptr)?;
    let mut idx = -1i32;
    let mut ok = false;
    for (i, &b) in BASE_CAL_UNITS.iter().enumerate() {
        if us == b {
            ok = true;
            idx = i as i32;
            break;
        }
    }
    if part && !ok {
        let lim = if src == "timestamptz_part" {
            PEXT_CAL_UNITS.len()
        } else {
            PEXT_CAL_UNITS.len() - 3
        };
        ok = PEXT_CAL_UNITS[..lim].iter().any(|&p| us == p);
    }
    if !ok {
        return Ok(true);
    }
    if !part && nargs == 3 {
        let Some(z_opt) = text_const_arg(args, 2)? else {
            return Ok(true);
        };
        let Some(zs) = z_opt else {
            return Ok(false);
        };
        let zok =
            native::setting_bool(1, ptr_u64(zs), core::ptr::null_mut(), core::ptr::null_mut())?;
        pg_free(zs)?;
        if !zok {
            return Ok(true);
        }
    }
    let min_idx = if src == "timestamp_trunc" { 14 } else { 6 };
    if !ignore_bc_trunc && !part && idx >= min_idx {
        let ts_raw = list_nth(args, 1)?;
        if ts_arg_safe_in_quals_impl(ts_raw, quals, rtable, queries, false)? {
            return Ok(false);
        }
        let cw = native::time_limits_raw()?;
        let min_ts = cw[4] as i64;
        let end_ts = cw[5] as i64;
        let mut lo_us = min_ts + 366_002i64 * USECS_PER_DAY;
        let ts_arg = u64_ptr::<c_void>(pg_op(5, ptr_u64(ts_raw), 0, 0)?);
        if idx < 20 && !ts_arg.is_null() && node_tag(ts_arg)? == TAG_FUNCEXPR {
            let f_args = u64_ptr::<c_void>(pg_op(13, ptr_u64(ts_arg), 0, 1)?);
            let fid = pg_op(13, ptr_u64(ts_arg), 0, 0)? as u32;
            if list_len(f_args)? == 1 && (fid == F_TIMESTAMP_DATE || fid == F_TIMESTAMPTZ_DATE) {
                lo_us = min_ts;
            }
        }
        return Ok(!time_in_range_impl(
            ts_raw,
            lo_us,
            end_ts - 1,
            true,
            quals,
            rtable,
        )?);
    }
    Ok(false)
}

fn setting_raises(args: *mut c_void) -> Result<bool, SiftError> {
    if list_len(args)? < 1 {
        return Ok(true);
    }
    let nm = list_nth(args, 0)?;
    if node_tag(nm)? != TAG_CONST {
        return Ok(true);
    }
    let kv = pg_op(11, ptr_u64(nm), 0, 0)?;
    if (kv >> 32) != 0 || kv as u32 != TEXTOID {
        return Ok(true);
    }
    let s = native::text_ptr(nm as *mut _)?;
    let safe = native::setting_bool(0, ptr_u64(s), core::ptr::null_mut(), core::ptr::null_mut())?;
    pg_free(s)?;
    Ok(!safe)
}

pub fn agg_json_value_type_safe(t: u32, is_jsonb: bool) -> bool {
    json_value_type_safe(t, is_jsonb)
}

fn build_object_raises(args: *mut c_void, is_jsonb: bool) -> Result<bool, SiftError> {
    let n = list_len(args)?;
    if n % 2 != 0 {
        return Ok(true);
    }
    for i in 0..n {
        let a = list_nth(args, i)?;
        let et = expr_type(a)?;
        let t = leaf::base_type(et)? as u32;
        if i % 2 == 0 {
            if node_tag(a)? != TAG_CONST
                || (pg_op(11, ptr_u64(a), 0, 0)? >> 32) != 0
                || !matches!(
                    t,
                    TEXTOID | VARCHAROID | UNKNOWNOID | INT2OID | INT4OID | INT8OID | BOOLOID
                )
            {
                return Ok(true);
            }
        } else if !json_value_type_safe(t, is_jsonb) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn jsonb_array_input_raises(n: *mut c_void) -> Result<bool, SiftError> {
    let ty = expr_type(n)?;
    if ty != JSONBOID {
        return Ok(!json_value_type_safe(ty, true));
    }
    match node_tag(n)? {
        TAG_CONST => {
            if (pg_op(11, ptr_u64(n), 0, 0)? >> 32) != 0 {
                return Ok(false);
            }
            Ok((leaf::json_flags(n)? & 2) == 0)
        }
        TAG_CASE_EXPR => {
            let whens = u64_ptr::<c_void>(pg_op(17, ptr_u64(n), 0, 1)?);
            for i in 0..list_len(whens)? {
                let w = list_nth(whens, i)?;
                let res = u64_ptr::<c_void>(pg_op(17, ptr_u64(w), 0, 5)?);
                if jsonb_array_input_raises(res)? {
                    return Ok(true);
                }
            }
            let def = u64_ptr::<c_void>(pg_op(17, ptr_u64(n), 0, 2)?);
            jsonb_array_input_raises(def)
        }
        TAG_FUNCEXPR => {
            let fid = pg_op(13, ptr_u64(n), 0, 0)? as u32;
            if fid == F_JSONB_BUILD_OBJECT_ || fid == F_JSONB_BUILD_ARRAY_ {
                return Ok(false);
            }
            let variadic = native::expression_bool(ptr_u64(n), 17, 0)?;
            if !variadic && (fid == F_JSONB_BUILD_OBJECT_ANY || fid == F_JSONB_BUILD_ARRAY_ANY) {
                let fargs = u64_ptr::<c_void>(pg_op(13, ptr_u64(n), 0, 1)?);
                for i in 0..list_len(fargs)? {
                    if jsonb_array_input_raises(list_nth(fargs, i)?)? {
                        return Ok(true);
                    }
                }
                return Ok(false);
            }
            Ok(true)
        }
        _ => Ok(true),
    }
}

fn build_array_raises(args: *mut c_void, is_jsonb: bool) -> Result<bool, SiftError> {
    for i in 0..list_len(args)? {
        let a = list_nth(args, i)?;
        let r = if is_jsonb {
            jsonb_array_input_raises(a)?
        } else {
            !json_value_type_safe(expr_type(a)?, false)
        };
        if r {
            return Ok(true);
        }
    }
    Ok(false)
}

fn series_ts_safe(
    d: *const c_void,
    rtable: *mut sift_abi::PgList,
    queries: *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    let d = u64_ptr::<c_void>(pg_op(5, ptr_u64(d), 0, 0)?);
    if d.is_null() || node_tag(d)? != TAG_VAR || rtable.is_null() {
        return Ok(false);
    }
    let vv = pg_op(10, ptr_u64(d), 0, 0)?;
    let vno = (vv & 0xffff) as i32;
    let vatt = ((vv >> 16) & 0xffff) as i16;
    if ((vv >> 32) & 0xffff) != 0 || vatt != 1 || vno < 1 || vno > list_len(rtable.cast())? {
        return Ok(false);
    }
    let rte = list_nth(rtable.cast(), vno - 1)?;
    let rw = fields::rte(ptr_u64(rte));
    let fns = u64_ptr::<c_void>(rw[4]);
    if rw[0] != RTE_FUNCTION || list_len(fns)? != 1 {
        return Ok(false);
    }
    let f = fields::range_function(ptr_u64(list_nth(fns, 0)?))[0] as *mut core::ffi::c_void;
    if node_tag(f)? != TAG_FUNCEXPR {
        return Ok(false);
    }
    let fid = pg_op(13, ptr_u64(f), 0, 0)? as u32;
    let fargs = u64_ptr::<c_void>(pg_op(13, ptr_u64(f), 0, 1)?);
    if (fid != F_GENERATE_SERIES_TS && fid != F_GENERATE_SERIES_TSTZ) || list_len(fargs)? != 3 {
        return Ok(false);
    }
    let step = list_nth(fargs, 2)?;
    if node_tag(step)? != TAG_CONST {
        return Ok(false);
    }
    let sk = pg_op(11, ptr_u64(step), 0, 0)?;
    if (sk >> 32) != 0 || sk as u32 != INTERVALOID {
        return Ok(false);
    }
    let iw = native::literal_raw(step as *mut _, 2, 0)?;
    if iw[0] != 0 || (iw[1] == 0 && iw[2] == 0 && iw[3] == 0) {
        return Ok(false);
    }
    let Some((slo, shi)) = interval_day_bounds_impl(step, rtable, queries)? else {
        return Ok(false);
    };
    let cw = native::time_limits_raw()?;
    let lo_us = (cw[4] as i64) + 366_002i64 * USECS_PER_DAY;
    let hi_us = ((cw[5] as i64) - 1) - 366_002i64 * USECS_PER_DAY;
    Ok(slo >= -200_000
        && shi <= 200_000
        && time_in_range_impl(
            list_nth(fargs, 0)?,
            lo_us,
            hi_us,
            false,
            ptr::null_mut(),
            rtable,
        )?
        && time_in_range_impl(
            list_nth(fargs, 1)?,
            lo_us,
            hi_us,
            false,
            ptr::null_mut(),
            rtable,
        )?)
}

fn series_ts_op_safe(
    name: &str,
    args: *mut c_void,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
    queries: *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    if list_len(args)? != 2 {
        return Ok(false);
    }
    let iv_first = match name {
        "date_pl_interval"
        | "date_mi_interval"
        | "timestamp_pl_interval"
        | "timestamp_mi_interval"
        | "timestamptz_pl_interval"
        | "timestamptz_mi_interval" => false,
        "interval_pl_date" | "interval_pl_timestamp" | "interval_pl_timestamptz" => true,
        _ => return Ok(false),
    };
    let iv = list_nth(args, i32::from(!iv_first))?;
    let ts = list_nth(args, i32::from(iv_first))?;
    let Some((lo, hi)) = interval_day_bounds_impl(iv, rtable, queries)? else {
        return Ok(false);
    };
    Ok(lo >= -200_000
        && hi <= 200_000
        && (series_ts_safe(ts, rtable, queries)?
            || ts_arg_safe_in_quals_impl(ts, quals, rtable, queries, true)?))
}

pub fn name_raises(
    name: &str,
    args: *mut c_void,
    quals: *mut c_void,
    rtable: *mut sift_abi::PgList,
    queries: *mut sift_abi::PgList,
    ignore_bc_trunc: bool,
) -> Result<bool, SiftError> {
    if name.starts_with("pg_advisory_") || name.starts_with("pg_try_advisory_") {
        return Ok(true);
    }
    if let Some(rest) = name.strip_prefix("jsonb_path_") {
        return Ok(!name.contains("_opr") && (rest.starts_with("match") || path_call_raises(args)?));
    }
    if name == "numeric_int4" && extract_date_range_impl(args, quals, rtable)?.is_some() {
        return Ok(false);
    }
    if call_is_raising_name(name) {
        return Ok(!safe_int_divisor(name, args)?
            && !date_op_safe_impl(name, args, quals, rtable, queries, ignore_bc_trunc)?
            && !series_ts_op_safe(name, args, quals, rtable, queries)?);
    }
    if int_op_overflows_impl(name, args, quals, rtable)? {
        return Ok(true);
    }
    match name {
        "numeric" => Ok(list_len(args)? == 2),
        "substring" => Ok(list_len(args)? == 3),
        "split_part" => field_raises(args),
        "generate_series" => series_raises_impl(args),
        "current_setting" => setting_raises(args),
        "jsonb_build_object" | "json_build_object" => {
            build_object_raises(args, name == "jsonb_build_object")
        }
        "jsonb_build_array" | "json_build_array" => {
            build_array_raises(args, name == "jsonb_build_array")
        }
        "timestamp_trunc" | "timestamptz_trunc" | "timestamptz_trunc_zone" | "interval_trunc" => {
            cal_unit_raises(name, args, false, quals, rtable, queries, ignore_bc_trunc)
        }
        "timestamp_part" | "timestamptz_part" | "interval_part" | "time_part" | "timetz_part" => {
            cal_unit_raises(name, args, true, quals, rtable, queries, ignore_bc_trunc)
        }
        "text_substr" | "bytea_substr" => {
            let n = list_len(args)?;
            let last = if n > 0 {
                list_nth(args, n - 1)?
            } else {
                ptr::null_mut()
            };
            Ok(!int_const_in_impl(last, 0, i64::from(i32::MAX), true)?)
        }
        _ => Ok(false),
    }
}

pub fn user_range(typid: u32) -> Result<bool, SiftError> {
    if typid < FIRST_NORMAL_OID {
        return Ok(false);
    }
    let t = leaf::base_type(typid)? as u32;
    Ok(t >= FIRST_NORMAL_OID
        && (native::type_info_bool(3, u64::from(t))? || native::type_info_bool(4, u64::from(t))?))
}

pub fn user_opr(opr: u32) -> Result<bool, SiftError> {
    if opr == 0 {
        return Ok(false);
    }
    Ok(opr >= FIRST_NORMAL_OID
        || (leaf::operator_function(u64::from(opr))? as u32) >= FIRST_NORMAL_OID)
}

pub fn own_comparison(t: u32) -> Result<bool, SiftError> {
    let w = native::type_cache_raw(u64::from(t))?;
    Ok((w[2] as u32) >= FIRST_NORMAL_OID
        || (w[3] as u32) >= FIRST_NORMAL_OID
        || (w[4] as u32) >= FIRST_NORMAL_OID
        || user_opr(w[5] as u32)?
        || user_opr(w[6] as u32)?
        || user_opr(w[7] as u32)?)
}

pub fn user_compared(typid: u32, depth: i32) -> Result<bool, SiftError> {
    if depth > COMPARED_DEPTH {
        return Ok(true);
    }
    if matches!(
        typid,
        BOOLOID
            | INT2OID
            | INT4OID
            | INT8OID
            | FLOAT4OID
            | FLOAT8OID
            | NUMERICOID
            | TEXTOID
            | VARCHAROID
            | BPCHAROID
            | NAMEOID
            | CHAROID
            | BYTEAOID
            | DATEOID
            | TIMEOID
            | TIMETZOID
            | TIMESTAMPOID
            | TIMESTAMPTZOID
            | INTERVALOID
            | UUIDOID
            | JSONOID
            | JSONBOID
            | OIDOID
            | TIDOID
            | INT2ARRAYOID
            | INT4ARRAYOID
            | INT8ARRAYOID
            | TEXTARRAYOID
            | FLOAT8ARRAYOID
    ) {
        return Ok(false);
    }
    let mut t = leaf::base_type(typid)? as u32;
    let elem = pg_op(25, u64::from(t), 0, 11)? as u32;
    if t == RECORDOID {
        return Ok(true);
    }
    if elem != 0 {
        return user_compared(elem, depth + 1);
    }
    if native::type_info_bool(4, u64::from(t))? {
        t = leaf::multirange_range(t)? as u32;
    }
    let tt = leaf::type_kind(t)?;
    if tt != TYPTYPE_COMPOSITE {
        return Ok(t >= FIRST_NORMAL_OID
            && (native::type_info_bool(3, u64::from(t))? || (depth > 0 && tt != TYPTYPE_ENUM)));
    }
    if own_comparison(t)? {
        return Ok(true);
    }
    let mut attrs = [0u32; 256];
    let n = leaf::attributes(t, attrs.as_mut_ptr().cast(), 256)? as usize;
    for &at in &attrs[..n.min(256)] {
        if user_compared(at, depth + 1)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn node_raises_itself_impl(n: *mut c_void) -> Result<bool, SiftError> {
    match node_tag(n)? {
        TAG_COERCE_TO_DOMAIN | TAG_JSON_EXPR | TAG_JSON_CTOR_EXPR | TAG_XML_EXPR
        | TAG_TABLE_FUNC | TAG_NEXT_VALUE_EXPR => Ok(true),
        TAG_COERCE_VIA_IO => cast_raises_impl(n),
        CALL_RAISES_TAG_ARRAY_EXPR => Ok(fields::array_expr(ptr_u64(n))[0] != 0),
        TAG_SUBSCRIPTING_REF => {
            let sw = fields::subscript(ptr_u64(n));
            Ok(sw[0] != 0 || (leaf::subscript_handler(sw[1])? as u32) >= FIRST_NORMAL_OID)
        }
        TAG_JSON_IS_PRED => {
            let ex = fields::json_predicate(ptr_u64(n))[0] as *mut core::ffi::c_void;
            let et = expr_type(ex)?;
            Ok((leaf::base_type(et)? as u32) == BYTEAOID)
        }
        _ => Ok(false),
    }
}

pub unsafe fn agg_node_raises_itself(n: *mut c_void) -> bool {
    ile_pg_entry!(true, { node_raises_itself_impl(n) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_volatile_call_quiet(src: *const c_char, args: *mut c_void) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `src` is a valid C string.
        Ok(args.is_null() && volatile_call_quiet_name(unsafe { cstr_or_empty(src) }))
    })
}

pub fn rte_raises_itself_impl(rte: *const c_void) -> Result<bool, SiftError> {
    let rw = fields::rte(ptr_u64(rte));
    if rw[0] != u64::from(RTE_RELATION) {
        return Ok(rw[0] == RTE_TABLEFUNC);
    }
    let fl = rw[2];
    let has_ts = (fl & 16) != 0;
    let inh = (fl & 4) != 0;
    let relkind = (fl >> 8) & 0xff;
    let relid = rw[1] as u32;
    if has_ts || relkind == RELKIND_FOREIGN_TABLE {
        return Ok(true);
    }
    if inh {
        let chs = native::children_ptr(u64::from(relid))?;
        let mut found = false;
        for i in 0..list_len(chs)? {
            let ch = crate::plan::host::client::list_oid(chs.cast(), i as i64);
            if leaf::relation_kind(ch)? == RELKIND_FOREIGN_TABLE {
                found = true;
                break;
            }
        }
        crate::plan::host::pg::free_list(chs)?;
        if found {
            return Ok(true);
        }
    }
    if relkind != u64::from(RELKIND_MATVIEW) {
        return Ok(false);
    }
    Ok(!native::populated_bool(0, u64::from(relid), 0)?)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_rte_raises_itself(rte: *const c_void) -> bool {
    ile_pg_entry!(true, { rte_raises_itself_impl(rte) })
}

pub use super::call_raises_ops::*;
use crate::abi::consts::RTE_FUNCTION;
use crate::abi::consts::{
    F_JSONB_BUILD_ARRAY_ANY, F_JSONB_BUILD_OBJECT_ANY, INT8ARRAYOID, TEXTARRAYOID, TIDOID,
    UNKNOWNOID,
};
