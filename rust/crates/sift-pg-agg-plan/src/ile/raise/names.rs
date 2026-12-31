//! Whether a built-in function raises for the arguments of a call.

use super::calls::Call;
use super::{Found, support};
use crate::abi::consts::{F_JSONB_BUILD_ARRAY_ANY, F_JSONB_BUILD_OBJECT_ANY, F_TIMESTAMPTZ_DATE, UNKNOWNOID};
use crate::ile::bounds::{
    date_op_safe_impl, extract_date_range_impl, int_const_in_impl, int_op_overflows_impl, interval_day_bounds_impl,
    series_raises_impl, time_in_range_impl, ts_arg_safe_in_quals_impl,
};
use crate::ile::key_rels::{Expr, raw};
use crate::ile::{jsonb, leaf, native};
use core::ptr;
use sift_abi::pg::{BOOLOID, INT2OID, INT4OID, INT8OID, INTERVALOID, JSONBOID, TEXTOID, USECS_PER_DAY, VARCHAROID};
use sift_abi::{PgList, PgNode};
use sift_agg_vexpr::agg_root::{agg_json_value_type_safe as gives_json, is_raising_builtin_name};
use sift_host::SiftError;
use sift_pg_base::abi::consts::F_TIMESTAMP_DATE;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::exprs;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{self as sys, RTEKind};
use std::ffi::CString;

const F_GENERATE_SERIES_TS: u32 = 938;
const F_GENERATE_SERIES_TSTZ: u32 = 939;
const F_JSONB_BUILD_ARRAY: u32 = 3272;
const F_JSONB_BUILD_OBJECT: u32 = 3274;
/// The days of the years before Christ that a timestamp can have, whose truncation may leave its range.
const MARGIN_US: i64 = 366_002 * USECS_PER_DAY;
const MAX_SHIFT_DAYS: i64 = 200_000;

/// Units of a timestamp from the shortest; each is followed by its plural.
const TIME_UNITS: [&str; 26] = [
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
const MINUTE: usize = 6;
const MONTH: usize = 14;
const DECADE: usize = 20;
const PARTS: [&str; 6] = ["epoch", "dow", "isodow", "doy", "isoyear", "julian"];
const ZONE_PARTS: [&str; 3] = ["timezone", "timezone_hour", "timezone_minute"];

type List<'a> = PgListRef<'a, Node>;

/// What is known about the values of columns where a call runs.
#[derive(Clone, Copy, Debug)]
pub(super) struct Scope<'a> {
    pub quals: Expr<'a>,
    pub entries: List<'a>,
    pub queries: List<'a>,
    pub ignore_bc_trunc: bool,
}

