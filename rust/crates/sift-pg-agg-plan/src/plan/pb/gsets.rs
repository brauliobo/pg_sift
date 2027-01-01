use super::backend;
use super::backend::cte_gsets::gsets as group;
use super::backend::query;
use super::rules_cte::const_keys_as_written_rs;
use super::{
    PB_TAG_AGGREF as TAG_AGGREF, PB_TAG_LIST as TAG_LIST, PB_TAG_NULLIF as TAG_NULLIF, PB_TAG_QUERY as TAG_QUERY,
    PB_TAG_RELABEL as TAG_RELABEL, PB_TAG_SUBPLAN as TAG_SUBPLAN, list_first, list_len, list_nth, node_tag,
    pg_check_interrupts, pg_expr_mut, pg_expr_walk, pg_list_make3,
};
use crate::plan::consts::EXPR_SUBLINK_WORD as EXPR_SUBLINK;
use crate::plan::consts::{
    AGGKIND_NORMAL, CMD_SELECT, F_FLOAT8_INT2, F_FLOAT8_INT4, F_FLOAT8_INT8, F_FLOAT8MUL, F_INT2EQ_WORD as F_INT2EQ,
    F_INT4_INT2, F_INT4EQ_WORD as F_INT4EQ, F_INT8_INT2, F_INT8_INT4, F_INT8EQ_WORD as F_INT8EQ, F_NUMERIC_INT2,
    F_NUMERIC_INT4, F_NUMERIC_INT8, PARAM_EXTERN_WORD as PARAM_EXTERN,
};
use crate::plan::consts::{TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR, TAG_PARAM, TAG_SUBLINK, TAG_VAR, TAG_WINDOWFUNC};
use crate::plan::host::pg;
use crate::plan::pb::core::group_exprs_of_rs;
use crate::plan::pb::leaf::is_widening_int_cast;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPTZOID, VARHDRSZ};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as sys;
use sift_planner::{
    ArithBound, advice_trunc_unit, agg_members_again, arith_add_sub, arith_const_bound, arith_div, arith_mul,
    int_width_max_abs,
};

type NodeOpt<'a> = Option<PgRef<'a, PgNode>>;
type RootOpt<'a> = Option<PgRef<'a, sys::PlannerInfo>>;
type RelOpt<'a> = Option<PgRef<'a, sys::RelOptInfo>>;

fn ptr_of<T>(r: Option<PgRef<'_, T>>) -> *mut T {
    r.map_or(ptr::null_mut(), PgRef::as_ptr)
}

const F_INT24EQ: u64 = 158;
const F_INT42EQ: u64 = 159;
const F_INT84EQ: u64 = 474;
const F_INT48EQ: u64 = 852;
const F_INT28EQ: u64 = 1850;
const F_INT82EQ: u64 = 1856;
pub use sift_pg_agg_exec::shared::plan::pb_gsets::F_FLOAT8EQ;
const F_NUMERIC_EQ: u64 = 1718;
const F_FLOAT8UM: u64 = 220;
const F_NUMERIC_UMINUS: u64 = 1771;
const F_FLOAT8PL: u64 = 218;
const F_FLOAT8MI: u64 = 219;
const F_FLOAT8DIV: u64 = 217;
const F_NUMERIC_ADD: u64 = 1724;
const F_NUMERIC_SUB: u64 = 1725;
const F_NUMERIC_MUL: u64 = 1726;
const F_NUMERIC_DIV: u64 = 1727;
use crate::plan::consts::F_SUM_NUMERIC_WORD as F_SUM_NUMERIC;

