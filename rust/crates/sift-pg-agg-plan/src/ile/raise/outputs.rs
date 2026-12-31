//! Whether sorting, aggregates, casts and limits of a query may raise.

use super::{Found, Query};
use crate::hooks::{agg_fn_raises, sift_rs_agg_float8_widened_fn, sift_rs_agg_winfunc_always_safe};
use crate::ile::bounds::{int_const_in_impl, iso_date_cast_bounds_impl};
use crate::ile::key_rels::{Expr, raw};
use crate::ile::leaf;
use crate::plan::consts::{F_AVG_FLOAT4, F_AVG_FLOAT8, F_SUM_FLOAT8_OID as F_SUM_FLOAT8, F_SUM_NUMERIC};
use sift_abi::pg::{DATEOID, FIRST_NORMAL_OID, TEXTOID, VARHDRSZ};
use sift_agg_vexpr::agg_root::agg_json_value_type_safe as gives_json;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::exprs;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::Node;
use sift_pg_sys::pg as sys;

const BASE: u64 = b'b' as u64;
const RANGE: u64 = b'r' as u64;
const F_AVG_NUMERIC: u32 = 2103;
const F_JSON_AGG: u32 = 3175;
const F_JSON_AGG_STRICT: u32 = 6276;

type List<'a> = PgListRef<'a, Node>;

