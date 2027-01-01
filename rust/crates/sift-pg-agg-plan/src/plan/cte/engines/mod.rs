#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::cte::leaf;
mod rewrite_ast;
use super::leaf::{
    FD_FE_ARGS, FD_OPER_ARGS, FD_Q_CTES, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_RTABLE, FD_Q_SCLAUSE, FD_Q_SETOPS,
    FD_Q_TLIST, FD_TE_EXPR, FD_VAR_NULLING, child, node_list,
};
use crate::plan::bridge::pg_ast::{PgCteHost, pg_list_from};
use crate::plan::cte::fold::fold_expression;
use crate::plan::cte::hoist::is_jsonb_srf_oid_rs;
use crate::plan::cte::leaf::{
    F_DATE_TIMESTAMP, F_GENERATE_SERIES_INT4_INT4, F_GENERATE_SERIES_INT4_INT4_INT4, F_GENERATE_SERIES_INT8_INT8,
    F_GENERATE_SERIES_INT8_INT8_INT8, F_GENERATE_SERIES_NUMERIC_NUMERIC, F_GENERATE_SERIES_NUMERIC_NUMERIC_NUMERIC,
    F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL, F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL, FD_CTE_NAME,
    FD_CTE_QUERY, FD_CTE_REC, FD_CTE_REFCOUNT, FD_CTEST_COLL, FD_CTEST_TYPID, FD_CTEST_TYPMOD, FD_FE_COLLID,
    FD_FE_RETSET, FD_FE_RETTYPE, FD_FROM_LIST, FD_FROM_QUALS, FD_JOIN_ALIAS, FD_JOIN_LARG, FD_JOIN_QUALS, FD_JOIN_RARG,
    FD_JOIN_RTI, FD_JOIN_TYPE, FD_JOIN_USING, FD_NTEST_ARG, FD_NTEST_ISROW, FD_NTEST_TYPE, FD_OPER_RETSET,
    FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_FUNCS, FD_RTE_GROUPEXPRS, FD_RTE_LATERAL, FD_RTE_SEC_BARRIER,
    FD_RTE_SEC_QUALS, FD_RTE_SELF_REF, FD_RTE_SUBQUERY, FD_RTE_VALUES, FD_RTF_EXPR, FD_SET_COMBINE_ALL,
    FD_SET_COMBINE_LARG, FD_SET_COMBINE_OP, FD_SET_COMBINE_RARG, NK_CONST, NK_DISTINCT, NK_FROM, NK_FUNC, NK_JOIN,
    NK_LIST, NK_NULLTEST, NK_OP, NK_QUERY, NK_RELABEL, NK_RTE, NK_RTR, NK_SETOP, NK_SUBLINK, NK_VAR, PG_CMD_SELECT,
    PG_JOIN_FULL, PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_LIMIT_COUNT, PG_NTEST_IS_NOT_NULL, PG_NTEST_IS_NULL,
    PG_RTE_CTE, PG_RTE_FUNCTION, PG_RTE_GROUP, PG_RTE_RELATION, PG_RTE_SUBQUERY, PG_RTE_VALUES, PG_SET_COMBINE_UNION,
    PL_FIRST_NORMAL_OID, fd_get, fd_ptr, fd_set, node_tags, p_bms_free, p_bms_member, p_bms_members, p_lappend,
    p_list_free, p_list_len, p_list_nth, p_list_nth_oid, pg_is_18_plus,
};
use crate::plan::cte::tree::{
    WalkCtrl, fold_values_expr, mutate, planner_replaces, series_subst_mutator, unwrap_relabel, visit_nodes,
};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{cte, pg};
pub(crate) use checks::resolve_values as resolve_values_rtes_rs;
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::BOOLOID;
use sift_host::SiftError;
use sift_plan_ir::cte::props_driver::{
    SPINE_NONEMPTY, run_rel_unnullable_in_from, run_series_eval_fn, run_series_nonempty_ex,
};
use sift_plan_ir::cte::read_eval_driver::run_cte_inlined;
use sift_plan_ir::query::records::{
    ConstHead, FuncHead, JoinHead, NodeInfo, OpHead, QueryHead, QueryTail, RteHead, TleHead, VarHead,
};
use sift_vec::cte_plan::series_engine::{SeriesEval, SeriesExt, SeriesInterval};