fn having_disallowed_walk(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    let Some(n) = n else {
        return Ok(false);
    };
    pg_check_interrupts()?;
    let np = n.as_ptr();
    let tag = node_tag(np);
    if tag == TAG_LIST && list_len(np) > 0 && node_tag(list_first(np)) == TAG_CONST {
        return Ok(false);
    }
    if matches!(tag, TAG_SUBLINK | TAG_SUBPLAN | TAG_WINDOWFUNC) {
        return Ok(true);
    }
    pg_expr_walk(np, &mut |child| {
        // SAFETY: `child` is null or a live PG node passed by `pg_expr_walk`.
        having_disallowed_walk(unsafe { PgRef::from_raw(child) })
    })
}
pub(super) fn gset_having_safe_rs(q: Option<PgRef<'_, sys::Query>>) -> Result<bool, SiftError> {
    let Some(hq) = q.and_then(|q| q.having_qual()) else {
        return Ok(true);
    };
    // SAFETY: `hq` is a live `Node` from `Query::havingQual`.
    let hq_node = unsafe { PgRef::from_raw(hq.as_ptr().cast()) };
    Ok(!(pg::ast_volatile(hq.as_ptr().cast())? != 0)
        && !(pg::ast_returns_set(hq.as_ptr().cast())? != 0)
        && !having_disallowed_walk(hq_node)?)
}
fn unwrap_relabel<'a>(mut n: NodeOpt<'a>) -> NodeOpt<'a> {
    while let Some(cur) = n
        && node_tag(cur.as_ptr()) == TAG_RELABEL
    {
        // SAFETY: `relabel_arg` returns null or the live child `Node`.
        n = unsafe { PgRef::from_raw(query::node_fields::relabel_arg(cur.as_ptr())) };
    }
    n
}
fn const_finite_bound(n: NodeOpt<'_>) -> Result<Option<(ArithBound, f64)>, SiftError> {
    let Some(n) = unwrap_relabel(n) else {
        return Ok(None);
    };
    let np = n.as_ptr();
    let tag = node_tag(np);
    if tag == TAG_CONST {
        let ci = query::const_info(np);
        if ci.is_null != 0 {
            return Ok(None);
        }
        let v = match ci.typid as u32 {
            INT2OID | INT4OID | INT8OID => ci.integer as f64,
            FLOAT4OID | FLOAT8OID => ci.float,
            NUMERICOID => {
                let (finite, number) = backend::run::constant_double(np)?;
                if !finite {
                    return Ok(None);
                }
                number
            }
            _ => return Ok(None),
        };
        return Ok(arith_const_bound(v).map(|b| (b, v)));
    }
    if tag == TAG_FUNCEXPR {
        let fi = query::tail::op_func_info(np);
        if list_len(fi.args) == 1 && is_widening_int_cast(fi.function, true) {
            // SAFETY: `list_first` returns null or a live PG node.
            return const_finite_bound(unsafe { PgRef::from_raw(list_first(fi.args)) });
        }
    }
    Ok(None)
}
fn nullif_zero_arg<'a>(n: NodeOpt<'a>, int_mode: bool, want_type: u32) -> Result<NodeOpt<'a>, SiftError> {
    let oi = query::tail::op_func_info(ptr_of(n));
    if list_len(oi.args) != 2 {
        return Ok(None);
    }
    let f = pg::operator_info(oi.op_or_result_type)?.function;
    let fn_ok = if int_mode {
        matches!(
            f,
            F_INT2EQ | F_INT4EQ | F_INT8EQ | F_INT24EQ | F_INT42EQ | F_INT84EQ | F_INT48EQ | F_INT28EQ | F_INT82EQ
        )
    } else {
        f == if want_type == FLOAT8OID { F_FLOAT8EQ } else { F_NUMERIC_EQ }
    };
    if !fn_ok {
        return Ok(None);
    }
    // SAFETY: `oi.args` has 2 live elements.
    let arg1 = unsafe { PgRef::from_raw(list_nth(oi.args, 1)) };
    match const_finite_bound(arg1)? {
        // SAFETY: `oi.args` has 2 live elements.
        Some((_, v)) if v == 0.0 => Ok(unsafe { PgRef::from_raw(list_first(oi.args)) }),
        _ => Ok(None),
    }
}
fn bounded_int_expr(q: NodeOpt<'_>, n: NodeOpt<'_>) -> Result<Option<ArithBound>, SiftError> {
    let Some(n) = unwrap_relabel(n) else {
        return Ok(None);
    };
    let np = n.as_ptr();
    let et = pg::expression_info(np)?.ty;
    let typid = et as u32;
    let bits: u8 = match typid {
        INT2OID => 16,
        INT4OID => 32,
        INT8OID => 64,
        _ => return Ok(None),
    };
    if let Some((b, _)) = const_finite_bound(Some(n))? {
        return Ok(Some(b));
    }
    let tag = node_tag(np);
    if tag == TAG_VAR || tag == TAG_AGGREF {
        if tag == TAG_AGGREF {
            let ai = query::tail::aggref_info(np);
            if ai.levelsup != 0 {
                return Ok(None);
            }
            // SAFETY: `pg_list_make3` returns a live PG list.
            let triple = unsafe { PgRef::from_raw(pg_list_make3(ai.direct_args, ai.args, ai.filter)?) };
            if group::can_raise(q, Some(n), triple)? {
                return Ok(None);
            }
        }
        return Ok(Some(ArithBound { max_abs: int_width_max_abs(bits), min_nz: 1.0, nonzero: false }));
    }
    if tag == TAG_NULLIF {
        if let Some(arg) = nullif_zero_arg(Some(n), true, typid)?
            && let Some(mut b) = bounded_int_expr(q, Some(arg))?
        {
            b.nonzero = true;
            return Ok(Some(b));
        }
        return Ok(None);
    }
    if tag == TAG_FUNCEXPR {
        let fi = query::tail::op_func_info(np);
        if list_len(fi.args) == 1 && matches!(fi.function, F_INT4_INT2 | F_INT8_INT2 | F_INT8_INT4) {
            // SAFETY: `fi.args` has 1 live element.
            return bounded_int_expr(q, unsafe { PgRef::from_raw(list_first(fi.args)) });
        }
    }
    Ok(None)
}
fn bounded_real_expr(q: NodeOpt<'_>, n: NodeOpt<'_>, want_type: u32) -> Result<Option<ArithBound>, SiftError> {
    let Some(n) = unwrap_relabel(n) else {
        return Ok(None);
    };
    let np = n.as_ptr();
    let is_f8 = want_type == FLOAT8OID;
    let et = pg::expression_info(np)?.ty;
    if (et as u32) != want_type {
        return Ok(None);
    }
    if let Some((b, _)) = const_finite_bound(Some(n))? {
        return Ok(Some(b));
    }
    let tag = node_tag(np);
    if tag == TAG_FUNCEXPR {
        let fi = query::tail::op_func_info(np);
        let ok_cast = if is_f8 {
            matches!(fi.function, F_FLOAT8_INT2 | F_FLOAT8_INT4 | F_FLOAT8_INT8)
        } else {
            matches!(fi.function, F_NUMERIC_INT2 | F_NUMERIC_INT4 | F_NUMERIC_INT8)
        };
        if list_len(fi.args) == 1 && ok_cast {
            // SAFETY: `fi.args` has 1 live element.
            return bounded_int_expr(q, unsafe { PgRef::from_raw(list_first(fi.args)) });
        }
        return Ok(None);
    }
    if tag == TAG_NULLIF {
        if let Some(arg) = nullif_zero_arg(Some(n), false, want_type)?
            && let Some(mut b) = bounded_real_expr(q, Some(arg), want_type)?
        {
            b.nonzero = true;
            return Ok(Some(b));
        }
        return Ok(None);
    }
    if tag == TAG_OPEXPR {
        let oi = query::tail::op_func_info(np);
        let fn_oid = if oi.function != 0 { oi.function } else { pg::operator_info(oi.op_or_result_type)?.function };
        let um = if is_f8 { F_FLOAT8UM } else { F_NUMERIC_UMINUS };
        if fn_oid == um && list_len(oi.args) == 1 {
            // SAFETY: `oi.args` has 1 live element.
            return bounded_real_expr(q, unsafe { PgRef::from_raw(list_first(oi.args)) }, want_type);
        }
        if list_len(oi.args) != 2 {
            return Ok(None);
        }
        // SAFETY: `oi.args` has 2 live elements.
        let (a_arg, b_arg) = unsafe { (PgRef::from_raw(list_first(oi.args)), PgRef::from_raw(list_nth(oi.args, 1))) };
        let Some(a) = bounded_real_expr(q, a_arg, want_type)? else {
            return Ok(None);
        };
        let Some(b) = bounded_real_expr(q, b_arg, want_type)? else {
            return Ok(None);
        };
        let (add_f, sub_f, mul_f, div_f) = if is_f8 {
            (F_FLOAT8PL, F_FLOAT8MI, F_FLOAT8MUL, F_FLOAT8DIV)
        } else {
            (F_NUMERIC_ADD, F_NUMERIC_SUB, F_NUMERIC_MUL, F_NUMERIC_DIV)
        };
        let op = if fn_oid == add_f || fn_oid == sub_f {
            0
        } else if fn_oid == mul_f {
            1
        } else if fn_oid == div_f {
            2
        } else {
            return Ok(None);
        };
        return Ok(match op {
            0 => arith_add_sub(a, b),
            1 => arith_mul(a, b, is_f8),
            _ => arith_div(a, b, is_f8),
        });
    }
    Ok(None)
}
pub(super) fn strip_bounded_arith_mut<'a>(n: NodeOpt<'a>, q: NodeOpt<'a>) -> Result<NodeOpt<'a>, SiftError> {
    let Some(n) = n else {
        return Ok(None);
    };
    pg_check_interrupts()?;
    let np = n.as_ptr();
    if node_tag(np) == TAG_OPEXPR {
        let et = pg::expression_info(np)?.ty;
        let ty = et as u32;
        if (ty == FLOAT8OID || ty == NUMERICOID) && bounded_real_expr(q, Some(n), ty)?.is_some() {
            // SAFETY: `null_const` returns a live `Const` node.
            return Ok(unsafe { PgRef::from_raw(crate::plan::host::pg::null_const(ty as u64, -1, 0)?) });
        }
    }
    let out = pg_expr_mut(np, &mut |child| {
        // SAFETY: `child` is null or a live PG node passed by `pg_expr_mut`.
        Ok(ptr_of(strip_bounded_arith_mut(unsafe { PgRef::from_raw(child) }, q)?))
    })?;
    // SAFETY: `out` is null or a live mutated PG node.
    Ok(unsafe { PgRef::from_raw(out) })
}
pub(super) fn index_advice_rs(base: NodeOpt<'_>, sp: &CSiftAggSpec) -> Result<Option<String>, SiftError> {
    unsafe {
        if !sp.ext.is_null() {
            return Ok(None);
        }
        let rmeta = crate::plan::host::inspect::index_relation(ptr_of(base));
        let base_oid = rmeta.oid;
        let is_index = rmeta.has_index;
        let heapoid = if is_index { rmeta.index_relid } else { base_oid };
        let ctx = group::deparse_context(heapoid as u64)?;
        let nkeys = sp.keys.count();
        let naggs = sp.calls.count();
        let fact_quals = PgRef::from_raw(sp.fact_quals.cast());
        let mut keys = String::new();
        let mut measures = String::new();
        let push_item = |buf: &mut String, item: &str| {
            if !buf.is_empty() {
                buf.push_str(", ");
            }
            buf.push_str(item);
        };
        for i in 0..nkeys {
            let col = sp.keys[i as usize];
            if col.derive > 0 || col.jleaf > 0 {
                return Ok(None);
            }
            let (Some(name), ty) = group::advice_column(base, col.attno as i64)? else {
                return Ok(None);
            };
            let qname_p = pg::quote_name(name.as_ptr())?.cast::<core::ffi::c_char>();
            let mut src = super::cstr_opt(qname_p).unwrap_or("").to_string();
            let bin = (0..sp.nbins.max(0) as usize).map(|b| sp.bin[b]).find(|b| b.key == i);
            if let Some(b) = bin {
                if b.date_source {
                    src.push_str("::timestamp");
                } else if ty as u32 == TIMESTAMPTZOID {
                    src.push_str(" AT TIME ZONE 'Etc/UTC'");
                }
                if b.origin == 0
                    && b.status == 0
                    && let Some(unit) = advice_trunc_unit(b.stride_us)
                {
                    push_item(&mut keys, &format!("date_trunc('{unit}', {src})"));
                } else {
                    return Ok(None);
                }
            } else {
                push_item(&mut keys, &src);
            }
        }
        for &agg in &sp.calls[..naggs.max(0) as usize] {
            let (fn_name, is_star, is_dist) = match agg.kind {
                0 => ("count", true, false),
                1 => ("count", false, false),
                6 => ("count", false, true),
                2 => ("sum", false, false),
                3 => ("avg", false, false),
                4 => ("min", false, false),
                5 => ("max", false, false),
                _ => return Ok(None),
            };
            if agg.arg.derive > 0 || agg.arg.jleaf > 0 {
                return Ok(None);
            }
            let col_str = if is_star {
                "*".to_string()
            } else {
                let (Some(name), _) = group::advice_column(base, agg.arg.attno as i64)? else {
                    return Ok(None);
                };
                let qcol_p = pg::quote_name(name.as_ptr())?.cast::<core::ffi::c_char>();
                super::cstr_opt(qcol_p).unwrap_or("").to_string()
            };
            let dist_pref = if is_dist { "DISTINCT " } else { "" };
            push_item(&mut measures, &format!("{fn_name}({dist_pref}{col_str})"));
            if agg.fclause > 0 {
                let fqual = PgRef::from_raw(list_nth(sp.filter.cast_const().cast(), agg.fclause - 1));
                let (Some(filter), _) = group::deparse_quals(base, fqual, ctx, 1, true)? else {
                    return Ok(None);
                };
                let flt = super::cstr_opt(filter.as_ptr().cast()).unwrap_or("");
                measures.push_str(&format!(" FILTER (WHERE {flt})"));
            }
            if keys.is_empty() && !is_star {
                push_item(&mut keys, &col_str);
            }
        }
        let mut where_clause = String::new();
        if fact_quals.is_some() {
            let (Some(predicate), column) = group::deparse_quals(base, fact_quals, ctx, u64::from(heapoid), false)?
            else {
                return Ok(None);
            };
            let pred = super::cstr_opt(predicate.as_ptr().cast()).unwrap_or("");
            where_clause = format!(" WHERE {pred}");
            if keys.is_empty()
                && let Some(column) = column
            {
                let qn = pg::quote_name(column.as_ptr())?.cast::<core::ffi::c_char>();
                push_item(&mut keys, super::cstr_opt(qn).unwrap_or(""));
            }
        }
        if keys.is_empty() {
            return Ok(None);
        }
        let qheap = {
            let qr = pg::qualified_name(heapoid as u64)?;
            super::cstr_opt(qr.cast()).unwrap_or("").to_string()
        };
        let meas_s = if naggs == 0 { "count(*)" } else { measures.as_str() };
        let qmeas = {
            let ql = pg::literal(meas_s.as_ptr().cast(), meas_s.len() as u64)?;
            super::cstr_opt(ql.cast()).unwrap_or("").to_string()
        };
        let opts = if is_index {
            let qr = pg::qualified_name(base_oid as u64)?;
            let qbase = super::cstr_opt(qr.cast()).unwrap_or("");
            let ql = pg::literal(qbase.as_ptr().cast(), qbase.len() as u64)?;
            format!(", base = {}", super::cstr_opt(ql.cast()).unwrap_or(""))
        } else {
            String::new()
        };
        Ok(Some(format!(
            "CREATE INDEX ON {qheap} USING sift_preagg ({keys}) WITH (measures = {qmeas}{opts}){where_clause}"
        )))
    }
}
pub(super) fn scope_index_advice_rs(p: NodeOpt<'_>, dim: RelOpt<'_>, fact: i16, member: i16) -> Result<(), SiftError> {
    group::scope_advice(p, dim, fact as i64, member as i64)
}
fn asked_walk(n: NodeOpt<'_>, asked: &mut i32) -> Result<bool, SiftError> {
    let Some(n) = n else {
        return Ok(false);
    };
    let np = n.as_ptr();
    let tag = node_tag(np);
    if tag == TAG_QUERY {
        return Ok(false);
    }
    if tag == TAG_LIST && list_len(np) > 0 && node_tag(list_first(np)) == TAG_CONST {
        return Ok(false);
    }
    if tag == TAG_SUBLINK {
        let mi = query::node_fields::sublink(np);
        if mi.kind != EXPR_SUBLINK || !crate::ile::safety::query_one_row_impl(mi.query)? {
            return Ok(true);
        }
        *asked += 1;
    }
    if tag == TAG_PARAM && query::node_fields::param_kind(np) == PARAM_EXTERN {
        *asked += 1;
    }
    pg_expr_walk(np, &mut |child| {
        // SAFETY: `child` is null or a live PG node passed by `pg_expr_walk`.
        asked_walk(unsafe { PgRef::from_raw(child) }, asked)
    })
}
fn same_for_every_row(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    let mut asked = 0;
    if asked_walk(n, &mut asked)? || asked <= 0 {
        return Ok(false);
    }
    let np = ptr_of(n);
    if (pg::ast_vars_at_level(np, 0)? != 0) || (pg::ast_aggs_at_level(np, 0)? != 0) || (pg::ast_volatile(np)? != 0) {
        return Ok(false);
    }
    Ok(!crate::ile::safety::node_may_raise_impl(np)?)
}
fn bounded_column(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    let np = ptr_of(n);
    if node_tag(np) != TAG_VAR {
        return Ok(false);
    }
    let et = pg::expression_info(np)?.ty;
    if (et as u32) != NUMERICOID {
        return Ok(false);
    }
    let tm = pg::expression_info(np)?.typmod;
    Ok(tm >= i64::from(VARHDRSZ))
}
fn bounded_numeric(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    let np = ptr_of(n);
    let tag = node_tag(np);
    if tag == TAG_FUNCEXPR {
        let fi = query::tail::op_func_info(np);
        return Ok(matches!(fi.function, F_NUMERIC_INT2 | F_NUMERIC_INT4 | F_NUMERIC_INT8));
    }
    if tag == TAG_SUBLINK {
        let mi = query::node_fields::sublink(np);
        if mi.kind == EXPR_SUBLINK {
            let ql = query::query_lists(mi.query);
            let ti = query::tail::tle_info(list_first(ql.targets.cast()));
            // SAFETY: `ti.expr` is null or a live PG node.
            return bounded_numeric(unsafe { PgRef::from_raw(ti.expr) });
        }
    }
    if tag == TAG_AGGREF {
        let ai = query::tail::aggref_info(np);
        if ai.function == F_SUM_NUMERIC {
            let ti = query::tail::tle_info(list_first(ai.args));
            // SAFETY: `ti.expr` is null or a live PG node.
            return bounded_column(unsafe { PgRef::from_raw(ti.expr) });
        }
    }
    bounded_column(n)
}
fn factor_mut<'a>(n: NodeOpt<'a>, changed: &mut bool) -> Result<NodeOpt<'a>, SiftError> {
    let Some(n_ref) = n else {
        return Ok(None);
    };
    let np = n_ref.as_ptr();
    if node_tag(np) == TAG_QUERY {
        return Ok(Some(n_ref));
    }
    if node_tag(np) == TAG_AGGREF {
        let ai = query::tail::aggref_info(np);
        if ai.function == F_SUM_NUMERIC
            && ai.levelsup == 0
            && ai.distinct.is_null()
            && ai.order.is_null()
            && ai.kind == AGGKIND_NORMAL
        {
            let ti = query::tail::tle_info(list_first(ai.args));
            let mul = ti.expr;
            if node_tag(mul) == TAG_OPEXPR {
                let _ex = pg::ast_set_op(mul)?;
                let oi = query::tail::op_func_info(mul);
                if oi.function == F_NUMERIC_MUL {
                    // SAFETY: `oi.args` has 2 live elements.
                    let (l, r) =
                        unsafe { (PgRef::from_raw(list_first(oi.args)), PgRef::from_raw(list_nth(oi.args, 1))) };
                    if bounded_numeric(l)? && bounded_numeric(r)? {
                        let col = if same_for_every_row(r)? && (pg::ast_vars_at_level(ptr_of(l), 0)? != 0) {
                            l
                        } else if same_for_every_row(l)? && (pg::ast_vars_at_level(ptr_of(r), 0)? != 0) {
                            r
                        } else {
                            None
                        };
                        if let Some(col_r) = col {
                            *changed = true;
                            let is_left = l.is_some_and(|lr| lr == col_r);
                            let fac = if is_left { r } else { l };
                            // SAFETY: `mul` is a live `OpExpr`.
                            return group::factor_sum(
                                Some(n_ref),
                                unsafe { PgRef::from_raw(mul) },
                                Some(col_r),
                                fac,
                                is_left,
                            );
                        }
                    }
                }
            }
        }
    }
    let out = pg_expr_mut(np, &mut |child| {
        // SAFETY: `child` is null or a live PG node passed by `pg_expr_mut`.
        Ok(ptr_of(factor_mut(unsafe { PgRef::from_raw(child) }, changed)?))
    })?;
    // SAFETY: `out` is null or a live mutated PG node.
    Ok(unsafe { PgRef::from_raw(out) })
}
pub fn factor_constants_rs(q: NodeOpt<'_>) -> Result<bool, SiftError> {
    let qp = ptr_of(q);
    let qi = query::query_info(qp);
    if qi.command != CMD_SELECT || (qi.flags & 1) == 0 {
        return Ok(false);
    }
    let ql = query::query_lists(qp);
    let mut changed = false;
    // SAFETY: `ql.targets` and `ql.having` are null or live PG nodes.
    let new_tl = factor_mut(unsafe { PgRef::from_raw(ql.targets.cast()) }, &mut changed)?;
    let new_hq = factor_mut(unsafe { PgRef::from_raw(ql.having) }, &mut changed)?;
    query::node_fields::set_targets(qp, ptr_of(new_tl), ptr_of(new_hq));
    Ok(changed)
}
fn other_score_walk(n: NodeOpt<'_>, relid: u32, score_fn: u64, max_score_fn: u64) -> Result<bool, SiftError> {
    let Some(n) = n else {
        return Ok(false);
    };
    struct OtherScoreVisitor {
        relid: u32,
        score_fn: u64,
        max_score_fn: u64,
    }
    impl crate::plan::cte::tree_walk::WalkVisitor for OtherScoreVisitor {
        #[inline(always)]
        fn visit(&mut self, p: *mut PgNode) -> Result<crate::plan::cte::tree_walk::WalkCtrl, SiftError> {
            let ast = sift_pg_sys::pg_ap_tags(crate::plan::host::client::read::node_tag(p) as i32)[0];
            self.visit_tagged(p, ast)
        }

        #[inline(always)]
        fn visit_tagged(
            &mut self,
            p: *mut PgNode,
            ast: u8,
        ) -> Result<crate::plan::cte::tree_walk::WalkCtrl, SiftError> {
            if ast == 10 {
                let fid = crate::plan::host::client::read::func_id(p);
                if fid == self.score_fn || fid == self.max_score_fn {
                    // SAFETY: `p` is a live `FuncExpr` visited by `deep_walk_with`.
                    let is_sc = group::is_score(unsafe { PgRef::from_raw(p) }, u64::from(self.relid))?;
                    return Ok(if !is_sc {
                        crate::plan::cte::tree_walk::WalkCtrl::Stop
                    } else {
                        crate::plan::cte::tree_walk::WalkCtrl::Skip
                    });
                }
            }
            Ok(crate::plan::cte::tree_walk::WalkCtrl::Recurse)
        }
    }
    crate::plan::cte::tree_walk::deep_walk_with(
        n.as_ptr(),
        None,
        0,
        true,
        OtherScoreVisitor { relid, score_fn, max_score_fn },
    )
}
pub fn reads_other_score_rs(root: RootOpt<'_>, relid: u32) -> Result<bool, SiftError> {
    let pi = query::node_fields::scores(ptr_of(root).cast());
    if pi.score == 0 && pi.max_score == 0 {
        return Ok(false);
    }
    // SAFETY: `pi.targets` and `pi.having` are null or live PG nodes from `root`.
    let (targets, having) = unsafe { (PgRef::from_raw(pi.targets), PgRef::from_raw(pi.having)) };
    Ok(other_score_walk(targets, relid, pi.score, pi.max_score)?
        || other_score_walk(having, relid, pi.score, pi.max_score)?)
}
pub(super) fn source_group_path_rs<'a>(
    root: RootOpt<'a>,
    input_rel: RelOpt<'a>,
    output_rel: RelOpt<'a>,
    source: NodeOpt<'a>,
    extra: NodeOpt<'a>,
    group_exprs: PgListRef<'a, sys::Node>,
) -> Result<(), SiftError> {
    let rel = group::open_source(source)?;
    let group = group::GroupPlan { root, input: input_rel, output: output_rel, extra, expressions: group_exprs };
    let gf = query::guc_flags();
    let max_par = gf.max_workers as i32;
    let res = (|| -> Result<(), SiftError> {
        for attempt in 0..2 {
            let (plan, flags) = group::compile_path(&group, attempt == 0, source, rel)?;
            if (flags & 1) == 0 {
                break; // bind failed
            }
            let ok = (flags & 2) != 0;
            let again = agg_members_again(
                attempt == 0,
                (flags & 4) != 0,
                ok,
                (flags & 8) != 0,
                (flags & 16) != 0,
                (flags & 32) != 0,
                (flags & 64) != 0,
            );
            if again {
                continue;
            }
            if ok {
                group::add_path(&group, plan, source, rel, max_par > 0 && const_keys_as_written_rs(ptr_of(plan))?)?;
            }
            break;
        }
        Ok(())
    })();
    let _ = group::close_source(rel, source);
    res
}
pub(super) fn compile_aggregate_rs<'a>(
    root: RootOpt<'a>,
    input: RelOpt<'a>,
    output: RelOpt<'a>,
    index: NodeOpt<'a>,
    input_rel: NodeOpt<'a>,
    table: NodeOpt<'a>,
    extra: NodeOpt<'a>,
    spec: NodeOpt<'a>,
    target_list: &mut NodeOpt<'a>,
    expressions: &mut PgListRef<'a, sys::Node>,
) -> Result<bool, SiftError> {
    // SAFETY: `group_exprs_of_rs` returns NIL or a live PG `List`.
    let group_exprs = unsafe { PgListRef::from_raw(group_exprs_of_rs(ptr_of(root).cast())?.cast()) };
    *expressions = group_exprs;
    for attempt in 0..2 {
        let group = group::GroupPlan { root, input, output, extra, expressions: group_exprs };
        let (plan, flags) = group::compile_head(&group, attempt == 0, index, input_rel, table)?;
        if (flags & 1) == 0 {
            return Ok(false);
        }
        if attempt == 0
            && agg_members_again(
                true,
                (flags & 4) != 0,
                true,
                (flags & 8) != 0,
                (flags & 16) != 0,
                (flags & 32) != 0,
                (flags & 64) != 0,
            )
        {
            continue;
        }
        group::write_spec(plan, spec, target_list)?;
        return Ok(true);
    }
    Ok(false)
}
pub(super) fn text_qual_rs(p: NodeOpt<'_>, ri: NodeOpt<'_>) -> Result<bool, SiftError> {
    let lim = query::text_arms() as i32;
    group::text_qual(p, ri, lim as i64)
}
pub(super) use group::{compile_text as compile_text_rs, score_column as export_score_col};
