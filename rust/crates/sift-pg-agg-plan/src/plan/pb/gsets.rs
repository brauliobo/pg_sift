use super::backend;
use super::backend::cte_gsets::gsets as group;
use super::backend::query;
use super::rules_cte::const_keys_as_written_rs;
use super::{
    PB_TAG_LIST as TAG_LIST, PB_TAG_QUERY as TAG_QUERY, PB_TAG_SUBPLAN as TAG_SUBPLAN, list_first, list_len, list_nth,
    node_tag, pg_check_interrupts, pg_expr_mut, pg_expr_walk, pg_list_make3,
};
use crate::plan::consts::EXPR_SUBLINK_WORD as EXPR_SUBLINK;
use crate::plan::consts::{
    AGGKIND_NORMAL, F_FLOAT8_INT2, F_FLOAT8_INT4, F_FLOAT8_INT8, F_FLOAT8MUL, F_INT2EQ_WORD as F_INT2EQ, F_INT4_INT2,
    F_INT4EQ_WORD as F_INT4EQ, F_INT8_INT2, F_INT8_INT4, F_INT8EQ_WORD as F_INT8EQ, F_NUMERIC_INT2, F_NUMERIC_INT4,
    F_NUMERIC_INT8, PARAM_EXTERN_WORD as PARAM_EXTERN,
};
use crate::plan::consts::{TAG_CONST, TAG_PARAM, TAG_SUBLINK, TAG_WINDOWFUNC};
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
fn unwrap_relabel<'a>(mut n: Option<PgRef<'a, sys::Node>>) -> Option<PgRef<'a, sys::Node>> {
    while let Some(rt) = n.and_then(PgRef::cast::<sys::RelabelType>) {
        n = rt.arg();
    }
    n
}
fn const_finite_bound(n: Option<PgRef<'_, sys::Node>>) -> Result<Option<(ArithBound, f64)>, SiftError> {
    let Some(n) = unwrap_relabel(n) else {
        return Ok(None);
    };
    if let Some(c) = n.cast::<sys::Const>() {
        if c.constisnull() {
            return Ok(None);
        }
        let ci = query::const_info(c.as_ptr().cast());
        let v = match c.consttype() {
            INT2OID | INT4OID | INT8OID => ci.integer as f64,
            FLOAT4OID | FLOAT8OID => ci.float,
            NUMERICOID => {
                let (finite, number) = backend::run::constant_double(c.as_ptr().cast())?;
                if !finite {
                    return Ok(None);
                }
                number
            }
            _ => return Ok(None),
        };
        return Ok(arith_const_bound(v).map(|b| (b, v)));
    }
    if let Some(fe) = n.cast::<sys::FuncExpr>() {
        let args = fe.args();
        if args.len() == 1 && is_widening_int_cast(u64::from(fe.funcid()), true) {
            return const_finite_bound(args.get(0));
        }
    }
    Ok(None)
}
fn nullif_zero_arg<'a>(
    n: PgRef<'a, sys::OpExpr>,
    int_mode: bool,
    want_type: u32,
) -> Result<Option<PgRef<'a, sys::Node>>, SiftError> {
    let args = n.args();
    if args.len() != 2 {
        return Ok(None);
    }
    let f = pg::operator_info(u64::from(n.opno()))?.function;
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
    match const_finite_bound(args.get(1))? {
        Some((_, v)) if v == 0.0 => Ok(args.get(0)),
        _ => Ok(None),
    }
}
fn bounded_int_expr(q: NodeOpt<'_>, n: Option<PgRef<'_, sys::Node>>) -> Result<Option<ArithBound>, SiftError> {
    let Some(n) = unwrap_relabel(n) else {
        return Ok(None);
    };
    let np = n.as_ptr().cast();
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
    if n.cast::<sys::Var>().is_some() || n.cast::<sys::Aggref>().is_some() {
        if let Some(ar) = n.cast::<sys::Aggref>() {
            if ar.agglevelsup() != 0 {
                return Ok(None);
            }
            let triple = pg_list_make3(
                ar.aggdirectargs().as_ptr().cast(),
                ar.args().as_ptr().cast(),
                ar.aggfilter().map_or(ptr::null_mut(), |f| f.as_ptr().cast()),
            )?;
            let (n_ref, triple_ref) = unsafe { (PgRef::from_raw(np), PgRef::from_raw(triple)) };
            if group::can_raise(q, n_ref, triple_ref)? {
                return Ok(None);
            }
        }
        return Ok(Some(ArithBound { max_abs: int_width_max_abs(bits), min_nz: 1.0, nonzero: false }));
    }
    if let Some((sift_pg_base::pg::nodes::OperatorKind::NullIf, ni)) = n.operator() {
        if let Some(arg) = nullif_zero_arg(ni, true, typid)?
            && let Some(mut b) = bounded_int_expr(q, Some(arg))?
        {
            b.nonzero = true;
            return Ok(Some(b));
        }
        return Ok(None);
    }
    if let Some(fe) = n.cast::<sys::FuncExpr>() {
        let args = fe.args();
        if args.len() == 1 && matches!(u64::from(fe.funcid()), F_INT4_INT2 | F_INT8_INT2 | F_INT8_INT4) {
            return bounded_int_expr(q, args.get(0));
        }
    }
    Ok(None)
}
fn bounded_real_expr(
    q: NodeOpt<'_>,
    n: Option<PgRef<'_, sys::Node>>,
    want_type: u32,
) -> Result<Option<ArithBound>, SiftError> {
    let Some(n) = unwrap_relabel(n) else {
        return Ok(None);
    };
    let np = n.as_ptr().cast();
    let is_f8 = want_type == FLOAT8OID;
    let et = pg::expression_info(np)?.ty;
    if (et as u32) != want_type {
        return Ok(None);
    }
    if let Some((b, _)) = const_finite_bound(Some(n))? {
        return Ok(Some(b));
    }
    if let Some(fe) = n.cast::<sys::FuncExpr>() {
        let ok_cast = if is_f8 {
            matches!(u64::from(fe.funcid()), F_FLOAT8_INT2 | F_FLOAT8_INT4 | F_FLOAT8_INT8)
        } else {
            matches!(u64::from(fe.funcid()), F_NUMERIC_INT2 | F_NUMERIC_INT4 | F_NUMERIC_INT8)
        };
        if fe.args().len() == 1 && ok_cast {
            return bounded_int_expr(q, fe.args().get(0));
        }
        return Ok(None);
    }
    if let Some((sift_pg_base::pg::nodes::OperatorKind::NullIf, ni)) = n.operator() {
        if let Some(arg) = nullif_zero_arg(ni, false, want_type)?
            && let Some(mut b) = bounded_real_expr(q, Some(arg), want_type)?
        {
            b.nonzero = true;
            return Ok(Some(b));
        }
        return Ok(None);
    }
    if let Some((sift_pg_base::pg::nodes::OperatorKind::Call, oe)) = n.operator() {
        let fn_oid = if oe.opfuncid() != 0 {
            u64::from(oe.opfuncid())
        } else {
            pg::operator_info(u64::from(oe.opno()))?.function
        };
        let args = oe.args();
        let um = if is_f8 { F_FLOAT8UM } else { F_NUMERIC_UMINUS };
        if fn_oid == um && args.len() == 1 {
            return bounded_real_expr(q, args.get(0), want_type);
        }
        if args.len() != 2 {
            return Ok(None);
        }
        let Some(a) = bounded_real_expr(q, args.get(0), want_type)? else {
            return Ok(None);
        };
        let Some(b) = bounded_real_expr(q, args.get(1), want_type)? else {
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
pub(super) fn strip_bounded_arith_mut<'a>(
    n: Option<PgRef<'a, sys::Node>>,
    q: NodeOpt<'a>,
) -> Result<Option<PgRef<'a, sys::Node>>, SiftError> {
    let Some(n) = n else {
        return Ok(None);
    };
    pg_check_interrupts()?;
    let np = n.as_ptr().cast();
    if matches!(n.operator(), Some((sift_pg_base::pg::nodes::OperatorKind::Call, _))) {
        let et = pg::expression_info(np)?.ty;
        let ty = et as u32;
        if (ty == FLOAT8OID || ty == NUMERICOID) && bounded_real_expr(q, Some(n), ty)?.is_some() {
            // SAFETY: `null_const` returns a live `Const` node.
            return Ok(unsafe { PgRef::from_raw(crate::plan::host::pg::null_const(ty as u64, -1, 0)?.cast()) });
        }
    }
    let out = pg_expr_mut(np, &mut |child| {
        // SAFETY: `child` is null or a live PG node passed by `pg_expr_mut`.
        let res = strip_bounded_arith_mut(unsafe { PgRef::from_raw(child.cast()) }, q)?;
        Ok(res.map_or(ptr::null_mut(), |r| r.as_ptr().cast()))
    })?;
    // SAFETY: `out` is null or a live mutated PG node.
    Ok(unsafe { PgRef::from_raw(out.cast()) })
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
fn bounded_column(n: Option<PgRef<'_, sys::Node>>) -> Result<bool, SiftError> {
    let Some(v) = n.and_then(PgRef::cast::<sys::Var>) else {
        return Ok(false);
    };
    if v.vartype() != NUMERICOID {
        return Ok(false);
    }
    Ok(i64::from(v.vartypmod()) >= i64::from(VARHDRSZ))
}
fn bounded_numeric(n: Option<PgRef<'_, sys::Node>>) -> Result<bool, SiftError> {
    let Some(n) = n else {
        return Ok(false);
    };
    if let Some(fe) = n.cast::<sys::FuncExpr>() {
        return Ok(matches!(u64::from(fe.funcid()), F_NUMERIC_INT2 | F_NUMERIC_INT4 | F_NUMERIC_INT8));
    }
    if let Some(sl) = n.cast::<sys::SubLink>()
        && sl.sub_link_type() == sys::SubLinkType::EXPR_SUBLINK
    {
        let expr = sl
            .subselect()
            .and_then(PgRef::cast::<sys::Query>)
            .and_then(|q| q.target_list().get(0))
            .and_then(PgRef::cast::<sys::TargetEntry>)
            .and_then(|te| te.expr());
        return bounded_numeric(expr);
    }
    if let Some(ar) = n.cast::<sys::Aggref>()
        && u64::from(ar.aggfnoid()) == F_SUM_NUMERIC
    {
        let expr = ar.args().get(0).and_then(PgRef::cast::<sys::TargetEntry>).and_then(|te| te.expr());
        return bounded_column(expr);
    }
    bounded_column(Some(n))
}
fn factor_mut<'a>(
    n: Option<PgRef<'a, sys::Node>>,
    changed: &mut bool,
) -> Result<Option<PgRef<'a, sys::Node>>, SiftError> {
    let Some(n_ref) = n else {
        return Ok(None);
    };
    if n_ref.cast::<sys::Query>().is_some() {
        return Ok(Some(n_ref));
    }
    if let Some(ar) = n_ref.cast::<sys::Aggref>()
        && u64::from(ar.aggfnoid()) == F_SUM_NUMERIC
        && ar.agglevelsup() == 0
        && ar.aggdistinct().is_empty()
        && ar.aggorder().is_empty()
        && ar.aggkind() as u64 == AGGKIND_NORMAL
        && let Some(mul) =
            ar.args().get(0).and_then(PgRef::cast::<sys::TargetEntry>).and_then(|te| te.expr()).and_then(|e| {
                match e.operator() {
                    Some((sift_pg_base::pg::nodes::OperatorKind::Call, oe)) => Some(oe),
                    _ => None,
                }
            })
    {
        let _ex = pg::ast_set_op(mul.as_ptr().cast())?;
        if u64::from(mul.opfuncid()) == F_NUMERIC_MUL {
            let (l, r) = (mul.args().get(0), mul.args().get(1));
            if bounded_numeric(l)? && bounded_numeric(r)? {
                let (l_node, r_node) = unsafe {
                    (
                        l.and_then(|x| PgRef::from_raw(x.as_ptr().cast())),
                        r.and_then(|x| PgRef::from_raw(x.as_ptr().cast())),
                    )
                };
                let col = if same_for_every_row(r_node)? && (pg::ast_vars_at_level(ptr_of(l_node), 0)? != 0) {
                    l_node
                } else if same_for_every_row(l_node)? && (pg::ast_vars_at_level(ptr_of(r_node), 0)? != 0) {
                    r_node
                } else {
                    None
                };
                if let Some(col_r) = col {
                    *changed = true;
                    let is_left = l_node.is_some_and(|lr| lr == col_r);
                    let fac = if is_left { r_node } else { l_node };
                    let (ar_node, mul_node) =
                        unsafe { (PgRef::from_raw(n_ref.as_ptr().cast()), PgRef::from_raw(mul.as_ptr().cast())) };
                    let out = group::factor_sum(ar_node, mul_node, Some(col_r), fac, is_left)?;
                    return Ok(out.and_then(|o| unsafe { PgRef::from_raw(o.as_ptr().cast()) }));
                }
            }
        }
    }
    let out = pg_expr_mut(n_ref.as_ptr().cast(), &mut |child| {
        let res = factor_mut(unsafe { PgRef::from_raw(child.cast()) }, changed)?;
        Ok(res.map_or(ptr::null_mut(), |r| r.as_ptr().cast()))
    })?;
    Ok(unsafe { PgRef::from_raw(out.cast()) })
}
pub fn factor_constants_rs(q: Option<PgRef<'_, sys::Query>>) -> Result<bool, SiftError> {
    let Some(q) = q else {
        return Ok(false);
    };
    if q.command_type() != sys::CmdType::CMD_SELECT || !q.has_aggs() {
        return Ok(false);
    }
    let mut changed = false;
    let new_tl = factor_mut(q.target_list().node(), &mut changed)?;
    let new_hq = factor_mut(q.having_qual(), &mut changed)?;
    query::node_fields::set_targets(
        q.as_ptr().cast(),
        new_tl.map_or(ptr::null_mut(), |r| r.as_ptr().cast()),
        new_hq.map_or(ptr::null_mut(), |r| r.as_ptr().cast()),
    );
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
