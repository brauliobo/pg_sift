#![cfg(feature = "host-pg")]
use crate::pg::{NodeOpt, borrow_node, opt_abi, planner_node};
use crate::plan::cte::leaf;
use crate::plan::fields::{child, field, list_node, required, set_fields, set_node, typed};
use sift_pg_sys::pg as sys;
mod rewrite_ast;
use super::leaf::node_list;
use crate::plan::bridge::pg_ast::{PgCteHost, pg_list_from};
use crate::plan::cte::fold::fold_expression;
use crate::plan::cte::hoist::is_jsonb_srf_oid_rs;
use crate::plan::cte::leaf::{
    F_DATE_TIMESTAMP, F_GENERATE_SERIES_INT4_INT4, F_GENERATE_SERIES_INT4_INT4_INT4, F_GENERATE_SERIES_INT8_INT8,
    F_GENERATE_SERIES_INT8_INT8_INT8, F_GENERATE_SERIES_NUMERIC_NUMERIC, F_GENERATE_SERIES_NUMERIC_NUMERIC_NUMERIC,
    F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL, F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL, NK_CONST,
    NK_DISTINCT, NK_FROM, NK_FUNC, NK_JOIN, NK_LIST, NK_NULLTEST, NK_OP, NK_QUERY, NK_RELABEL, NK_RTE, NK_RTR,
    NK_SETOP, NK_SUBLINK, NK_VAR, PG_CMD_SELECT, PG_JOIN_FULL, PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT,
    PG_LIMIT_COUNT, PG_NTEST_IS_NOT_NULL, PG_NTEST_IS_NULL, PG_RTE_CTE, PG_RTE_FUNCTION, PG_RTE_GROUP, PG_RTE_RELATION,
    PG_RTE_SUBQUERY, PG_RTE_VALUES, PG_SET_COMBINE_UNION, PL_FIRST_NORMAL_OID, node_tags, p_bms_free, p_bms_member,
    p_bms_members, p_lappend, p_list_free, p_list_len, p_list_nth, p_list_nth_oid, pg_is_18_plus,
};
use crate::plan::cte::tree::{
    WalkCtrl, fold_values_expr, mutate, planner_replaces, series_subst_mutator, unwrap_relabel, visit_nodes,
};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{cte, pg};
pub(crate) use checks::resolve_values as resolve_values_rtes_rs;
use sift_abi::pg::BOOLOID;
use sift_host::SiftError;
use sift_plan_ir::cte::props_driver::{
    SPINE_NONEMPTY, run_rel_unnullable_in_from, run_series_eval_fn, run_series_nonempty_ex,
};
use sift_plan_ir::cte::read_eval_driver::run_cte_inlined;
use sift_plan_ir::query::records::{
    ConstHead, FuncHead, JoinHead, NodeInfo, OpHead, QueryHead, QueryTail, RteHead, TleHead, VarHead,
};
use sift_vec::cte_plan::pg::PgAstHost;
use sift_vec::cte_plan::series_engine::{SeriesEval, SeriesExt, SeriesInterval};
use sift_vec::cte_plan::series_engine::{
    run_resolve_rte_values_rows, run_series_column_ref, run_series_multi_ok, run_values_query_inspect,
};
pub(super) fn pack_qflags_rs(q: NodeOpt<'_>) -> u64 {
    typed::<sys::Query>(q).map_or(0, query_flags)
}
fn query_flags(q: sift_pg_base::pg::borrow::PgRef<'_, sys::Query>) -> u64 {
    let jt = q.jointree();
    let fl = jt.map(|j| j.fromlist()).unwrap_or_default();
    let first = (fl.len() == 1).then(|| fl.get(0)).flatten();
    let index = first.and_then(|n| n.cast::<sys::RangeTblRef>()).map_or(0, |r| r.rtindex() as usize);
    let range = q.rtable();
    let len = range.len();
    let function = index
        .checked_sub(1)
        .and_then(|i| range.get(i))
        .and_then(|r| r.cast::<sys::RangeTblEntry>())
        .is_some_and(|r| u64::from(r.rtekind().0) == PG_RTE_FUNCTION);
    let quals = jt.and_then(|j| j.quals());
    let flags = [
        u64::from(q.command_type().0) == PG_CMD_SELECT,
        q.set_operations().is_some(),
        q.limit_count().is_some(),
        q.limit_offset().is_some(),
        q.having_qual().is_some(),
        jt.is_some(),
        quals.is_some(),
        q.has_aggs(),
        !q.group_clause().is_empty(),
        !q.grouping_sets().is_empty(),
        q.has_window_funcs(),
        !q.distinct_clause().is_empty(),
        q.has_sub_links(),
        !q.row_marks().is_empty(),
        q.has_target_srfs(),
        !q.cte_list().is_empty(),
        !q.sort_clause().is_empty(),
        q.has_modifying_cte(),
        q.has_row_security(),
        jt.is_some() && fl.is_empty(),
        first.is_some(),
        index != 0,
        first.is_some_and(|n| n.cast::<sys::JoinExpr>().is_some()),
        function,
        len == 0,
        len == 1,
        len == 3,
        quals.is_some_and(|n| n.cast::<sys::Const>().is_some()),
        u64::from(q.limit_option().0) == PG_LIMIT_COUNT,
        len == 1 && index == 1 && function,
    ];
    flags.into_iter().enumerate().fold(0, |bits, (i, b)| bits | (u64::from(b) << i))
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
    let Some(query) = typed::<sys::Query>(q) else { return QueryHead::default() };
    QueryHead {
        flags: query_flags(query),
        rtable: list_node(query.rtable()),
        jointree: opt_abi(query.jointree()),
        tlist: list_node(query.target_list()),
    }
}
pub(super) fn query_tail(q: NodeOpt<'_>) -> QueryTail<NodeOpt<'_>> {
    let Some(query) = typed::<sys::Query>(q) else { return QueryTail::default() };
    QueryTail {
        setops: opt_abi(query.set_operations()),
        ctes: list_node(query.cte_list()),
        having: opt_abi(query.having_qual()),
        sort: list_node(query.sort_clause()),
    }
}
pub(super) fn rewrite_rte(rte: NodeOpt<'_>) -> RteHead<NodeOpt<'_>> {
    let Some(entry) = typed::<sys::RangeTblEntry>(rte) else { return RteHead::default() };
    let kind = match read::rte_kind(Some(entry)) {
        PG_RTE_VALUES => 1,
        PG_RTE_SUBQUERY => 2,
        PG_RTE_CTE => 3,
        PG_RTE_FUNCTION => 4,
        PG_RTE_RELATION => 5,
        PG_RTE_GROUP if pg_is_18_plus() => 6,
        _ => 0,
    };
    let flags = u64::from(kind)
        | (u64::from(entry.lateral()) << 4)
        | (u64::from(!entry.security_quals().is_empty()) << 5)
        | (u64::from(entry.self_reference()) << 6)
        | (u64::from(!entry.values_lists().is_empty()) << 7)
        | (u64::from(entry.security_barrier()) << 8);
    let payload = match kind {
        2 => opt_abi(entry.subquery()),
        1 => list_node(entry.values_lists()),
        4 => list_node(entry.functions()),
        6 => crate::plan::fields::group_expressions(rte),
        _ => crate::plan::fields::Child::node_opt(entry.ctename()),
    };
    let ctelevelsup = entry.ctelevelsup() as u32;
    RteHead { kind, flags, payload, ctelevelsup, node: rte }
}
pub(super) fn rewrite_join(join: NodeOpt<'_>) -> JoinHead<NodeOpt<'_>> {
    let Some(pg_join) = typed::<sys::JoinExpr>(join) else { return JoinHead::default() };
    let kind = match pg_join.jointype().0 as u64 {
        PG_JOIN_INNER => 0,
        PG_JOIN_LEFT => 1,
        PG_JOIN_FULL => 2,
        PG_JOIN_RIGHT => 3,
        _ => 4,
    };
    let [larg, rarg, quals] = [opt_abi(pg_join.larg()), opt_abi(pg_join.rarg()), opt_abi(pg_join.quals())];
    JoinHead { kind, larg, rarg, quals }
}
pub(super) fn rewrite_const(node: NodeOpt<'_>) -> ConstHead {
    let a = node.as_ptr();
    let constant = planner_node(&a);
    let is_null = read::const_isnull(constant) != 0;
    let typid = read::const_type(constant) as u32;
    let datum = read::const_value(constant);
    ConstHead { is_null, typid, datum, is_true: !is_null && typid == BOOLOID && datum != 0 }
}
pub(super) fn target_head(target: NodeOpt<'_>) -> TleHead<NodeOpt<'_>> {
    let Some(t) = typed::<sys::TargetEntry>(target) else { return TleHead::default() };
    TleHead { expr: opt_abi(t.expr()), resno: t.resno(), resjunk: t.resjunk(), sortgroupref: t.ressortgroupref() }
}
pub(super) fn var_head(var: NodeOpt<'_>) -> VarHead<NodeOpt<'_>> {
    let Some(v) = typed::<sys::Var>(var) else { return VarHead::default() };
    VarHead {
        varno: v.varno() as u32,
        attno: v.varattno(),
        levelsup: v.varlevelsup(),
        nullingrels: set_node(v.varnullingrels()),
    }
}
pub(super) fn rewrite_operator(node: NodeOpt<'_>) -> Result<OpHead<NodeOpt<'_>>, SiftError> {
    let args = crate::pg::tagged(node).and_then(|n| n.operator()).map(|(_, op)| op).and_then(|v| list_node(v.args()));
    let cells = node_list(args);
    let opno = read::op_no(node.as_ptr()) as u32;
    let hashjoin = cells.len() == 2 && {
        let t0 = expressions::expression_info(cells.get(0))?[0];
        (cte::operator_flags(u64::from(opno), t0)? & 2) != 0
    };
    Ok(OpHead { args, opno, builtin: opno < PL_FIRST_NORMAL_OID, hashjoin })
}
pub(super) fn rewrite_function(node: NodeOpt<'_>) -> Result<FuncHead<NodeOpt<'_>>, SiftError> {
    let expr = required::<sys::FuncExpr>(node)?;
    let funcid = expr.funcid();
    Ok(FuncHead {
        args: list_node(expr.args()),
        funcid,
        retset: expr.funcretset(),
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
            if k == NK_QUERY
                || (k == NK_OP
                    && crate::pg::tagged(n).and_then(|n| n.operator()).map(|(_, op)| op).is_some_and(|v| v.opretset()))
            {
                bad = true;
                return Ok(WalkCtrl::Stop);
            }
            if k == NK_FUNC && field!(n, FuncExpr, funcretset) {
                let na = node_list(child!(n, FuncExpr, args)).len();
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
        let expr = required::<sys::FuncExpr>(call)?;
        set_fields!(
            ct.as_ptr(),
            CaseTestExpr,
            typeId = (expr.funcresulttype() as u64) as _,
            typeMod = -1,
            collation = (expr.funccollid() as u64) as _,
        );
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
    child!(target, TargetEntry, expr)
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