use sift_vec::cte_plan::pg::PgAstHost;
use sift_vec::cte_plan::series_engine::{
    run_resolve_rte_values_rows, run_series_column_ref, run_series_multi_ok, run_values_query_inspect,
};
pub(super) fn pack_qflags_rs(q: NodeOpt<'_>) -> u64 {
    let q = q.as_ptr();
    let query = crate::pg::planner_node(&q);
    if q.is_null() {
        return 0;
    }
    let jt = read::query_jointree(query);
    let fl = if !jt.is_null() {
        read::from_list(crate::pg::planner_node(&jt.cast())).cast::<c_void>()
    } else {
        ptr::null_mut()
    };
    let f0 = if p_list_len(fl.cast()) == 1 { p_list_nth(fl.cast(), 0).cast::<c_void>() } else { ptr::null_mut() };
    let rt = read::query_rtable(query).cast::<c_void>();
    let rlen = p_list_len(rt.cast());
    let rti0 = if !f0.is_null() && node_tags(f0.cast()).1 == NK_RTR {
        read::range_index(crate::pg::planner_node(&f0.cast())) as usize
    } else {
        0
    };
    let f0_fn = rti0 >= 1
        && rti0 <= rlen
        && read::rte_kind(crate::pg::planner_node(&p_list_nth(rt.cast(), rti0 - 1).cast())) == PG_RTE_FUNCTION;
    let jq = if !jt.is_null() { read::from_quals(crate::pg::planner_node(&jt.cast())) } else { ptr::null_mut() };
    let flags_arr = [
        read::query_command_type(query) == PG_CMD_SELECT,
        !read::query_set_operations(query).is_null(),
        !read::query_limit_count(query).is_null(),
        !read::query_limit_offset(query).is_null(),
        !read::query_having_qual(query).is_null(),
        !jt.is_null(),
        !jq.is_null(),
        read::query_has_aggs(query) != 0,
        !read::query_group_clause(query).is_null(),
        !read::query_grouping_sets(query).is_null(),
        read::query_has_window_funcs(query) != 0,
        !read::query_distinct_clause(query).is_null(),
        read::query_has_sub_links(query) != 0,
        !read::query_row_marks(query).is_null(),
        read::query_has_target_srfs(query) != 0,
        !read::query_cte_list(query).is_null(),
        !read::query_sort_clause(query).is_null(),
        read::query_has_modifying_cte(query) != 0,
        read::query_has_row_security(query) != 0,
        !jt.is_null() && fl.is_null(),
        !f0.is_null(),
        rti0 != 0,
        !f0.is_null() && node_tags(f0.cast()).1 == NK_JOIN,
        f0_fn,
        rlen == 0,
        rlen == 1,
        rlen == 3,
        !jq.is_null() && node_tags(jq.cast()).1 == NK_CONST,
        read::query_limit_option(query) == PG_LIMIT_COUNT,
        rlen == 1 && rti0 == 1 && f0_fn,
    ];
    let mut packed = 0u64;
    for (sh, cond) in flags_arr.into_iter().enumerate() {
        packed |= u64::from(cond) << sh;
    }
    packed
}
pub(super) fn rewrite_tag(node: NodeOpt<'_>, strip: bool) -> Result<NodeInfo<NodeOpt<'_>>, SiftError> {
    let current = if strip { unwrap_relabel(node) } else { node };
    let n = current.as_ptr();
    if n.is_null() {
        return Ok(NodeInfo::default());
    }
    if expressions::is_not(current)? != 0 {
        return Ok(NodeInfo { tag: 14, node: expressions::not_arg(current)? });
    }
    let tag = match node_tags(n).1 {
        NK_QUERY => 1,
        NK_RTE => 2,
        NK_VAR => 3,
        NK_CONST => 4,
        NK_RELABEL => 5,
        NK_FROM => 6,
        NK_JOIN => 7,
        NK_RTR => 8,
        NK_SETOP => 9,
        NK_OP => 10,
        NK_NULLTEST => 11,
        NK_FUNC => 12,
        NK_DISTINCT => 13,
        NK_SUBLINK => 15,
        NK_LIST => 16,
        _ => 17,
    };
    Ok(NodeInfo { tag, node: current })
}
pub(super) fn query_head(q: NodeOpt<'_>) -> QueryHead<NodeOpt<'_>> {
    QueryHead {
        flags: pack_qflags_rs(q),
        rtable: child(q, FD_Q_RTABLE),
        jointree: child(q, FD_Q_JOINTREE),
        tlist: child(q, FD_Q_TLIST),
    }
}
pub(super) fn query_tail(q: NodeOpt<'_>) -> QueryTail<NodeOpt<'_>> {
    QueryTail {
        setops: child(q, FD_Q_SETOPS),
        ctes: child(q, FD_Q_CTES),
        having: child(q, FD_Q_HAVING),
        sort: child(q, FD_Q_SCLAUSE),
    }
}
pub(super) fn rewrite_rte(rte: NodeOpt<'_>) -> RteHead<NodeOpt<'_>> {
    let a = rte.as_ptr();
    let kind = match read::rte_kind(crate::pg::planner_node(&a)) {
        PG_RTE_VALUES => 1,
        PG_RTE_SUBQUERY => 2,
        PG_RTE_CTE => 3,
        PG_RTE_FUNCTION => 4,
        PG_RTE_RELATION => 5,
        PG_RTE_GROUP if pg_is_18_plus() => 6,
        _ => 0,
    };
    let flags = u64::from(kind)
        | (u64::from(fd_get(a, FD_RTE_LATERAL) != 0) << 4)
        | (u64::from(fd_get(a, FD_RTE_SEC_QUALS) != 0) << 5)
        | (u64::from(fd_get(a, FD_RTE_SELF_REF) != 0) << 6)
        | (u64::from(!fd_ptr(a, FD_RTE_VALUES).is_null()) << 7)
        | (u64::from(fd_get(a, FD_RTE_SEC_BARRIER) != 0) << 8);
    let payload = match kind {
        2 => FD_RTE_SUBQUERY,
        1 => FD_RTE_VALUES,
        4 => FD_RTE_FUNCS,
        6 => FD_RTE_GROUPEXPRS,
        _ => FD_RTE_CTENAME,
    };
    let ctelevelsup = fd_get(a, FD_RTE_CTE_LVL) as u32;
    RteHead { kind, flags, payload: child(rte, payload), ctelevelsup, node: rte }
}
pub(super) fn rewrite_join(join: NodeOpt<'_>) -> JoinHead<NodeOpt<'_>> {
    let kind = match fd_get(join.as_ptr(), FD_JOIN_TYPE) {
        PG_JOIN_INNER => 0,
        PG_JOIN_LEFT => 1,
        PG_JOIN_FULL => 2,
        PG_JOIN_RIGHT => 3,
        _ => 4,
    };
    let [larg, rarg, quals] = [FD_JOIN_LARG, FD_JOIN_RARG, FD_JOIN_QUALS].map(|field| child(join, field));
    JoinHead { kind, larg, rarg, quals }
}
pub(super) fn rewrite_const(node: NodeOpt<'_>) -> ConstHead {
    let a = node.as_ptr();
    let constant = crate::pg::planner_node(&a);
    let is_null = read::const_isnull(constant) != 0;
    let typid = read::const_type(constant) as u32;
    let datum = read::const_value(constant);
    ConstHead { is_null, typid, datum, is_true: !is_null && typid == BOOLOID && datum != 0 }
}
pub(super) fn target_head(target: NodeOpt<'_>) -> TleHead<NodeOpt<'_>> {
    let a = target.as_ptr();
    let typed_a = crate::pg::planner_node(&a);
    TleHead {
        expr: child(target, FD_TE_EXPR),
        resno: read::tle_resno(typed_a) as i16,
        resjunk: read::tle_resjunk(typed_a) != 0,
        sortgroupref: read::tle_sortgroupref(typed_a) as u32,
    }
}
pub(super) fn var_head(var: NodeOpt<'_>) -> VarHead<NodeOpt<'_>> {
    let a = var.as_ptr();
    VarHead {
        varno: read::var_no(a) as u32,
        attno: read::var_attno(a) as i16,
        levelsup: read::var_levelsup(a) as u32,
        nullingrels: child(var, FD_VAR_NULLING),
    }
}
pub(super) fn rewrite_operator(node: NodeOpt<'_>) -> Result<OpHead<NodeOpt<'_>>, SiftError> {
    let args = child(node, FD_OPER_ARGS);
    let cells = node_list(args);
    let opno = read::op_no(node.as_ptr()) as u32;
    let hashjoin = cells.len() == 2 && {
        let t0 = expressions::expression_info(cells.get(0))?[0];
        (cte::operator_flags(u64::from(opno), t0)? & 2) != 0
    };
    Ok(OpHead { args, opno, builtin: opno < PL_FIRST_NORMAL_OID, hashjoin })
}
pub(super) fn rewrite_function(node: NodeOpt<'_>) -> Result<FuncHead<NodeOpt<'_>>, SiftError> {
    let funcid = read::func_id(crate::pg::tagged(node).and_then(|node| node.cast())) as u32;
    Ok(FuncHead {
        args: child(node, FD_FE_ARGS),
        funcid,
        retset: fd_get(node.as_ptr(), FD_FE_RETSET) != 0,
        jsonb_srf: is_jsonb_srf_oid_rs(funcid)?,
    })
}
mod ast;
#[derive(Default)]
struct SeriesHost<'pg> {
    cte: PgCteHost<'pg>,
}
impl<'pg> PgAstHost for SeriesHost<'pg> {
    type Error = SiftError;
    type Node = NodeOpt<'pg>;
    fn ast(&self) -> &impl sift_plan_ir::query::reader::NodeReader<Error = SiftError, Node = NodeOpt<'pg>> {
        &self.cte
    }
}
/// The order of a series step against the stop, and the stepped value.
fn series_step<'pg>(
    flags: u64,
    temporal: i64,
    [start, stop, step]: [NodeOpt<'pg>; 3],
) -> Result<Option<(i32, NodeOpt<'pg>)>, SiftError> {
    let r = pg::evaluate_step(flags, temporal, start.as_ptr(), stop.as_ptr(), step.as_ptr())?;
    // SAFETY: a successful step returns a constant built in the planner context.
    Ok((r.ok != 0).then(|| (r.comparison as i32, unsafe { borrow_node(r.node) })))
}
impl<'pg> SeriesExt for SeriesHost<'pg> {
    fn find_srf(&self, expr: NodeOpt<'pg>) -> Result<(u32, NodeOpt<'pg>, bool), SiftError> {
        let (mut count, mut series, mut bad) = (0u32, None, false);
        visit_nodes(expr, None, |n, k| {
            if bad {
                return Ok(WalkCtrl::Stop);
            }
            if k == NK_QUERY || (k == NK_OP && fd_get(n.as_ptr(), FD_OPER_RETSET) != 0) {
                bad = true;
                return Ok(WalkCtrl::Stop);
            }
            if k == NK_FUNC && fd_get(n.as_ptr(), FD_FE_RETSET) != 0 {
                let na = node_list(child(n, FD_FE_ARGS)).len();
                let id = read::func_id(crate::pg::tagged(n).and_then(|node| node.cast())) as u32;
                let ok = (na == 2
                    && matches!(
                        id,
                        F_GENERATE_SERIES_INT4_INT4 | F_GENERATE_SERIES_INT8_INT8 | F_GENERATE_SERIES_NUMERIC_NUMERIC
                    ))
                    || (na == 3
                        && matches!(
                            id,
                            F_GENERATE_SERIES_INT4_INT4_INT4
                                | F_GENERATE_SERIES_INT8_INT8_INT8
                                | F_GENERATE_SERIES_NUMERIC_NUMERIC_NUMERIC
                                | F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL
                                | F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL
                        ));
                count += 1;
                if count > 1 || !ok {
                    bad = true;
                    return Ok(WalkCtrl::Stop);
                }
                series = n;
            }
            Ok(WalkCtrl::Recurse)
        })?;
        Ok((count, series, bad))
    }
    fn substitute_row(
        &self,
        expr: NodeOpt<'pg>,
        row: NodeOpt<'pg>,
        rti: i32,
    ) -> Result<Option<NodeOpt<'pg>>, SiftError> {
        let mut ok = true;
        let cells = node_list(row);
        let substituted = mutate(expr, None, |n| {
            if !ok {
                return Ok(Some(None));
            }
            let a = n.as_ptr();
            if node_tags(a).1 != NK_VAR {
                return Ok(None);
            }
            let att = read::var_attno(a) as i32;
            if read::var_levelsup(a) != 0 || read::var_no(a) as i32 != rti || att < 1 || att > cells.len() as i32 {
                ok = false;
                return Ok(Some(None));
            }
            Ok(Some(expressions::copy_node(cells.get((att - 1) as usize))?))
        })?;
        Ok(ok.then_some(substituted))
    }
    fn replace_node(
        &self,
        expr: NodeOpt<'pg>,
        old: NodeOpt<'pg>,
        new: NodeOpt<'pg>,
    ) -> Result<NodeOpt<'pg>, SiftError> {
        mutate(expr, None, |n| if n == old { Ok(Some(expressions::copy_node(new)?)) } else { Ok(None) })
    }
    fn fold_values(&self, expr: NodeOpt<'pg>) -> Result<Option<NodeOpt<'pg>>, SiftError> {
        fold_values_expr(expr)
    }
    fn case_test(&self, call: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        let ct = expressions::new_case_test()?;
        fd_set(ct.as_ptr(), FD_CTEST_TYPID, fd_get(call.as_ptr(), FD_FE_RETTYPE));
        fd_set(ct.as_ptr(), FD_CTEST_TYPMOD, (-1i32) as i64 as u64);
        fd_set(ct.as_ptr(), FD_CTEST_COLL, fd_get(call.as_ptr(), FD_FE_COLLID));
        Ok(ct)
    }
    fn series_kind(&self, funcid: u32) -> Result<u64, SiftError> {
        Ok(match funcid {
            F_GENERATE_SERIES_INT4_INT4 | F_GENERATE_SERIES_INT4_INT4_INT4 => 1,
            F_GENERATE_SERIES_INT8_INT8 | F_GENERATE_SERIES_INT8_INT8_INT8 => 2,
            F_GENERATE_SERIES_NUMERIC_NUMERIC | F_GENERATE_SERIES_NUMERIC_NUMERIC_NUMERIC => 3,
            F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL => 4,
            F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL => 5,
            _ => 0,
        })
    }
    fn numeric_series(
        &self,
        start: NodeOpt<'pg>,
        stop: NodeOpt<'pg>,
        step: NodeOpt<'pg>,
    ) -> Result<(bool, i32, i32), SiftError> {
        let f0 = pg::constant_value(start.as_ptr(), 0)?.finite != 0;
        let f1 = pg::constant_value(stop.as_ptr(), 0)?.finite != 0;
        let f2 = step.is_none() || pg::constant_value(step.as_ptr(), 0)?.finite != 0;
        if !(f0 && f1 && f2) {
            return Ok((true, 1, 0));
        }
        use read::const_value;
        let [a, b, c] = [start, stop, step].map(|n| const_value(crate::pg::tagged(n).and_then(|node| node.cast())));
        let sign = if step.is_none() { 1 } else { pg::numeric_compare(c, 0, 0)? as i32 };
        Ok((false, sign, pg::numeric_compare(a, b, 0)? as i32))
    }
    fn time_series(
        &self,
        start: NodeOpt<'pg>,
        stop: NodeOpt<'pg>,
        step: NodeOpt<'pg>,
    ) -> Result<SeriesInterval, SiftError> {
        let i0 = pg::constant_value(start.as_ptr(), 0)?;
        let i1 = pg::constant_value(stop.as_ptr(), 0)?;
        let i2 = pg::constant_value(step.as_ptr(), 0)?;
        let not_finite = i0.finite == 0 || i1.finite == 0 || i2.finite == 0;
        Ok(SeriesInterval {
            not_finite,
            month: (i2.months_days >> 32) as i32,
            day: i2.months_days as i32,
            step_sign: if not_finite { 0 } else { i2.date_or_sign as i32 },
            time: i2.time as i64,
        })
    }
    fn numeric_second(
        &self,
        start: NodeOpt<'pg>,
        stop: NodeOpt<'pg>,
        step: NodeOpt<'pg>,
        need_multi: bool,
    ) -> Result<Option<(i32, NodeOpt<'pg>)>, SiftError> {
        series_step(u64::from(need_multi), 0, [start, stop, step])
    }
    fn time_second(
        &self,
        start: NodeOpt<'pg>,
        stop: NodeOpt<'pg>,
        step: NodeOpt<'pg>,
        need_multi: bool,
        without_zone: bool,
    ) -> Result<Option<(i32, NodeOpt<'pg>)>, SiftError> {
        series_step(u64::from(need_multi) | (u64::from(without_zone) << 1), 1, [start, stop, step])
    }
    fn int_const(&self, typid: u32, value: i64, int4: bool) -> Result<NodeOpt<'pg>, SiftError> {
        expressions::make_const(u64::from(typid), u64::from(int4), value as u64)
    }
    fn fold_target(
        &self,
        target: NodeOpt<'pg>,
        rows: NodeOpt<'pg>,
        rti: i32,
        keep_varno: i32,
    ) -> Result<Option<NodeOpt<'pg>>, SiftError> {
        if target.is_none() || read::tle_resjunk(crate::pg::tagged(target).and_then(|node| node.cast())) != 0 {
            return Ok(None);
        }
        let cells = node_list(rows);
        let row = if cells.len() == 1 { cells.get(0) } else { None };
        let expr = match row {
            None => Some(expr_of(target)),
            Some(_) => series_subst_mutator(expr_of(target), rti as u32, keep_varno as u32, 0, None, None, row)?,
        };
        let Some(expr) = expr else { return Ok(None) };
        let (ok, folded) = fold_expression(expr, 2, 0)?;
        Ok(ok.then_some(folded))
    }
    fn eval_series(
        &self,
        call: NodeOpt<'pg>,
        row: NodeOpt<'pg>,
        rti: i32,
        sample: bool,
    ) -> Result<SeriesEval<NodeOpt<'pg>>, SiftError> {
        let mut host = PgCteHost::default();
        let (res, _) =
            run_series_eval_fn(&mut host, call, rti as u32, row, 0, None, None, sample, sample, false, false)?;
        Ok(SeriesEval { ok: res.ok, multi: res.multi, first: res.c0, second: res.c1, clean_empty: res.clean_empty })
    }
    fn eval_series_at(
        &self,
        expr: NodeOpt<'pg>,
        row: NodeOpt<'pg>,
        rti: i32,
        fn_varno: i32,
        call: NodeOpt<'pg>,
        value: NodeOpt<'pg>,
    ) -> Result<Option<NodeOpt<'pg>>, SiftError> {
        let mut host = PgCteHost::default();
        let (res, substituted) = run_series_eval_fn(
            &mut host,
            expr,
            rti as u32,
            row,
            fn_varno as u32,
            call,
            value,
            false,
            false,
            false,
            true,
        )?;
        Ok(res.ok.then_some(substituted))
    }
    fn date_timestamp_fn(&self, funcid: u32) -> Result<bool, SiftError> {
        Ok(funcid == F_DATE_TIMESTAMP)
    }
}
fn expr_of(target: NodeOpt<'_>) -> NodeOpt<'_> {
    child(target, FD_TE_EXPR)
}
pub fn run_resolve_rte_values_rows_rs<'pg>(
    q: NodeOpt<'pg>,
    rte: NodeOpt<'pg>,
    outer: &[NodeOpt<'pg>],
    depth: i32,
) -> Result<NodeOpt<'pg>, SiftError> {
    run_resolve_rte_values_rows(&mut SeriesHost::default(), q, rte, outer, depth)
}
pub fn run_target_series_nonempty_ex_rs<'pg>(
    q: NodeOpt<'pg>,
    outer: &[NodeOpt<'pg>],
    proof: u8,
    tracked: &[i32],
) -> Result<bool, SiftError> {
    let need_multi = proof != SPINE_NONEMPTY;
    let tracked = if need_multi { tracked } else { &[] };
    let (ne, _, m) = run_values_query_inspect(&mut SeriesHost::default(), q, outer, tracked, need_multi, proof == 2)?;
    Ok(ne && (!need_multi || m))
}
pub fn run_target_series_nonempty_direct<'pg>(q: NodeOpt<'pg>, outer: &[NodeOpt<'pg>]) -> Result<bool, SiftError> {
    run_target_series_nonempty_ex_rs(q, outer, SPINE_NONEMPTY, &[])
}
pub fn run_values_query_quiet_direct<'pg>(q: NodeOpt<'pg>, outer: &[NodeOpt<'pg>]) -> Result<bool, SiftError> {
    let (_, quiet, _) = run_values_query_inspect(&mut SeriesHost::default(), q, outer, &[], false, false)?;
    Ok(quiet)
}
pub fn run_series_nonempty_direct<'pg>(
    host: &mut PgCteHost<'pg>,
    q: NodeOpt<'pg>,
    outer: &[NodeOpt<'pg>],
) -> Result<bool, SiftError> {
    let outer = pg_list_from(outer.iter().copied())?;
    let ok = run_series_nonempty_ex(host, q, outer, SPINE_NONEMPTY, None)?;
    p_list_free(outer.as_ptr());
    Ok(ok)
}
pub fn run_series_column_ref_rs<'pg>(
    q: NodeOpt<'pg>,
    r1: u32,
    r2: u32,
    values_lists: NodeOpt<'pg>,
    tracked_bms: NodeOpt<'pg>,
) -> Result<bool, SiftError> {
    if q.is_none() {
        return Ok(false);
    }
    let tr: Vec<i32> = p_bms_members(tracked_bms).into_iter().map(|x| x as i32).collect();
    run_series_column_ref(&mut SeriesHost::default(), q, r1 as i32, r2 as i32, values_lists, &tr)
}
pub fn run_series_multi_ok_rs<'pg>(
    rq: NodeOpt<'pg>,
    values_lists: NodeOpt<'pg>,
    rti: u32,
    fn_varno: u32,
    fn_ptr: NodeOpt<'pg>,
    rtf: NodeOpt<'pg>,
    tracked_bms: NodeOpt<'pg>,
) -> Result<bool, SiftError> {
    if rq.is_none() || values_lists.is_none() {
        return Ok(false);
    }
    let tracked: Vec<i32> = p_bms_members(tracked_bms).into_iter().map(|member| member as i32).collect();
    let (relation, function) = (rti as i32, fn_varno as i32);
    let mut host = SeriesHost::default();
    run_series_multi_ok(&mut host, rq, values_lists, relation, function, fn_ptr, rtf, &tracked)
}
pub use crate::plan::cte::left::*;
pub use crate::plan::cte::read::*;

use sift_pg_base::pg::borrow::PgRefOpt;
