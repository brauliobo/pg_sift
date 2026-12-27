//! Replaces `src/host_pg/plan_bridge_gsets.c`:
//! grouping-sets bounded arithmetic soundness, index advice generation,
//! constant-factor hoisting, and hybrid aggregate compilation & score/text quals.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
use crate::plan::pb::leaf_helpers::{is_widening_int_cast, pb_op_run, pb_op1, pb_op3};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::pg::{
    FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPTZOID, VARHDRSZ,
};

use sift_host::SiftError;
use sift_planner::{
    ArithBound, advice_trunc_unit, agg_members_again, arith_add_sub, arith_const_bound, arith_div,
    arith_mul, int_width_max_abs,
};

use sift_pg_agg_abi::agg::CSiftAggSpec;

use super::core_bridge::group_exprs_of_rs;
use super::rules_cte::const_keys_as_written_rs;
use super::{
    PB_TAG_AGGREF as TAG_AGGREF, PB_TAG_LIST as TAG_LIST, PB_TAG_NULLIF as TAG_NULLIF,
    PB_TAG_QUERY as TAG_QUERY, PB_TAG_RELABEL as TAG_RELABEL, PB_TAG_SUBPLAN as TAG_SUBPLAN,
    SiftPbLeafArgs, list_len, list_nth, node_tag, pg_cat_oid, pg_cat_str, pg_check_interrupts,
    pg_expr_mut, pg_expr_walk, pg_list_make2, pg_list_make3, pg_pstrdup,
};
use crate::plan::consts::{
    TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR, TAG_PARAM, TAG_SUBLINK, TAG_VAR, TAG_WINDOWFUNC,
};

use crate::plan::consts::EXPR_SUBLINK_WORD as EXPR_SUBLINK;
use crate::plan::consts::{
    AGGKIND_NORMAL, CMD_SELECT, F_FLOAT8_INT2, F_FLOAT8_INT4, F_FLOAT8_INT8, F_FLOAT8MUL,
    F_INT2EQ_WORD as F_INT2EQ, F_INT4_INT2, F_INT4EQ_WORD as F_INT4EQ, F_INT8_INT2, F_INT8_INT4,
    F_INT8EQ_WORD as F_INT8EQ, F_NUMERIC_INT2, F_NUMERIC_INT4, F_NUMERIC_INT8,
    PARAM_EXTERN_WORD as PARAM_EXTERN,
};

const F_INT24EQ: u64 = 158;
const F_INT42EQ: u64 = 159;
const F_INT84EQ: u64 = 474;
const F_INT48EQ: u64 = 852;
const F_INT28EQ: u64 = 1850;
const F_INT82EQ: u64 = 1856;
pub use sift_pg_agg_exec::shared::plan_pb_gsets::F_FLOAT8EQ;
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

// ============================================================================
// 1. Grouping-Sets Bounded Arithmetic Safety
// ============================================================================

fn having_disallowed_walk(n: *mut c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    pg_check_interrupts()?;
    let tag = node_tag(n);
    if tag == TAG_LIST && list_len(n) > 0 && node_tag(list_nth(n, 0)) == TAG_CONST {
        return Ok(false);
    }
    if matches!(tag, TAG_SUBLINK | TAG_SUBPLAN | TAG_WINDOWFUNC) {
        return Ok(true);
    }
    pg_expr_walk(n, &mut having_disallowed_walk)
}

pub(super) fn gset_having_safe_rs(q: *const c_void) -> Result<bool, SiftError> {
    let ql = query::query_lists(q.cast_mut());
    let hq = ql.having;
    if hq.is_null() {
        return Ok(true);
    }
    Ok(
        !(pg_leaf::ast_volatile(hq)? != 0) // !contain_volatile_functions
        && !(pg_leaf::ast_returns_set(hq)? != 0) // !expression_returns_set
        && !having_disallowed_walk(hq)?,
    )
}

fn unwrap_relabel(mut n: *const c_void) -> *const c_void {
    while !n.is_null() && node_tag(n) == TAG_RELABEL {
        let mi = query::node_fields::relabel_arg(n.cast_mut());
        n = mi;
    }
    n
}