fn is_builtin_scalar(kind: u32) -> Found {
    let mut kind = leaf::base_type(kind)? as u32;
    if kind < FIRST_NORMAL_OID && leaf::type_kind(kind)? == RANGE {
        kind = leaf::range_subtype(kind)? as u32;
    }
    Ok(kind < FIRST_NORMAL_OID && leaf::type_kind(kind)? == BASE && native_ast::type_flags(kind)? & 1 == 0)
}
fn comparison_raises(kind: u32, clause: PgRef<'_, sys::SortGroupClause>) -> Found {
    Ok(clause.eqop() >= FIRST_NORMAL_OID || clause.sortop() >= FIRST_NORMAL_OID || !is_builtin_scalar(kind)?)
}
pub(in crate::ile) fn sort_raises(clauses: List<'_>, targets: List<'_>) -> Found {
    for clause in clauses.of::<sys::SortGroupClause>() {
        if comparison_raises(exprs::type_of(exprs::sorted_expr(clause, targets)?)?, clause)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn set_operation_raises(node: Expr<'_>) -> Found {
    let Some(set) = node.and_then(PgRef::cast::<sys::SetOperationStmt>) else { return Ok(false) };
    for (kind, clause) in set.col_types().iter().zip(set.group_clauses().of::<sys::SortGroupClause>()) {
        if comparison_raises(kind, clause)? {
            return Ok(true);
        }
    }
    Ok(set_operation_raises(set.larg())? || set_operation_raises(set.rarg())?)
}
pub(in crate::ile) fn frame_raises(options: i32, ends: [Expr<'_>; 2]) -> Found {
    let is_range = options & sys::FRAMEOPTION_RANGE != 0;
    for end in ends.into_iter().flatten() {
        if is_range || !int_const_in_impl(raw(Some(end)), 0, i64::MAX, false)? {
            return Ok(true);
        }
    }
    Ok(false)
}
/// Whether the grouping, sorting, windows or set operations of the query may raise.
pub(in crate::ile) fn sorts_raise(query: Query<'_>) -> Found {
    let targets = query.target_list();
    for window in query.window_clause().of::<sys::WindowClause>() {
        if frame_raises(window.frame_options(), [window.start_offset(), window.end_offset()])?
            || sort_raises(window.partition_clause(), targets)?
            || sort_raises(window.order_clause(), targets)?
        {
            return Ok(true);
        }
    }
    Ok(sort_raises(query.group_clause(), targets)?
        || sort_raises(query.distinct_clause(), targets)?
        || sort_raises(query.sort_clause(), targets)?
        || set_operation_raises(query.set_operations())?)
}
pub(in crate::ile) fn limit_raises(limit: Expr<'_>) -> Found {
    Ok(limit.is_some() && !int_const_in_impl(raw(limit), 0, i64::MAX, true)?)
}
/// Whether the query is an aggregate over all of its rows.
pub(in crate::ile) fn gives_one_row(query: Query<'_>) -> bool {
    query.has_aggs()
        && query.group_clause().is_empty()
        && query.grouping_sets().is_empty()
        && query.having_qual().is_none()
        && !query.has_target_srfs()
        && query.set_operations().is_none()
        && !query.has_window_funcs()
        && query.limit_count().is_none()
        && query.limit_offset().is_none()
}

pub(super) fn cast_raises(cast: PgRef<'_, sys::CoerceViaIO>) -> Found {
    if cast.resulttype() == DATEOID && iso_date_cast_bounds_impl(raw(Some(cast.node())))?.is_some() {
        return Ok(false);
    }
    Ok(cast.resulttype() != TEXTOID || !is_builtin_scalar(exprs::type_of(cast.arg())?)?)
}

fn is_normal(call: PgRef<'_, sys::Aggref>) -> bool {
    call.aggkind() == sys::AGGKIND_NORMAL
}
/// Whether the aggregate raises for no value of its arguments; for a count and a few others this needs no lookup.
pub(super) fn is_quiet_aggregate(call: PgRef<'_, sys::Aggref>) -> bool {
    call.aggdistinct().is_empty()
        && call.aggorder().is_empty()
        && is_normal(call)
        && !call.aggvariadic()
        && (call.aggstar() || matches!(call.aggfnoid(), 2147 | 2803 | 1841 | 1840))
}
/// Whether an aggregate may raise by itself; `only_adds` leaves out its final function.
pub(in crate::ile) fn aggregate_raises(call: PgRef<'_, sys::Aggref>, only_adds: bool) -> Found {
    let (function, args) = (call.aggfnoid(), call.args());
    let is_numeric = matches!(function, F_SUM_NUMERIC | F_AVG_NUMERIC);
    if (!is_normal(call) && (!call.aggdirectargs().is_empty() || (only_adds && is_numeric)))
        || sort_raises(call.aggorder(), args)?
        || sort_raises(call.aggdistinct(), args)?
    {
        return Ok(true);
    }
    let first = args.get(0).and_then(PgRef::cast::<sys::TargetEntry>);
    let arg = first.filter(|_| args.len() == 1).and_then(PgRef::<sys::TargetEntry>::expr);
    Ok(match function {
        F_AVG_FLOAT4 => false,
        F_AVG_FLOAT8 | F_SUM_FLOAT8
            if arg
                .and_then(PgRef::cast::<sys::FuncExpr>)
                .is_some_and(|cast| sift_rs_agg_float8_widened_fn(cast.funcid())) =>
        {
            false
        }
        F_SUM_NUMERIC | F_AVG_NUMERIC => {
            !only_adds && arg.and_then(PgRef::cast::<sys::Var>).is_none_or(|column| column.vartypmod() < VARHDRSZ)
        }
        F_JSON_AGG | F_JSON_AGG_STRICT if !call.aggvariadic() && !call.aggstar() && !args.is_empty() => {
            let mut rest = args.of::<sys::TargetEntry>().skip(1);
            first.is_none_or(PgRef::<sys::TargetEntry>::resjunk)
                || !rest.all(PgRef::<sys::TargetEntry>::resjunk)
                || !gives_json(exprs::type_of(first.and_then(PgRef::<sys::TargetEntry>::expr))?, false)
        }
        _ => agg_fn_raises(function),
    })
}
pub(super) fn window_function_raises(call: PgRef<'_, sys::WindowFunc>) -> Found {
    let (function, args) = (call.winfnoid(), call.args());
    if matches!(function, F_JSON_AGG | F_JSON_AGG_STRICT) && !call.winstar() && args.len() == 1 {
        return Ok(!gives_json(exprs::type_of(args.get(0))?, false));
    }
    Ok(!sift_rs_agg_winfunc_always_safe(function) && agg_fn_raises(function))
}