fn raw_list(list: List<'_>) -> *mut PgList {
    list.as_ptr().cast()
}
fn raw_items(list: List<'_>) -> *mut PgNode {
    list.as_ptr().cast()
}
fn item<'a>(list: List<'a>, at: usize) -> Expr<'a> {
    list.get(at)
}
fn constant(expr: Expr<'_>) -> Option<PgRef<'_, sys::Const>> {
    expr?.cast()
}

fn is_safe_divisor(name: &str, args: List<'_>) -> bool {
    name.starts_with("int")
        && (name.contains("div") || name.contains("mod"))
        && args.len() == 2
        && exprs::integer(item(args, 1)).is_some_and(|divisor| !matches!(divisor, 0 | -1))
}

fn json_path_raises(args: List<'_>) -> Found {
    let (path, vars, silent) = (item(args, 1), item(args, 2), item(args, 3));
    let is_object = match vars {
        Some(node) => match constant(vars) {
            Some(vars) => vars.constisnull() || leaf::json_flags(raw(Some(node)))? & 1 != 0,
            None => false,
        },
        None => true,
    };
    if !is_object {
        return Ok(true);
    }
    if constant(silent).and_then(PgRef::<sys::Const>::value).is_some_and(|silent| silent != 0) {
        return Ok(false);
    }
    match constant(path).filter(|path| !path.constisnull()) {
        Some(_) => jsonb::jsp_raises_const(raw(path)),
        None => Ok(true),
    }
}

/// A constant of type text: `None` for another expression, `Some(None)` for NULL.
fn text_arg(args: List<'_>, at: usize) -> Result<Option<Option<String>>, SiftError> {
    let Some(arg) = constant(item(args, at)) else { return Ok(None) };
    if arg.constisnull() {
        return Ok(Some(None));
    }
    Ok(exprs::text(arg)?.map(Some))
}
fn setting(kind: u64, text: String) -> Found {
    let text = CString::new(text).map_err(|_| SiftError::invariant("a text has no zero byte"))?;
    native::setting_bool(kind, text.as_ptr().addr() as u64, ptr::null_mut(), ptr::null_mut())
}
fn setting_raises(args: List<'_>) -> Found {
    match text_arg(args, 0)? {
        Some(Some(name)) => Ok(!setting(0, name)?),
        _ => Ok(true),
    }
}

fn build_object_raises(args: List<'_>, binary: bool) -> Found {
    for (at, arg) in args.iter().enumerate() {
        let kind = leaf::base_type(exprs::type_of(arg)?)? as u32;
        let raises = if at % 2 == 0 {
            constant(arg).is_none_or(PgRef::<sys::Const>::constisnull)
                || !matches!(kind, TEXTOID | VARCHAROID | UNKNOWNOID | INT2OID | INT4OID | INT8OID | BOOLOID)
        } else {
            !gives_json(kind, binary)
        };
        if raises {
            return Ok(true);
        }
    }
    Ok(args.len() % 2 != 0)
}
fn build_array_raises(args: List<'_>, binary: bool) -> Found {
    for arg in args.iter() {
        if if binary { jsonb_item_raises(arg)? } else { !gives_json(exprs::type_of(arg)?, false) } {
            return Ok(true);
        }
    }
    Ok(false)
}
fn jsonb_item_raises(expr: Expr<'_>) -> Found {
    let kind = exprs::type_of(expr)?;
    let Some(node) = expr.filter(|_| kind == JSONBOID) else { return Ok(!gives_json(kind, true)) };
    if let Some(value) = node.cast::<sys::Const>() {
        return Ok(!value.constisnull() && leaf::json_flags(raw(expr))? & 2 == 0);
    }
    if let Some(case) = node.cast::<sys::CaseExpr>() {
        for when in case.args().of::<sys::CaseWhen>() {
            if jsonb_item_raises(when.result())? {
                return Ok(true);
            }
        }
        return jsonb_item_raises(case.defresult());
    }
    match node.cast::<sys::FuncExpr>().map(|call| (call.funcid(), call)) {
        Some((F_JSONB_BUILD_OBJECT | F_JSONB_BUILD_ARRAY, _)) => Ok(false),
        Some((F_JSONB_BUILD_OBJECT_ANY | F_JSONB_BUILD_ARRAY_ANY, call)) if !call.funcvariadic() => {
            build_array_raises(call.args(), true)
        }
        _ => Ok(true),
    }
}

impl<'a> Scope<'a> {
    pub(super) fn call_raises(&self, name: &str, source: &str, call: &Call<'a>) -> Found {
        Ok((!support::is_constant_match(source, call.args, call.input_collation)?
            && (support::is_user_range(call.result)?
                || self.name_raises(name, call.args)?
                || (name != source && self.name_raises(source, call.args)?)))
            || support::compares_user_type(call.args)?)
    }

    fn name_raises(&self, name: &str, args: List<'a>) -> Found {
        if name.starts_with("pg_advisory_") || name.starts_with("pg_try_advisory_") {
            return Ok(true);
        }
        if let Some(rest) = name.strip_prefix("jsonb_path_") {
            return Ok(!name.contains("_opr") && (rest.starts_with("match") || json_path_raises(args)?));
        }
        let (quals, entries, queries) = (raw(self.quals), raw_list(self.entries), raw_list(self.queries));
        if name == "numeric_int4" && extract_date_range_impl(raw_items(args), quals, entries)?.is_some() {
            return Ok(false);
        }
        if is_raising_builtin_name(name) {
            return Ok(!is_safe_divisor(name, args)
                && !date_op_safe_impl(name, raw_items(args), quals, entries, queries, self.ignore_bc_trunc)?
                && !self.is_safe_shift(name, args)?);
        }
        if int_op_overflows_impl(name, raw_items(args), quals, entries)? {
            return Ok(true);
        }
        match name {
            "numeric" => Ok(args.len() == 2),
            "substring" => Ok(args.len() == 3),
            "split_part" => Ok(args.len() != 3
                || constant(item(args, 2)).is_none_or(|field| field.value().is_some_and(|field| field as i32 == 0))),
            "generate_series" => series_raises_impl(raw_items(args)),
            "current_setting" => setting_raises(args),
            "jsonb_build_object" | "json_build_object" => build_object_raises(args, name == "jsonb_build_object"),
            "jsonb_build_array" | "json_build_array" => build_array_raises(args, name == "jsonb_build_array"),
            "timestamp_trunc" | "timestamptz_trunc" | "timestamptz_trunc_zone" => self.trunc_raises(name, args),
            "timestamp_part" | "timestamptz_part" => self.part_raises(name, args),
            "interval_trunc" | "interval_part" | "time_part" | "timetz_part" => Ok(true),
            "text_substr" | "bytea_substr" => {
                let length = args.len().checked_sub(1).and_then(|last| item(args, last));
                Ok(!int_const_in_impl(raw(length), 0, i64::from(i32::MAX), true)?)
            }
            _ => Ok(false),
        }
    }

    fn part_raises(&self, name: &str, args: List<'a>) -> Found {
        let Some(unit) = text_arg(args, 0)?.filter(|_| args.len() == 2) else { return Ok(true) };
        let Some(unit) = unit.map(|unit| unit.to_ascii_lowercase()) else { return Ok(false) };
        let is_known = |names: &[&str]| names.contains(&unit.as_str());
        Ok(!is_known(&TIME_UNITS) && !is_known(&PARTS) && !(name == "timestamptz_part" && is_known(&ZONE_PARTS)))
    }

    fn trunc_raises(&self, name: &str, args: List<'a>) -> Found {
        let Some(unit) = text_arg(args, 0)?.filter(|_| (2..=3).contains(&args.len())) else { return Ok(true) };
        let Some(unit) = unit.map(|unit| unit.to_ascii_lowercase()) else { return Ok(false) };
        let Some(unit) = TIME_UNITS.iter().position(|&known| known == unit) else { return Ok(true) };
        if args.len() == 3 {
            let Some(zone) = text_arg(args, 2)? else { return Ok(true) };
            let Some(zone) = zone else { return Ok(false) };
            if !setting(1, zone)? {
                return Ok(true);
            }
        }
        let (quals, entries, queries) = (raw(self.quals), raw_list(self.entries), raw_list(self.queries));
        let time = item(args, 1);
        if self.ignore_bc_trunc
            || unit < if name == "timestamp_trunc" { MONTH } else { MINUTE }
            || ts_arg_safe_in_quals_impl(raw(time), quals, entries, queries, false)?
        {
            return Ok(false);
        }
        let limits = native::time_limits_raw()?;
        let (min, end) = (limits[4] as i64, limits[5] as i64);
        let of_date = time.and_then(exprs::unrelabeled).and_then(PgRef::cast::<sys::FuncExpr>).is_some_and(|cast| {
            cast.args().len() == 1 && matches!(cast.funcid(), F_TIMESTAMP_DATE | F_TIMESTAMPTZ_DATE)
        });
        let from = if of_date && unit < DECADE { min } else { min + MARGIN_US };
        Ok(!time_in_range_impl(raw(time), from, end - 1, true, quals, entries)?)
    }

    /// Whether a date moved by an interval stays a date.
    fn is_safe_shift(&self, name: &str, args: List<'a>) -> Found {
        let (time, interval) = match name {
            "date_pl_interval"
            | "date_mi_interval"
            | "timestamp_pl_interval"
            | "timestamp_mi_interval"
            | "timestamptz_pl_interval"
            | "timestamptz_mi_interval" => (0, 1),
            "interval_pl_date" | "interval_pl_timestamp" | "interval_pl_timestamptz" => (1, 0),
            _ => return Ok(false),
        };
        if args.len() != 2 || !self.is_short(item(args, interval))? {
            return Ok(false);
        }
        let (quals, entries, queries) = (raw(self.quals), raw_list(self.entries), raw_list(self.queries));
        let time = item(args, time);
        Ok(self.is_safe_series(time)? || ts_arg_safe_in_quals_impl(raw(time), quals, entries, queries, true)?)
    }
    fn is_short(&self, interval: Expr<'a>) -> Found {
        let days = interval_day_bounds_impl(raw(interval), raw_list(self.entries), raw_list(self.queries))?;
        Ok(days.is_some_and(|(low, high)| low >= -MAX_SHIFT_DAYS && high <= MAX_SHIFT_DAYS))
    }

    /// Whether the column is that of a series whose ends are far from the ends of time.
    fn is_safe_series(&self, time: Expr<'a>) -> Found {
        let Some(var) = time.and_then(exprs::unrelabeled).and_then(PgRef::cast::<sys::Var>) else { return Ok(false) };
        let at = usize::try_from(var.varno() - 1).ok().filter(|_| var.varlevelsup() == 0 && var.varattno() == 1);
        let entry = at.and_then(|at| item(self.entries, at)).and_then(PgRef::cast::<sys::RangeTblEntry>);
        let functions = entry.filter(|entry| entry.rtekind() == RTEKind::RTE_FUNCTION).map(|entry| entry.functions());
        let function = functions.filter(|list| list.len() == 1).and_then(|list| item(list, 0)?.cast());
        let call = function.and_then(PgRef::<sys::RangeTblFunction>::funcexpr).and_then(PgRef::cast::<sys::FuncExpr>);
        let Some(call) = call.filter(|call| {
            matches!(call.funcid(), F_GENERATE_SERIES_TS | F_GENERATE_SERIES_TSTZ) && call.args().len() == 3
        }) else {
            return Ok(false);
        };
        let step = item(call.args(), 2);
        if constant(step).is_none_or(|step| step.constisnull() || step.consttype() != INTERVALOID) {
            return Ok(false);
        }
        let parts = native::literal_raw(raw(step), 2, 0)?;
        if parts[0] != 0 || parts[1..4] == [0; 3] || !self.is_short(step)? {
            return Ok(false);
        }
        let limits = native::time_limits_raw()?;
        let (low, high) = (limits[4] as i64 + MARGIN_US, limits[5] as i64 - 1 - MARGIN_US);
        let in_range = |end| {
            time_in_range_impl(raw(item(call.args(), end)), low, high, false, ptr::null_mut(), raw_list(self.entries))
        };
        Ok(in_range(0)? && in_range(1)?)
    }
}