fn const_finite_bound(n: *const c_void) -> Result<Option<(ArithBound, f64)>, SiftError> {
    let n = unwrap_relabel(n);
    if n.is_null() {
        return Ok(None);
    }
    let tag = node_tag(n);
    if tag == TAG_CONST {
        let ci = query::const_info(n.cast_mut());
        if ci.is_null != 0 {
            return Ok(None);
        }
        let v = match ci.typid as u32 {
            INT2OID | INT4OID | INT8OID => ci.integer as f64,
            FLOAT4OID | FLOAT8OID => ci.float,
            NUMERICOID => {
                let da = pb_op1(backend::core_ops::tail::datum_op, 4, n.cast_mut())?;
                if da.u[0] == 0 {
                    return Ok(None);
                }
                da.d[0]
            }
            _ => return Ok(None),
        };
        return Ok(arith_const_bound(v).map(|b| (b, v)));
    }
    if tag == TAG_FUNCEXPR {
        let fi = query::tail::op_func_info(n.cast_mut());
        if list_len(fi.args) == 1 && is_widening_int_cast(fi.function, true) {
            return const_finite_bound(list_nth(fi.args, 0));
        }
    }
    Ok(None)
}

fn nullif_zero_arg(
    n: *const c_void,
    int_mode: bool,
    want_type: u32,
) -> Result<*const c_void, SiftError> {
    let oi = query::tail::op_func_info(n.cast_mut());
    if list_len(oi.args) != 2 {
        return Ok(ptr::null());
    }
    let f = pg_cat_oid(0, oi.op_or_result_type, 0, 0, 0)?;
    let fn_ok = if int_mode {
        matches!(
            f,
            F_INT2EQ
                | F_INT4EQ
                | F_INT8EQ
                | F_INT24EQ
                | F_INT42EQ
                | F_INT84EQ
                | F_INT48EQ
                | F_INT28EQ
                | F_INT82EQ
        )
    } else {
        f == if want_type == FLOAT8OID {
            F_FLOAT8EQ
        } else {
            F_NUMERIC_EQ
        }
    };
    if !fn_ok {
        return Ok(ptr::null());
    }
    match const_finite_bound(list_nth(oi.args, 1))? {
        Some((_, v)) if v == 0.0 => Ok(list_nth(oi.args, 0)),
        _ => Ok(ptr::null()),
    }
}

fn bounded_int_expr(q: *mut c_void, n: *const c_void) -> Result<Option<ArithBound>, SiftError> {
    let n = unwrap_relabel(n);
    if n.is_null() {
        return Ok(None);
    }
    let et = pb_op1(backend::core_ops::expr_extract, 19, n.cast_mut())?;
    let typid = et.u[0] as u32;
    let bits: u8 = match typid {
        INT2OID => 16,
        INT4OID => 32,
        INT8OID => 64,
        _ => return Ok(None),
    };
    if let Some((b, _)) = const_finite_bound(n)? {
        return Ok(Some(b));
    }
    let tag = node_tag(n);
    if tag == TAG_VAR || tag == TAG_AGGREF {
        if tag == TAG_AGGREF {
            let ai = query::tail::aggref_info(n.cast_mut());
            if ai.levelsup != 0 {
                return Ok(None);
            }
            let triple = pg_list_make3(ai.direct_args, ai.args, ai.filter)?;
            let ra = pb_op3(
                backend::cte_gsets::gsets::op_gsets,
                0,
                q,
                n.cast_mut(),
                triple,
            )?;
            if ra.u[0] != 0 {
                return Ok(None);
            }
        }
        return Ok(Some(ArithBound {
            max_abs: int_width_max_abs(bits),
            min_nz: 1.0,
            nonzero: false,
        }));
    }
    if tag == TAG_NULLIF {
        let arg = nullif_zero_arg(n, true, typid)?;
        if !arg.is_null()
            && let Some(mut b) = bounded_int_expr(q, arg)?
        {
            b.nonzero = true;
            return Ok(Some(b));
        }
        return Ok(None);
    }
    if tag == TAG_FUNCEXPR {
        let fi = query::tail::op_func_info(n.cast_mut());
        if list_len(fi.args) == 1 && matches!(fi.function, F_INT4_INT2 | F_INT8_INT2 | F_INT8_INT4)
        {
            return bounded_int_expr(q, list_nth(fi.args, 0));
        }
    }
    Ok(None)
}

