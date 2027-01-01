#![cfg(feature = "host-pg")]
use super::leaf::{child, node_list};

use crate::plan::bridge::pg_ast::{node_kind, pg_contain_volatile, pg_equal};
use crate::plan::bridge::query_tree::PlannerTree;
use crate::plan::cte::leaf::{
    FD_BOOL_ARGS, FD_BOOL_OP, FD_BTEST_ARG, FD_BTEST_TYPE, FD_FE_ARGS, FD_GF_LVLSUP, FD_NTEST_ARG, FD_NTEST_ISROW,
    FD_NTEST_TYPE, FD_OPER_ARGS, FD_OPER_FUNCID, FD_PHV_EXPR, FD_PHV_LVLSUP, FD_PHV_NULLING, FD_Q_CMD_TYPE,
    FD_Q_DCLAUSE, FD_Q_GCLAUSE, FD_Q_GDISTINCT, FD_Q_GSETS, FD_Q_HAS_AGGS, FD_Q_HAS_DIST_ON, FD_Q_HAS_GROUP_RTE,
    FD_Q_HAS_MOD_CTE, FD_Q_HAS_SRFS, FD_Q_HAS_WIN, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF,
    FD_Q_ROWMARKS, FD_Q_SETOPS, FD_Q_TLIST, FD_Q_WCLAUSE, FD_RELABEL_ARG, FD_RTE_LATERAL, FD_SCALAR_ARR_ARGS,
    FD_SCALAR_ARR_FUNCID, FD_SCALAR_ARR_OPNO, FD_SCALAR_ARR_USEOR, FD_SGC_REF, FD_SL_TESTEXPR, FD_SL_TYPE, FD_TE_SGREF,
    FD_VAR_LVLSUP, FD_VAR_NULLING, FD_WC_END, FD_WC_PART, FD_WC_START, NK_BOOL, NK_BOOLTEST, NK_FUNC, NK_GF,
    NK_NULLTEST, NK_OP, NK_PHV, NK_QUERY, NK_RELABEL, NK_SAOP, NK_SUBLINK, NK_VAR, PG_BOOL_AND, PG_BOOL_OR,
    PG_BTEST_IS_FALSE, PG_BTEST_IS_TRUE, PG_CMD_SELECT, PG_GSET_EMPTY, PG_GSET_SETS, PG_GSET_SIMPLE,
    PG_NTEST_IS_NOT_NULL, PG_RTE_GROUP, PG_SL_ANY, fd_get, fd_ptr, fd_set_ptr, node_tags, p_bms_member, p_list_slice,
    pg_is_18_plus,
};
use crate::plan::cte::tree::{WalkCtrl, borrowed_children, postagg_raises};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, cte, pg};
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgIntList, PgRef};
use sift_plan_ir::gsets_driver::{GsetHost, GsetHostExpr};
use sift_plan_ir::gsets_prune::{GsetBoolOp, GsetTargetIr};
use sift_plan_ir::pg_ast::{PG_NODE_LIST, PG_NODE_VAR};
fn window_clauses_volatile(q: PgRef<'_, PgNode>) -> Result<bool, SiftError> {
    for wc in node_list(child(Some(q), FD_Q_WCLAUSE)).iter() {
        if pg_contain_volatile(super::leaf::child(wc, FD_WC_START))?
            || pg_contain_volatile(super::leaf::child(wc, FD_WC_END))?
        {
            return Ok(true);
        }
    }
    Ok(false)
}
fn rtable_has_lateral(q: PgRef<'_, PgNode>) -> bool {
    p_list_slice(read::query_rtable(crate::pg::planner_node(&q.as_ptr().cast())).cast())
        .iter()
        .copied()
        .any(|rte| fd_get(rte, FD_RTE_LATERAL) != 0)
}
pub fn window_isolates_key_rs(
    q: Option<PgRef<'_, PgNode>>,
    tref: u32,
    key_ungrouped: Option<PgRef<'_, PgNode>>,
) -> Result<bool, SiftError> {
    let Some(q) = q else {
        return Ok(false);
    };
    let wcs = node_list(child(Some(q), FD_Q_WCLAUSE));
    if wcs.is_empty() {
        return Ok(false);
    }
    let tlist = child(Some(q), FD_Q_TLIST);
    for wc in wcs.iter() {
        let parts = node_list(child(wc, FD_WC_PART));
        if parts.is_empty() {
            return Ok(false);
        }
        let mut matched = false;
        for sgc in parts.iter() {
            if fd_get(sgc.as_ptr(), FD_SGC_REF) as u32 == tref {
                matched = true;
                break;
            }
            let ex = expressions::sort_expression(sgc, tlist)?;
            let ug = checks::ungroup_expr(Some(q), ex)?;
            if pg_equal(ug, key_ungrouped)? {
                matched = true;
                break;
            }
        }
        if !matched {
            return Ok(false);
        }
    }
    Ok(true)
}
fn grouping_func_walk(node: Option<PgRef<'_, PgNode>>, depth: i32) -> Result<bool, SiftError> {
    let Some(node) = node else { return Ok(false) };
    pg::ast_check_stack()?;
    if expressions::const_list(Some(node))? != 0 {
        return Ok(false);
    }
    let (_, k, _) = node_tags(node.as_ptr());
    if k == NK_GF {
        return Ok(fd_get(node.as_ptr(), FD_GF_LVLSUP) as i32 == depth);
    }
    let kids = borrowed_children(node, k == NK_QUERY, 0)?;
    let nd = if k == NK_QUERY { depth + 1 } else { depth };
    for c in kids {
        if grouping_func_walk(Some(c), nd)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn strip_nulling_field(
    node: PgRef<'_, PgNode>,
    lvl_fd: u16,
    null_fd: u16,
    group_rti: i32,
    depth: i32,
) -> Result<(), SiftError> {
    if fd_get(node.as_ptr(), lvl_fd) as i32 == depth {
        let nr = child(Some(node), null_fd);
        if p_bms_member(nr.as_ptr(), group_rti) {
            let del = expressions::bitmap_delete(expressions::bitmap_copy(nr)?, group_rti as u64)?.as_ptr();
            fd_set_ptr(node.as_ptr(), null_fd, del);
        }
    }
    Ok(())
}
fn strip_group_nulling_walk(node: Option<PgRef<'_, PgNode>>, group_rti: i32, depth: i32) -> Result<(), SiftError> {
    let Some(node) = node else { return Ok(()) };
    crate::plan::cte::tree::walk_with_depth(Some(node), depth, 0, &mut |current, d| {
        let n = current.as_ptr();
        let (_, k, _) = node_tags(n.cast());
        if k == NK_VAR {
            strip_nulling_field(current, FD_VAR_LVLSUP, FD_VAR_NULLING, group_rti, d)?;
            return Ok(WalkCtrl::Skip);
        }
        if k == NK_PHV {
            strip_nulling_field(current, FD_PHV_LVLSUP, FD_PHV_NULLING, group_rti, d)?;
            strip_group_nulling_walk(child(Some(current), FD_PHV_EXPR), group_rti, d)?;
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(())
}
impl GsetHost for PlannerTree<'_> {
    fn expanded_sets(&self, sets: Self::List) -> Vec<Vec<u32>> {
        sets.iter()
            .map(|item| {
                let refs = item.map_or(PgIntList::NIL, |n| unsafe { PgIntList::from_raw(n.as_ptr().cast()) });
                refs.iter().map(|id| id as u32).collect()
            })
            .collect()
    }

    fn query_props(
        &mut self,
        q: Self::Node,
        want_quals_pass: bool,
        want_prune: bool,
    ) -> Result<(bool, bool, bool), SiftError> {
        let p = q.as_ptr();
        let tl = super::leaf::child(Some(q), FD_Q_TLIST);
        let (mut qs, mut ps, mut pe) = (false, false, false);
        let jt = child(Some(q), FD_Q_JOINTREE);
        if want_quals_pass
            && !rtable_has_lateral(q)
            && (jt.is_none() || (!pg_contain_volatile(jt)? && checks::query_qual_raises(Some(q), jt)? == 0))
        {
            qs = true;

            if fd_ptr(p, FD_Q_LIMIT_CNT).is_null()
                && fd_ptr(p, FD_Q_LIMIT_OFF).is_null()
                && fd_get(p, FD_Q_ROWMARKS) == 0
                && fd_get(p, FD_Q_HAS_MOD_CTE) == 0
                && fd_get(p, FD_Q_HAS_SRFS) == 0
                && fd_get(p, FD_Q_HAS_AGGS) == 0
                && fd_ptr(p, FD_Q_GCLAUSE).is_null()
                && fd_get(p, FD_Q_GSETS) == 0
                && fd_ptr(p, FD_Q_HAVING).is_null()
                && fd_get(p, FD_Q_DCLAUSE) == 0
                && fd_get(p, FD_Q_HAS_DIST_ON) == 0
                && !pg_contain_volatile(tl)?
                && !(fd_get(p, FD_Q_HAS_WIN) != 0 && window_clauses_volatile(q)?)
                && checks::sorts_raise(Some(q))? == 0
            {
                let stripped = checks::strip_arithmetic(Some(q), tl)?;
                ps = checks::query_expr_raises(Some(q), stripped)? == 0;
            }
        }
        if want_prune
            && fd_get(p, FD_Q_CMD_TYPE) == PG_CMD_SELECT
            && fd_get(p, FD_Q_SETOPS) == 0
            && fd_ptr(p, FD_Q_LIMIT_CNT).is_null()
            && fd_ptr(p, FD_Q_LIMIT_OFF).is_null()
            && fd_get(p, FD_Q_ROWMARKS) == 0
            && fd_get(p, FD_Q_HAS_MOD_CTE) == 0
            && fd_get(p, FD_Q_HAS_SRFS) == 0
            && fd_get(p, FD_Q_DCLAUSE) == 0
            && fd_get(p, FD_Q_HAS_DIST_ON) == 0
            && checks::having_safe(Some(q))? != 0
            && !pg_contain_volatile(tl)?
            && !(fd_get(p, FD_Q_HAS_WIN) != 0 && window_clauses_volatile(q)?)
            && checks::sorts_raise(Some(q))? == 0
        {
            let chk_copy = expressions::shallow_query(Some(q))?;
            let chk = chk_copy.as_ptr();
            fd_set_ptr(chk, FD_Q_TLIST, checks::strip_arithmetic(Some(q), tl)?.as_ptr());
            fd_set_ptr(
                chk,
                FD_Q_HAVING,
                expressions::copy_node(super::leaf::child(Some(q), FD_Q_HAVING))?.as_ptr().cast::<PgNode>(),
            );
            pe = !postagg_raises(Some(chk_copy), false, false, true)?;
            pg::free(chk)?;
        }
        Ok((qs, ps, pe))
    }
    fn expr_step(&mut self, n: Self::Node) -> Result<GsetHostExpr<Self::Node, Self::List>, SiftError> {
        let p = n.as_ptr();
        match node_kind(Some(n)) {
            PG_NODE_VAR => {
                let v = crate::plan::bridge::pg_ast::var_snapshot(n);
                return Ok(if v.levelsup == 0 && v.varattno > 0 {
                    GsetHostExpr::Var { rti: v.varno, attno: v.varattno }
                } else {
                    GsetHostExpr::Opaque
                });
            }
            PG_NODE_LIST => {
                return Ok(GsetHostExpr::BoolOp { op: GsetBoolOp::And, args_list: node_list(Some(n)) });
            }
            _ => {}
        }
        let (_, k, _) = node_tags(p);
        let arg = |field| child(Some(n), field);
        let args = |field| node_list(arg(field));
        Ok(match k {
            NK_RELABEL => GsetHostExpr::Relabel(arg(FD_RELABEL_ARG)),
            NK_OP | NK_FUNC => {
                let is_op = k == NK_OP;
                let fid = if is_op {
                    let f = fd_get(p, FD_OPER_FUNCID);
                    if f != 0 { f } else { expressions::operator_function(read::op_no(p))? }
                } else {
                    read::func_id(crate::pg::planner_node(&p))
                };
                if fid != 0 && (cte::procedure_flags(fid)? & 1) != 0 {
                    GsetHostExpr::StrictCall(args(if is_op { FD_OPER_ARGS } else { FD_FE_ARGS }))
                } else {
                    GsetHostExpr::Opaque
                }
            }
            NK_NULLTEST if fd_get(p, FD_NTEST_ISROW) == 0 => GsetHostExpr::NullTest {
                is_not_null: fd_get(p, FD_NTEST_TYPE) == PG_NTEST_IS_NOT_NULL,
                arg: arg(FD_NTEST_ARG),
            },
            NK_BOOL => {
                let op = match fd_get(p, FD_BOOL_OP) {
                    PG_BOOL_AND => GsetBoolOp::And,
                    PG_BOOL_OR => GsetBoolOp::Or,
                    _ => GsetBoolOp::Not,
                };
                GsetHostExpr::BoolOp { op, args_list: args(FD_BOOL_ARGS) }
            }
            NK_BOOLTEST => {
                let bt = fd_get(p, FD_BTEST_TYPE);
                if bt == PG_BTEST_IS_TRUE || bt == PG_BTEST_IS_FALSE {
                    GsetHostExpr::BoolTestTrueFalse(arg(FD_BTEST_ARG))
                } else {
                    GsetHostExpr::Opaque
                }
            }
            NK_SAOP => {
                let args = args(FD_SCALAR_ARR_ARGS);
                let mut fid = fd_get(p, FD_SCALAR_ARR_FUNCID);
                if fid == 0 {
                    fid = expressions::operator_function(fd_get(p, FD_SCALAR_ARR_OPNO))?;
                }
                if fd_get(p, FD_SCALAR_ARR_USEOR) != 0
                    && args.len() == 2
                    && fid != 0
                    && (cte::procedure_flags(fid)? & 1) != 0
                {
                    GsetHostExpr::SaopAnyStrict(args.get(0))
                } else {
                    GsetHostExpr::Opaque
                }
            }
            NK_SUBLINK if fd_get(p, FD_SL_TYPE) == PG_SL_ANY && !fd_ptr(p, FD_SL_TESTEXPR).is_null() => {
                GsetHostExpr::SubLinkAny(arg(FD_SL_TESTEXPR))
            }
            _ => GsetHostExpr::Opaque,
        })
    }
    fn target_info(
        &mut self,
        q: Self::Node,
        te: Self::Node,
        want_plain: bool,
        want_group: bool,
    ) -> Result<GsetTargetIr, SiftError> {
        let p = q.as_ptr();
        let t = te.as_ptr();
        let resno = read::tle_resno(crate::pg::planner_node(&t)) as i16;
        let resjunk = read::tle_resjunk(crate::pg::planner_node(&t)) != 0;
        let mut out = GsetTargetIr { resno, resjunk, plain_var_rti: 0, plain_var_attno: 0, group_ref: 0 };
        if resjunk {
            return Ok(out);
        }
        let expr = child(Some(te), super::leaf::FD_TE_EXPR);
        if want_plain {
            let v = crate::pg::node_ptr(checks::plain_var(expr.as_ptr())?);
            if !v.is_null() {
                let att = read::var_attno(v) as i16;
                if att > 0 {
                    out.plain_var_rti = read::var_no(v) as u32;
                    out.plain_var_attno = att;
                }
            }
        }
        if want_group {
            let sgref = fd_get(t, FD_TE_SGREF) as u32;
            let ku = checks::ungroup_expr(Some(q), expr)?;
            let tl = child(Some(q), FD_Q_TLIST);
            let mut mref = 0u32;
            for sgc in node_list(child(Some(q), FD_Q_GCLAUSE)).iter() {
                let r = fd_get(sgc.as_ptr(), FD_SGC_REF) as u32;
                if (sgref != 0 && r == sgref)
                    || pg_equal(ku, checks::ungroup_expr(Some(q), expressions::sort_expression(sgc, tl)?)?)?
                {
                    mref = r;
                    break;
                }
            }
            if mref != 0 && (fd_get(p, FD_Q_HAS_WIN) == 0 || window_isolates_key_rs(Some(q), mref, ku)?) {
                out.group_ref = mref;
            }
        }
        Ok(out)
    }
    fn window_plain_var(&mut self, q: Self::Node, sgc: Self::Node) -> Result<(u32, i16), SiftError> {
        let ex = expressions::sort_expression(Some(sgc), child(Some(q), FD_Q_TLIST))?.as_ptr().cast::<PgNode>();
        let v = crate::pg::node_ptr(checks::plain_var(ex)?);
        if !v.is_null() {
            let att = read::var_attno(v) as i16;
            if att > 0 {
                return Ok((read::var_no(v) as u32, att));
            }
        }
        Ok((0, 0))
    }
    fn asks_grouping(&mut self, q: Self::Node) -> Result<bool, SiftError> {
        let kids = borrowed_children(q, true, 0)?;
        for c in kids {
            if grouping_func_walk(Some(c), 0)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn expand_sets(&mut self, q: Self::Node, max_sets: i32) -> Result<Self::List, SiftError> {
        let sets = expressions::group_sets(Some(q), max_sets as i64 as u64)?;
        Ok(node_list(sets))
    }
    fn clear_plain_gsets(&mut self, q: Self::Node) -> Result<(), SiftError> {
        client::fd_set(q.as_ptr(), FD_Q_GSETS, 0);
        client::fd_set(q.as_ptr(), FD_Q_GDISTINCT, 0);
        if pg_is_18_plus() && client::fd_get(q.as_ptr(), FD_Q_HAS_GROUP_RTE) != 0 {
            for (idx, &rte) in
                p_list_slice(read::query_rtable(crate::pg::planner_node(&q.as_ptr().cast())).cast()).iter().enumerate()
            {
                if read::rte_kind(crate::pg::planner_node(&rte)) == PG_RTE_GROUP {
                    let group_rti = (idx + 1) as i32;
                    for c in borrowed_children(q, true, 0)? {
                        strip_group_nulling_walk(Some(c), group_rti, 0)?;
                    }
                    break;
                }
            }
        }
        Ok(())
    }
    fn apply_kept_sets(&mut self, q: Self::Node, sets_list: Self::List, kept_indices: &[u32]) -> Result<(), SiftError> {
        let mut out = None;
        for &idx in kept_indices {
            let set = sets_list.get(idx as usize);
            let kind = if set.is_none() { PG_GSET_EMPTY } else { PG_GSET_SIMPLE };
            let gs = expressions::grouping_set(kind, expressions::copy_list(set)?)?;
            out = expressions::append(out, gs)?;
        }
        if kept_indices.len() != 1 {
            out = expressions::append(None, expressions::grouping_set(PG_GSET_SETS, out)?)?;
        }
        client::fd_set_ptr(q.as_ptr(), FD_Q_GSETS, out.as_ptr());
        client::fd_set(q.as_ptr(), FD_Q_GDISTINCT, 0);
        Ok(())
    }
}

use sift_pg_base::pg::borrow::PgRefOpt;
