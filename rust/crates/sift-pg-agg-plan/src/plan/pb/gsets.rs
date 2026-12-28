use super::backend;
use super::backend::cte_gsets::gsets as group;
use super::backend::query;
use super::rules_cte::const_keys_as_written_rs;
use super::{
    PB_TAG_AGGREF as TAG_AGGREF, PB_TAG_LIST as TAG_LIST, PB_TAG_NULLIF as TAG_NULLIF,
    PB_TAG_QUERY as TAG_QUERY, PB_TAG_RELABEL as TAG_RELABEL, PB_TAG_SUBPLAN as TAG_SUBPLAN,
    list_len, list_nth, node_tag, pg_check_interrupts, pg_expr_mut, pg_expr_walk, pg_list_make3,
    pg_pstrdup,
};
use crate::plan::consts::EXPR_SUBLINK_WORD as EXPR_SUBLINK;
use crate::plan::consts::{
    AGGKIND_NORMAL, CMD_SELECT, F_FLOAT8_INT2, F_FLOAT8_INT4, F_FLOAT8_INT8, F_FLOAT8MUL,
    F_INT2EQ_WORD as F_INT2EQ, F_INT4_INT2, F_INT4EQ_WORD as F_INT4EQ, F_INT8_INT2, F_INT8_INT4,
    F_INT8EQ_WORD as F_INT8EQ, F_NUMERIC_INT2, F_NUMERIC_INT4, F_NUMERIC_INT8,
    PARAM_EXTERN_WORD as PARAM_EXTERN,
};
use crate::plan::consts::{
    TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR, TAG_PARAM, TAG_SUBLINK, TAG_VAR, TAG_WINDOWFUNC,
};
use crate::plan::host::pg;
use crate::plan::pb::core::group_exprs_of_rs;
use crate::plan::pb::leaf::is_widening_int_cast;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::pg::{
    FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPTZOID, VARHDRSZ,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_planner::{
    ArithBound, advice_trunc_unit, agg_members_again, arith_add_sub, arith_const_bound, arith_div,
    arith_mul, int_width_max_abs,
};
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
fn having_disallowed_walk(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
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
pub(super) fn gset_having_safe_rs(q: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let ql = query::query_lists(q.cast_mut());
    let hq = ql.having;
    if hq.is_null() {
        return Ok(true);
    }
    Ok(!(pg::ast_volatile(hq)? != 0) // !contain_volatile_functions
        && !(pg::ast_returns_set(hq)? != 0) // !expression_returns_set
        && !having_disallowed_walk(hq)?)
}
fn unwrap_relabel(mut n: *const sift_abi::PgNode) -> *const sift_abi::PgNode {
    while !n.is_null() && node_tag(n) == TAG_RELABEL {
        let mi = query::node_fields::relabel_arg(n.cast_mut());
        n = mi;
    }
    n
}
fn const_finite_bound(n: *const sift_abi::PgNode) -> Result<Option<(ArithBound, f64)>, SiftError> {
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
                let (finite, number) = backend::run::tail::constant_double(n.cast_mut())?;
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
        let fi = query::tail::op_func_info(n.cast_mut());
        if list_len(fi.args) == 1 && is_widening_int_cast(fi.function, true) {
            return const_finite_bound(list_nth(fi.args, 0));
        }
    }
    Ok(None)
}
fn nullif_zero_arg(
    n: *const sift_abi::PgNode,
    int_mode: bool,
    want_type: u32,
) -> Result<*const sift_abi::PgNode, SiftError> {
    let oi = query::tail::op_func_info(n.cast_mut());
    if list_len(oi.args) != 2 {
        return Ok(ptr::null());
    }
    let f = pg::operator_info(oi.op_or_result_type)?.function;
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
fn bounded_int_expr(
    q: *mut sift_abi::PgNode,
    n: *const sift_abi::PgNode,
) -> Result<Option<ArithBound>, SiftError> {
    let n = unwrap_relabel(n);
    if n.is_null() {
        return Ok(None);
    }
    let et = pg::expression_info(n.cast_mut())?.ty;
    let typid = et as u32;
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
            if group::can_raise(q, n.cast_mut(), triple)? {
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
    q: *mut sift_abi::PgNode,
    n: *const sift_abi::PgNode,
    want_type: u32,
) -> Result<Option<ArithBound>, SiftError> {
    let n = unwrap_relabel(n);
    if n.is_null() {
        return Ok(None);
    }
    let is_f8 = want_type == FLOAT8OID;
    let et = pg::expression_info(n.cast_mut())?.ty;
    if (et as u32) != want_type {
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
            pg::operator_info(oi.op_or_result_type)?.function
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
    n: *mut sift_abi::PgNode,
    q: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    pg_check_interrupts()?;
    if node_tag(n) == TAG_OPEXPR {
        let et = pg::expression_info(n)?.ty;
        let ty = et as u32;
        if (ty == FLOAT8OID || ty == NUMERICOID) && bounded_real_expr(q, n, ty)?.is_some() {
            return Ok(crate::plan::host::pg::null_const(ty as u64, -1, 0)?);
        }
    }
    pg_expr_mut(n, &mut |child| strip_bounded_arith_mut(child, q))
}
pub(super) fn index_advice_rs(
    base: *mut sift_abi::PgNode,
    spec: *const sift_abi::PgNode,
) -> Result<*mut c_char, SiftError> {
    unsafe {
        let sp = &*spec.cast::<CSiftAggSpec>();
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
        let ctx = group::deparse_context(heapoid as u64)?;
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
            let col = *sp.key.add(i as usize);
            if col.derive > 0 || col.jleaf > 0 {
                return Ok(ptr::null_mut());
            }
            let (name, ty) = group::advice_column(base, col.attno as i64)?;
            if name.is_null() {
                return Ok(ptr::null_mut());
            }
            let qname_p = pg::quote_name(name)?.cast::<core::ffi::c_char>();
            let mut src = super::cstr_opt(qname_p).unwrap_or("").to_string();
            let bin = (0..sp.nbins.max(0) as usize)
                .map(|b| sp.bin[b])
                .find(|b| b.key == i);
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
                    return Ok(ptr::null_mut());
                }
            } else {
                push_item(&mut keys, &src);
            }
        }
        for &agg in sift_pg_base::guard::opt_slice(sp.agg, naggs.max(0) as usize) {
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
                let (name, _) = group::advice_column(base, agg.arg.attno as i64)?;
                if name.is_null() {
                    return Ok(ptr::null_mut());
                }
                let qcol_p = pg::quote_name(name)?.cast::<core::ffi::c_char>();
                super::cstr_opt(qcol_p).unwrap_or("").to_string()
            };
            let dist_pref = if is_dist { "DISTINCT " } else { "" };
            push_item(&mut measures, &format!("{fn_name}({dist_pref}{col_str})"));
            if agg.fclause > 0 {
                let (filter, _) = group::deparse_quals(
                    base,
                    list_nth(sp.filter.cast_const().cast(), agg.fclause - 1),
                    ctx,
                    1,
                    true,
                )?;
                if filter.is_null() {
                    return Ok(ptr::null_mut());
                }
                let flt = super::cstr_opt(filter.cast()).unwrap_or("");
                measures.push_str(&format!(" FILTER (WHERE {flt})"));
            }
            if keys.is_empty() && !is_star {
                push_item(&mut keys, &col_str);
            }
        }
        let mut where_clause = String::new();
        if !fact_quals.is_null() {
            let (predicate, column) =
                group::deparse_quals(base, fact_quals.cast(), ctx, u64::from(heapoid), false)?;
            if predicate.is_null() {
                return Ok(ptr::null_mut());
            }
            let pred = super::cstr_opt(predicate.cast()).unwrap_or("");
            where_clause = format!(" WHERE {pred}");
            if keys.is_empty() && !column.is_null() {
                let qn = pg::quote_name(column)?.cast::<core::ffi::c_char>();
                push_item(&mut keys, super::cstr_opt(qn).unwrap_or(""));
            }
        }
        if keys.is_empty() {
            return Ok(ptr::null_mut());
        }
        let qheap = {
            let qr = pg::qualified_name(heapoid as u64)?;
            super::cstr_opt(qr.cast()).unwrap_or("").to_string()
        };
        let meas_s = if naggs == 0 {
            "count(*)"
        } else {
            measures.as_str()
        };
        let qmeas = {
            let ql = pg::literal(meas_s.as_ptr().cast_mut().cast(), meas_s.len() as u64)?;
            super::cstr_opt(ql.cast()).unwrap_or("").to_string()
        };
        let opts = if is_index {
            let qr = pg::qualified_name(base_oid as u64)?;
            let qbase = super::cstr_opt(qr.cast()).unwrap_or("");
            let ql = pg::literal(qbase.as_ptr().cast_mut().cast(), qbase.len() as u64)?;
            format!(", base = {}", super::cstr_opt(ql.cast()).unwrap_or(""))
        } else {
            String::new()
        };
        let full = format!(
            "CREATE INDEX ON {qheap} USING sift_preagg ({keys}) WITH (measures = {qmeas}{opts}){where_clause}"
        );
        pg_pstrdup(&full)
    }
}
pub(super) fn scope_index_advice_rs(
    p: *const sift_abi::PgNode,
    dim: *mut sift_abi::PgNode,
    fact: i16,
    member: i16,
) -> Result<(), SiftError> {
    group::scope_advice(p.cast_mut(), dim, fact as i64, member as i64)
}
fn asked_walk(n: *mut sift_abi::PgNode, asked: &mut i32) -> Result<bool, SiftError> {
    if n.is_null() || node_tag(n) == TAG_QUERY {
        return Ok(false);
    }
    let tag = node_tag(n);
    if tag == TAG_LIST && list_len(n) > 0 && node_tag(list_nth(n, 0)) == TAG_CONST {
        return Ok(false);
    }
    if tag == TAG_SUBLINK {
        let mi = query::node_fields::sublink(n);
        if mi.kind != EXPR_SUBLINK || !crate::ile::safety_pred::query_one_row_impl(mi.query)? {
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
fn same_for_every_row(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let mut asked = 0;
    if asked_walk(n, &mut asked)? || asked <= 0 {
        return Ok(false);
    }
    if (pg::ast_vars_at_level(n,0)? != 0) // contain_vars_of_level(n, 0)
        || (pg::ast_aggs_at_level(n,0)? != 0) // contain_aggs_of_level(n, 0)
        || (pg::ast_volatile(n)? != 0)
    {
        return Ok(false);
    }
    Ok(!crate::ile::safety_pred::node_may_raise_impl(n)?)
}
fn bounded_column(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if node_tag(n) != TAG_VAR {
        return Ok(false);
    }
    let et = pg::expression_info(n)?.ty;
    if (et as u32) != NUMERICOID {
        return Ok(false);
    }
    let tm = pg::expression_info(n)?.typmod;
    Ok(tm >= i64::from(VARHDRSZ))
}
fn bounded_numeric(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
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
            let ti = query::tail::tle_info(list_nth(ql.targets.cast(), 0));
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
fn factor_mut(
    n: *mut sift_abi::PgNode,
    changed: &mut bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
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
                let _ex = pg::ast_set_op(mul)?;
                let oi = query::tail::op_func_info(mul);
                if oi.function == F_NUMERIC_MUL {
                    let l = list_nth(oi.args, 0);
                    let r = list_nth(oi.args, 1);
                    if bounded_numeric(l)? && bounded_numeric(r)? {
                        let col = if same_for_every_row(r)? && (pg::ast_vars_at_level(l, 0)? != 0) {
                            l
                        } else if same_for_every_row(l)? && (pg::ast_vars_at_level(r, 0)? != 0) {
                            r
                        } else {
                            ptr::null_mut()
                        };
                        if !col.is_null() {
                            *changed = true;
                            let fac = if col == l { r } else { l };
                            return group::factor_sum(n, mul, col, fac, col == l);
                        }
                    }
                }
            }
        }
    }
    pg_expr_mut(n, &mut |child| factor_mut(child, changed))
}
pub fn factor_constants_rs(q: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let qi = query::query_info(q);
    if qi.command != CMD_SELECT || (qi.flags & 1) == 0 {
        return Ok(false);
    }
    let ql = query::query_lists(q);
    let mut changed = false;
    let new_tl = factor_mut(ql.targets.cast(), &mut changed)?;
    let new_hq = factor_mut(ql.having, &mut changed)?;
    query::node_fields::set_targets(q, new_tl, new_hq);
    Ok(changed)
}
fn other_score_walk(
    n: *mut sift_abi::PgNode,
    relid: u32,
    score_fn: u64,
    max_score_fn: u64,
) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    struct OtherScoreVisitor {
        relid: u32,
        score_fn: u64,
        max_score_fn: u64,
    }
    impl crate::plan::cte::tree_walk::WalkVisitor for OtherScoreVisitor {
        #[inline(always)]
        fn visit(&mut self, node: u64) -> Result<crate::plan::cte::tree_walk::WalkCtrl, SiftError> {
            let p = crate::plan::join::pg::p_u64::<c_void>(node);
            let ast =
                sift_pg_sys::pg_ap_tags(crate::plan::host::client::read::node_tag(p) as i32)[0];
            self.visit_tagged(node, ast)
        }

        #[inline(always)]
        fn visit_tagged(
            &mut self,
            node: u64,
            ast: u8,
        ) -> Result<crate::plan::cte::tree_walk::WalkCtrl, SiftError> {
            if ast == 10 {
                let p = crate::plan::join::pg::p_u64::<c_void>(node);
                let fid = crate::plan::host::client::read::func_id(p);
                if fid == self.score_fn || fid == self.max_score_fn {
                    return Ok(if !group::is_score(p.cast(), u64::from(self.relid))? {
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
        crate::plan::join::pg::u64_p(n),
        None,
        0,
        true,
        OtherScoreVisitor {
            relid,
            score_fn,
            max_score_fn,
        },
    )
}
pub fn reads_other_score_rs(
    root: *mut sift_abi::HostPlannerInfo,
    relid: u32,
) -> Result<bool, SiftError> {
    let pi = query::node_fields::scores(root.cast());
    if pi.score == 0 && pi.max_score == 0 {
        return Ok(false);
    }
    Ok(other_score_walk(pi.targets, relid, pi.score, pi.max_score)?
        || other_score_walk(pi.having, relid, pi.score, pi.max_score)?)
}
pub(super) fn source_group_path_rs(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    source: *const sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
    group_exprs: *mut sift_abi::PgList,
) -> Result<(), SiftError> {
    let source = source.cast_mut();
    let rel = group::open_source(source)?;
    let group = group::GroupPlan {
        root,
        input: input_rel,
        output: output_rel,
        extra,
        expressions: group_exprs.cast(),
    };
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
                group::add_path(
                    &group,
                    plan,
                    source,
                    rel,
                    max_par > 0 && const_keys_as_written_rs(plan)?,
                )?;
            }
            break;
        }
        Ok(())
    })();
    let _ = group::close_source(rel, source);
    res
}
pub(crate) struct CompileAggregateRsArgs {
    pub(crate) root: *mut sift_abi::HostPlannerInfo,
    pub(crate) input: *mut sift_abi::PgNode,
    pub(crate) output: *mut sift_abi::PgNode,
    pub(crate) index: *mut sift_abi::PgNode,
    pub(crate) input_rel: *mut sift_abi::HostRelOptInfo,
    pub(crate) table: *mut sift_abi::PgNode,
    pub(crate) extra: *mut sift_abi::PgNode,
    pub(crate) spec: *mut sift_abi::PgNode,
    pub(crate) target_list: *mut sift_abi::PgNode,
    pub(crate) expressions: *mut sift_abi::PgNode,
}
pub(super) fn compile_aggregate_rs(
    CompileAggregateRsArgs {
        root,
        input,
        output,
        index,
        input_rel,
        table,
        extra,
        spec,
        target_list,
        expressions,
    }: CompileAggregateRsArgs,
) -> Result<bool, SiftError> {
    let group_exprs = group_exprs_of_rs(root)?;
    unsafe { *expressions.cast::<*mut sift_abi::PgList>() = group_exprs.cast() };
    for attempt in 0..2 {
        let group = group::GroupPlan {
            root,
            input: input.cast(),
            output: output.cast(),
            extra,
            expressions: group_exprs,
        };
        let (plan, flags) =
            group::compile_head(&group, attempt == 0, index, input_rel.cast(), table)?;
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
pub(super) fn text_qual_rs(
    p: *mut sift_abi::PgNode,
    ri: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let lim = query::text_arms() as i32;
    group::text_qual(p, ri, lim as i64)
}
pub(super) use group::compile_text as compile_text_rs;
pub(super) use group::score_column as export_score_col;