fn bounded_real_expr(
    q: *mut c_void,
    n: *const c_void,
    want_type: u32,
) -> Result<Option<ArithBound>, SiftError> {
    let n = unwrap_relabel(n);
    if n.is_null() {
        return Ok(None);
    }
    let is_f8 = want_type == FLOAT8OID;
    let et = pb_op1(backend::core_ops::expr_extract, 19, n.cast_mut())?;
    if (et.u[0] as u32) != want_type {
        return Ok(None);
    }
    if let Some((b, _)) = const_finite_bound(n)? {
        return Ok(Some(b));
    }
    let tag = node_tag(n);
    if tag == TAG_FUNCEXPR {
        let fi = query::tail::op_func_info(n.cast_mut());
        let ok_cast = if is_f8 {
            matches!(fi.function, F_FLOAT8_INT2 | F_FLOAT8_INT4 | F_FLOAT8_INT8)
        } else {
            matches!(
                fi.function,
                F_NUMERIC_INT2 | F_NUMERIC_INT4 | F_NUMERIC_INT8
            )
        };
        if list_len(fi.args) == 1 && ok_cast {
            return bounded_int_expr(q, list_nth(fi.args, 0));
        }
        return Ok(None);
    }
    if tag == TAG_NULLIF {
        let arg = nullif_zero_arg(n, false, want_type)?;
        if !arg.is_null()
            && let Some(mut b) = bounded_real_expr(q, arg, want_type)?
        {
            b.nonzero = true;
            return Ok(Some(b));
        }
        return Ok(None);
    }
    if tag == TAG_OPEXPR {
        let oi = query::tail::op_func_info(n.cast_mut());
        let fn_oid = if oi.function != 0 {
            oi.function
        } else {
            pg_cat_oid(0, oi.op_or_result_type, 0, 0, 0)?
        };
        let um = if is_f8 { F_FLOAT8UM } else { F_NUMERIC_UMINUS };
        if fn_oid == um && list_len(oi.args) == 1 {
            return bounded_real_expr(q, list_nth(oi.args, 0), want_type);
        }
        if list_len(oi.args) != 2 {
            return Ok(None);
        }
        let Some(a) = bounded_real_expr(q, list_nth(oi.args, 0), want_type)? else {
            return Ok(None);
        };
        let Some(b) = bounded_real_expr(q, list_nth(oi.args, 1), want_type)? else {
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

pub(super) fn strip_bounded_arith_mut(
    n: *mut c_void,
    q: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    pg_check_interrupts()?;
    if node_tag(n) == TAG_OPEXPR {
        let et = pb_op1(backend::core_ops::expr_extract, 19, n)?;
        let ty = et.u[0] as u32;
        if (ty == FLOAT8OID || ty == NUMERICOID) && bounded_real_expr(q, n, ty)?.is_some() {
            let mut b = SiftPbLeafArgs::default();
            b.u[0] = 2; // makeNullConst(ty, -1, InvalidOid)
            b.u[1] = ty as u64;
            b.i[0] = -1;
            b.u[2] = 0;
            backend::core_ops::expr_build(&mut b)?;
            return Ok(b.p[0]);
        }
    }
    pg_expr_mut(n, &mut |child| strip_bounded_arith_mut(child, q))
}

// ============================================================================
// 2. Index Advice (`sift_agg_index_advice` & `sift_agg_scope_index_advice`)
// ============================================================================

pub(super) fn index_advice_rs(
    base: *mut c_void,
    spec: *const c_void,
) -> Result<*mut c_char, SiftError> {
    // SAFETY: caller provides a valid `SiftAggSpec *`.
    let sp = unsafe { &*spec.cast::<CSiftAggSpec>() };
    if !sp.ext.is_null() {
        return Ok(ptr::null_mut());
    }
    let rmeta = crate::plan::host::inspect::index_relation(base);
    let base_oid = rmeta.oid;
    let is_index = rmeta.has_index;
    let heapoid = if is_index {
        rmeta.index_relid
    } else {
        base_oid
    };
    let mut ga = SiftPbLeafArgs::default();
    ga.u[0] = 1; // deparse_context_for(get_rel_name(heapoid), heapoid)
    ga.u[1] = heapoid as u64;
    backend::cte_gsets::gsets::op_gsets(&mut ga)?;
    let ctx = ga.p[0];
    let nkeys = sp.nkeys;
    let naggs = sp.naggs;
    let fact_quals = sp.fact_quals;

    let mut keys = String::new();
    let mut measures = String::new();
    let push_item = |buf: &mut String, item: &str| {
        if !buf.is_empty() {
            buf.push_str(", ");
        }
        buf.push_str(item);
    };

    for i in 0..nkeys {
        let col = unsafe { *sp.key.add(i as usize) };
        if col.derive > 0 || col.jleaf > 0 {
            return Ok(ptr::null_mut());
        }
        let mut ka = SiftPbLeafArgs::default();
        ka.u[0] = 2; // advice_column(base, att) -> (p[0]=name, u[1]=atttypid)
        ka.p[0] = base;
        ka.i[0] = col.attno as i64;
        backend::cte_gsets::gsets::op_gsets(&mut ka)?;
        if ka.p[0].is_null() {
            return Ok(ptr::null_mut());
        }
        let qname_p = pg_cat_str(6, 0, 0, ka.p[0])?;
        let mut src = unsafe { super::cstr_opt(qname_p) }
            .unwrap_or("")
            .to_string();
        let bin = (0..sp.nbins.max(0) as usize)
            .map(|b| sp.bin[b])
            .find(|b| b.key == i);
        if let Some(b) = bin {
            if b.date_source {
                src.push_str("::timestamp");
            } else if ka.u[1] as u32 == TIMESTAMPTZOID {
                src.push_str(" AT TIME ZONE 'Etc/UTC'");
            }
            if b.origin == 0
                && b.status == 0
                && let Some(unit) = advice_trunc_unit(b.stride_us)
            {
                push_item(&mut keys, &format!("date_trunc('{unit}', {src})"));
            } else {
                return Ok(ptr::null_mut());
            }
        } else {
            push_item(&mut keys, &src);
        }
    }

    for j in 0..naggs {
        let agg = unsafe { *sp.agg.add(j as usize) };
        let (fn_name, is_star, is_dist) = match agg.kind {
            0 => ("count", true, false),
            1 => ("count", false, false),
            6 => ("count", false, true),
            2 => ("sum", false, false),
            3 => ("avg", false, false),
            4 => ("min", false, false),
            5 => ("max", false, false),
            _ => return Ok(ptr::null_mut()),
        };
        if agg.arg.derive > 0 || agg.arg.jleaf > 0 {
            return Ok(ptr::null_mut());
        }
        let col_str = if is_star {
            "*".to_string()
        } else {
            let mut ka = SiftPbLeafArgs::default();
            ka.u[0] = 2;
            ka.p[0] = base;
            ka.i[0] = agg.arg.attno as i64;
            backend::cte_gsets::gsets::op_gsets(&mut ka)?;
            if ka.p[0].is_null() {
                return Ok(ptr::null_mut());
            }
            let qcol_p = pg_cat_str(6, 0, 0, ka.p[0])?;
            unsafe { super::cstr_opt(qcol_p) }.unwrap_or("").to_string()
        };
        let dist_pref = if is_dist { "DISTINCT " } else { "" };
        push_item(&mut measures, &format!("{fn_name}({dist_pref}{col_str})"));
        if agg.fclause > 0 {
            let mut da = SiftPbLeafArgs::default();
            da.u[0] = 3; // deparse_quals(base, quals, ctx, remap=1)
            da.p[0] = base;
            da.p[1] = list_nth(sp.filter, agg.fclause - 1);
            da.p[2] = ctx;
            da.u[1] = 1;
            backend::cte_gsets::gsets::op_gsets(&mut da)?;
            if da.p[0].is_null() {
                return Ok(ptr::null_mut());
            }
            let flt = unsafe { super::cstr_opt(da.p[0].cast()) }.unwrap_or("");
            measures.push_str(&format!(" FILTER (WHERE {flt})"));
        }
        if keys.is_empty() && !is_star {
            push_item(&mut keys, &col_str);
        }
    }

    let mut where_clause = String::new();
    if !fact_quals.is_null() {
        let fa = pb_op_run(
            backend::cte_gsets::gsets::op_gsets,
            SiftPbLeafArgs::default()
                .with_u(&[4, u64::from(heapoid)])
                .with_p(&[base, fact_quals, ctx]),
        )?;
        if fa.p[0].is_null() {
            return Ok(ptr::null_mut());
        }
        let pred = unsafe { super::cstr_opt(fa.p[0].cast()) }.unwrap_or("");
        where_clause = format!(" WHERE {pred}");
        if keys.is_empty() && !fa.p[1].is_null() {
            let qn = pg_cat_str(6, 0, 0, fa.p[1])?;
            push_item(&mut keys, unsafe { super::cstr_opt(qn) }.unwrap_or(""));
        }
    }
    if keys.is_empty() {
        return Ok(ptr::null_mut());
    }
    let qheap = {
        let mut qr = SiftPbLeafArgs::default();
        qr.u[0] = 5; // qualified_relation(oid)
        qr.u[1] = heapoid as u64;
        backend::cte_gsets::gsets::op_gsets(&mut qr)?;
        unsafe { super::cstr_opt(qr.p[0].cast()) }
            .unwrap_or("")
            .to_string()
    };
    let meas_s = if naggs == 0 {
        "count(*)"
    } else {
        measures.as_str()
    };
    let qmeas = {
        let mut ql = SiftPbLeafArgs::default();
        ql.u[0] = 6; // quote_literal_cstr
        ql.p[0] = meas_s.as_ptr().cast_mut().cast();
        ql.u[1] = meas_s.len() as u64;
        backend::cte_gsets::gsets::op_gsets(&mut ql)?;
        unsafe { super::cstr_opt(ql.p[0].cast()) }
            .unwrap_or("")
            .to_string()
    };
    let opts = if is_index {
        let mut qr = SiftPbLeafArgs::default();
        qr.u[0] = 5;
        qr.u[1] = base_oid as u64;
        backend::cte_gsets::gsets::op_gsets(&mut qr)?;
        let qbase = unsafe { super::cstr_opt(qr.p[0].cast()) }.unwrap_or("");
        let mut ql = SiftPbLeafArgs::default();
        ql.u[0] = 6;
        ql.p[0] = qbase.as_ptr().cast_mut().cast();
        ql.u[1] = qbase.len() as u64;
        backend::cte_gsets::gsets::op_gsets(&mut ql)?;
        format!(
            ", base = {}",
            unsafe { super::cstr_opt(ql.p[0].cast()) }.unwrap_or("")
        )
    } else {
        String::new()
    };
    let full = format!(
        "CREATE INDEX ON {qheap} USING sift_preagg ({keys}) WITH (measures = {qmeas}{opts}){where_clause}"
    );
    pg_pstrdup(&full)
}

pub(super) fn scope_index_advice_rs(
    p: *const c_void,
    dim: *mut c_void,
    fact: i16,
    member: i16,
) -> Result<(), SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 7; // scope_index_advice (find key in dim quals/groupClause + emit sift_stats_index_advice)
    a.p[0] = p.cast_mut();
    a.p[1] = dim;
    a.i[0] = fact as i64;
    a.i[1] = member as i64;
    backend::cte_gsets::gsets::op_gsets(&mut a)
}

// ============================================================================
// 3. Constant Factor Hoisting (`sift_agg_factor_constants`)
// ============================================================================

fn asked_walk(n: *mut c_void, asked: &mut i32) -> Result<bool, SiftError> {
    if n.is_null() || node_tag(n) == TAG_QUERY {
        return Ok(false);
    }
    let tag = node_tag(n);
    if tag == TAG_LIST && list_len(n) > 0 && node_tag(list_nth(n, 0)) == TAG_CONST {
        return Ok(false);
    }
    if tag == TAG_SUBLINK {
        let mi = query::node_fields::sublink(n);
        if mi.kind != EXPR_SUBLINK {
            return Ok(true);
        }
        let or = pb_op1(backend::cte_gsets::gsets::op_gsets, 8, mi.query)?;
        if or.u[0] == 0 {
            return Ok(true);
        }
        *asked += 1;
    }
    if tag == TAG_PARAM {
        if query::node_fields::param_kind(n) == PARAM_EXTERN {
            *asked += 1;
        }
    }
    pg_expr_walk(n, &mut |child| asked_walk(child, asked))
}

fn same_for_every_row(n: *mut c_void) -> Result<bool, SiftError> {
    let mut asked = 0;
    if asked_walk(n, &mut asked)? || asked <= 0 {
        return Ok(false);
    }
    if (pg_leaf::ast_vars_at_level(n,0)? != 0) // contain_vars_of_level(n, 0)
        || (pg_leaf::ast_aggs_at_level(n,0)? != 0) // contain_aggs_of_level(n, 0)
        || (pg_leaf::ast_volatile(n)? != 0)
    // contain_volatile_functions(n)
    {
        return Ok(false);
    }
    let mr = pb_op1(backend::cte_gsets::gsets::op_gsets, 9, n)?;
    Ok(mr.u[0] == 0)
}

fn bounded_column(n: *mut c_void) -> Result<bool, SiftError> {
    if node_tag(n) != TAG_VAR {
        return Ok(false);
    }
    let et = pb_op1(backend::core_ops::expr_extract, 19, n)?;
    if (et.u[0] as u32) != NUMERICOID {
        return Ok(false);
    }
    let tm = pb_op1(backend::core_ops::expr_extract, 20, n)?;
    Ok(tm.i[0] >= i64::from(VARHDRSZ))
}

fn bounded_numeric(n: *mut c_void) -> Result<bool, SiftError> {
    let tag = node_tag(n);
    if tag == TAG_FUNCEXPR {
        let fi = query::tail::op_func_info(n);
        return Ok(matches!(
            fi.function,
            F_NUMERIC_INT2 | F_NUMERIC_INT4 | F_NUMERIC_INT8
        ));
    }
    if tag == TAG_SUBLINK {
        let mi = query::node_fields::sublink(n);
        if mi.kind == EXPR_SUBLINK {
            let ql = query::query_lists(mi.query);
            let ti = query::tail::tle_info(list_nth(ql.targets, 0));
            return bounded_numeric(ti.expr);
        }
    }
    if tag == TAG_AGGREF {
        let ai = query::tail::aggref_info(n);
        if ai.function == F_SUM_NUMERIC {
            let ti = query::tail::tle_info(list_nth(ai.args, 0));
            return bounded_column(ti.expr);
        }
    }
    bounded_column(n)
}

fn factor_mut(n: *mut c_void, changed: &mut bool) -> Result<*mut c_void, SiftError> {
    if n.is_null() || node_tag(n) == TAG_QUERY {
        return Ok(n);
    }
    if node_tag(n) == TAG_AGGREF {
        let ai = query::tail::aggref_info(n);
        if ai.function == F_SUM_NUMERIC
            && ai.levelsup == 0
            && ai.distinct.is_null()
            && ai.order.is_null()
            && ai.kind == AGGKIND_NORMAL
        {
            let ti = query::tail::tle_info(list_nth(ai.args, 0));
            let mul = ti.expr;
            if node_tag(mul) == TAG_OPEXPR {
                let _ex = pb_op1(backend::core_ops::expr_extract, 12, mul)?;
                let oi = query::tail::op_func_info(mul);
                if oi.function == F_NUMERIC_MUL {
                    let l = list_nth(oi.args, 0);
                    let r = list_nth(oi.args, 1);
                    if bounded_numeric(l)? && bounded_numeric(r)? {
                        let col = if same_for_every_row(r)?
                            && (pg_leaf::ast_vars_at_level(l, 0)? != 0)
                        {
                            l
                        } else if same_for_every_row(l)? && (pg_leaf::ast_vars_at_level(r, 0)? != 0)
                        {
                            r
                        } else {
                            ptr::null_mut()
                        };
                        if !col.is_null() {
                            *changed = true;
                            let fac = if col == l { r } else { l };
                            let mut fb = SiftPbLeafArgs::default();
                            fb.u[0] = 10; // rewrite sum(col * fac) -> sum(col) * fac
                            fb.p[0] = n;
                            fb.p[1] = mul;
                            fb.p[2] = col;
                            fb.p[3] = fac;
                            fb.u[1] = u64::from(col == l);
                            backend::cte_gsets::gsets::op_gsets(&mut fb)?;
                            return Ok(fb.p[0]);
                        }
                    }
                }
            }
        }
    }
    pg_expr_mut(n, &mut |child| factor_mut(child, changed))
}

pub fn factor_constants_rs(q: *mut c_void) -> Result<bool, SiftError> {
    let qi = query::query_info(q);
    if qi.command != CMD_SELECT || (qi.flags & 1) == 0 {
        return Ok(false);
    }
    let ql = query::query_lists(q);
    let mut changed = false;
    let new_tl = factor_mut(ql.targets, &mut changed)?;
    let new_hq = factor_mut(ql.having, &mut changed)?;
    query::node_fields::set_targets(q, new_tl, new_hq);
    Ok(changed)
}

// ============================================================================
// 4. Hybrid Aggregate Compilation & Score/Text Quals
// ============================================================================

fn other_score_walk(
    n: *mut c_void,
    relid: u32,
    score_fn: u64,
    max_score_fn: u64,
) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if node_tag(n) == TAG_FUNCEXPR {
        let fi = query::tail::op_func_info(n);
        if fi.function == score_fn || fi.function == max_score_fn {
            let mut is = SiftPbLeafArgs::default();
            is.u[0] = 11; // sift_is_score_expr(n, relid, NULL)
            is.p[0] = n;
            is.u[1] = relid as u64;
            backend::cte_gsets::gsets::op_gsets(&mut is)?;
            return Ok(is.u[0] == 0);
        }
    }
    pg_expr_walk(n, &mut |child| {
        other_score_walk(child, relid, score_fn, max_score_fn)
    })
}

pub fn reads_other_score_rs(root: *mut c_void, relid: u32) -> Result<bool, SiftError> {
    let pi = query::node_fields::scores(root);
    let pair = pg_list_make2(pi.targets, pi.having)?;
    other_score_walk(pair, relid, pi.score, pi.max_score)
}

pub(super) fn source_group_path_rs(
    root: *mut c_void,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    source: *const c_void,
    extra: *mut c_void,
    group_exprs: *mut c_void,
) -> Result<(), SiftError> {
    let oa = pb_op1(backend::cte_gsets::gsets::op_gsets, 12, source.cast_mut())?;
    let rel = oa.p[0];
    let gf = query::guc_flags();
    let max_par = gf.max_workers as i32;

    let res = (|| -> Result<(), SiftError> {
        for attempt in 0..2 {
            let ca = pb_op_run(
                backend::cte_gsets::gsets::op_gsets,
                SiftPbLeafArgs::default()
                    .with_u(&[13, u64::from(attempt == 0)])
                    .with_p(&[
                        root,
                        input_rel,
                        output_rel,
                        source.cast_mut(),
                        rel,
                        extra,
                        group_exprs,
                    ]),
            )?;
            if (ca.u[0] & 1) == 0 {
                break; // bind failed
            }
            let ok = (ca.u[0] & 2) != 0;
            let again = agg_members_again(
                attempt == 0,
                (ca.u[0] & 4) != 0,
                ok,
                (ca.u[0] & 8) != 0,
                (ca.u[0] & 16) != 0,
                (ca.u[0] & 32) != 0,
                (ca.u[0] & 64) != 0,
            );
            if again {
                continue;
            }
            if ok {
                let mut add = SiftPbLeafArgs::default();
                add.u[0] = 14; // add_group_path + optional par_only retry
                add.p[0] = ca.p[0]; // AggPlan *p
                add.p[1] = output_rel;
                add.p[2] = group_exprs;
                add.p[3] = extra;
                add.p[4] = source.cast_mut();
                add.p[5] = rel;
                add.u[1] = u64::from(max_par > 0 && const_keys_as_written_rs(ca.p[0])?);
                backend::cte_gsets::gsets::op_gsets(&mut add)?;
            }
            break;
        }
        Ok(())
    })();
    let mut cl = SiftPbLeafArgs::default();
    cl.u[0] = 15; // sift_agg_source_close
    cl.p[0] = rel;
    cl.p[1] = source.cast_mut();
    let _ = backend::cte_gsets::gsets::op_gsets(&mut cl);
    res
}

fn compile_aggregate_rs(a: &mut SiftPbLeafArgs) -> Result<bool, SiftError> {
    // SAFETY: C trampoline passes 9 pointers in `a.p[7]`.
    let ex = unsafe { core::slice::from_raw_parts(a.p[7].cast::<*mut c_void>(), 9) };
    let group_exprs = group_exprs_of_rs(ex[0])?;
    // SAFETY: `ex[8]` is `List **group_exprs`.
    unsafe { *ex[8].cast::<*mut c_void>() = group_exprs };
    for attempt in 0..2 {
        let mut ca = SiftPbLeafArgs::default();
        ca.u[0] = 16; // compile_once + check members_again inputs
        ca.p[0] = ex[0]; // root
        ca.p[1] = ex[1]; // rel
        ca.p[2] = ex[2]; // out
        ca.p[3] = ex[3]; // ix
        ca.p[4] = ex[4]; // irel
        ca.p[5] = ex[5]; // table
        ca.p[6] = ex[6]; // extra
        ca.p[7] = group_exprs;
        ca.u[1] = u64::from(attempt == 0);
        backend::cte_gsets::gsets::op_gsets(&mut ca)?;
        if (ca.u[0] & 1) == 0 {
            return Ok(false);
        }
        if attempt == 0
            && agg_members_again(
                true,
                (ca.u[0] & 4) != 0,
                true,
                (ca.u[0] & 8) != 0,
                (ca.u[0] & 16) != 0,
                (ca.u[0] & 32) != 0,
                (ca.u[0] & 64) != 0,
            )
        {
            continue;
        }
        let mut wr = SiftPbLeafArgs::default();
        wr.u[0] = 17; // write *spec = p.spec, *scan_tlist = p.scan_tlist
        wr.p[0] = ca.p[0];
        wr.p[1] = ex[7]; // spec_out
        wr.p[2] = a.p[0]; // scan_tlist_out
        backend::cte_gsets::gsets::op_gsets(&mut wr)?;
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn text_qual_rs(p: *mut c_void, ri: *mut c_void) -> Result<bool, SiftError> {
    let lim = query::text_arms() as i32;
    let mut ta = SiftPbLeafArgs::default();
    ta.u[0] = 18; // text_qual(p, ri, lim)
    ta.p[0] = p;
    ta.p[1] = ri;
    ta.i[0] = lim as i64;
    backend::cte_gsets::gsets::op_gsets(&mut ta)?;
    Ok(ta.u[0] != 0)
}

pub(super) fn compile_text_rs(p: *mut c_void) -> Result<bool, SiftError> {
    let ta = pb_op1(backend::cte_gsets::gsets::op_gsets, 19, p)?;
    Ok(ta.u[0] != 0)
}

pub(super) fn compile_aggregate(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let ok = compile_aggregate_rs(a)?;
    a.u[0] = u64::from(ok);
    Ok(())
}

pub(super) fn export_score_col(
    p: *mut c_void,
    e: *mut c_void,
    o: *mut c_void,
) -> Result<u64, SiftError> {
    let sc = pb_op3(backend::cte_gsets::gsets::op_gsets, 20, p, e, o)?;
    Ok(sc.u[0])
}
