#![cfg(feature = "host-pg")]
use crate::ile::jsonb;
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::pg_ast::{NodePtr, PgCteHost, bms_members, node_kind, pg_contain_volatile};
use crate::plan::cte::hoist::is_jsonb_srf_oid_rs;
use crate::plan::cte::leaf::{
    FD_AGG_COLLID, FD_AGG_DIRECTARGS, FD_AGG_DISTINCT, FD_AGG_FILTER, FD_AGG_KIND, FD_AGG_LVLSUP, FD_AGG_ORDER,
    FD_AGG_TYPE, FD_COALESCE_ARGS, FD_FROM_QUALS, FD_NTEST_ARG, FD_NTEST_ISROW, FD_NTEST_TYPE, FD_OPER_FUNCID,
    FD_Q_HAS_AGGS, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_TLIST, FD_RELABEL_ARG, FD_RTE_FUNCS, FD_RTE_GROUPEXPRS,
    FD_RTE_SEC_QUALS, FD_RTE_TABLEFUNC, FD_RTE_TABLESAMPLE, FD_RTE_VALUES, FD_RTF_EXPR, FD_SL_SUBSELECT,
    FD_SL_TESTEXPR, FD_SL_TYPE, NK_AGGREF, NK_COALESCE, NK_CONST, NK_FUNC, NK_NULLTEST, NK_OP, NK_QUERY, NK_RELABEL,
    NK_SUBLINK, NK_VAR, PG_AGGKIND_NORMAL, PG_NTEST_IS_NOT_NULL, PG_RTE_CTE, PG_RTE_SUBQUERY, PG_SL_ALL, PG_SL_ANY,
    PG_SL_EXISTS, PG_SL_EXPR, QTW_IGNORE_JOINALIASES, fd_get, fd_ptr, fd_set_ptr, node_tags, p_bms_add, p_bms_empty,
    p_bms_free, p_list_free, p_list_of, p_list_slice, p_u64s_to_list,
};
use crate::plan::cte::left::{LeftLatCx, run_rte_subquery_rs};
use crate::plan::cte::tree::{
    WalkCtrl, cte_kept, mutate_expr, planner_replaces, strip_sublinks, walk_children, walk_expr,
};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, cte, pg};
use crate::plan::join::pg::u64_p;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_plan_ir::cte::body_driver::{CteBodyHost, run_grouped_bounds_ok};
use sift_plan_ir::cte::read_eval_driver::{CteReadEvalHost, TlistEntryProbe, run_drops_rows, run_float_agg_ok};

use std::collections::BTreeSet;
fn expr_probe_rs(node: NodeOpt<'_>, mode: u8, rti: u32, col: i16) -> Result<bool, SiftError> {
    walk_expr(node.node(), true, &mut |n| {
        let (_, k, _) = node_tags(n);
        if mode == 0 && k == NK_AGGREF && fd_get(n, FD_AGG_LVLSUP) == 0 && fd_ptr(n, FD_AGG_FILTER).is_null() {
            for &te in p_list_slice(read::agg_args(n).cast()) {
                let e = read::tle_expr(te);
                if node_tags(e).1 == NK_VAR
                    && read::var_no(e) as u32 == rti
                    && read::var_attno(e) as i16 == col
                    && read::var_levelsup(e) == 0
                {
                    return Ok(WalkCtrl::Stop);
                }
            }
        }
        if mode == 1 && k == NK_SUBLINK {
            return Ok(if fd_get(n, FD_SL_TYPE) == PG_SL_ANY { WalkCtrl::Stop } else { WalkCtrl::Skip });
        }
        if mode == 2 && k == NK_SUBLINK {
            if fd_get(n, FD_SL_TYPE) != PG_SL_EXPR || checks::outer_vars(fd_ptr(n, FD_SL_SUBSELECT), 1)? != 0 {
                return Ok(WalkCtrl::Stop);
            }
            if expr_probe_rs(unsafe { borrow_node(fd_ptr(n, FD_SL_TESTEXPR)) }, 2, 0, 0)? {
                return Ok(WalkCtrl::Stop);
            }
            return Ok(WalkCtrl::Skip);
        }
        if mode == 3 && k == NK_AGGREF && fd_get(n, FD_AGG_LVLSUP) == 0 {
            return Ok(WalkCtrl::Stop);
        }
        if mode == 2 && k == NK_QUERY {
            return Ok(WalkCtrl::Stop);
        }
        if k == NK_QUERY || (mode == 3 && k == NK_SUBLINK) {
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })
}
fn strip_safe_aggs_rs<'pg>(
    host: &mut PgCteHost<'pg>,
    node: NodeOpt<'pg>,
    chk: NodeOpt<'pg>,
    quiet_args: bool,
    stripped: &mut bool,
) -> Result<NodeOpt<'pg>, SiftError> {
    mutate_expr(node.node(), &mut |n| {
        if node_tags(n).1 == NK_AGGREF
            && fd_get(n, FD_AGG_LVLSUP) == 0
            && run_float_agg_ok(host, unsafe { borrow_node(n) }, chk, quiet_args)?
        {
            if checks::agg_raises(u64_p(n))? != 0 {
                *stripped = true;
            }
            let p = checks::external_param(fd_get(n, FD_AGG_TYPE), (-1i32) as i64 as u64, fd_get(n, FD_AGG_COLLID))?;
            return Ok(Some(p));
        }
        Ok(None)
    })
    .map(|p| unsafe { borrow_node(p) })
}
fn strip_expr_sublink_rs<'pg>(node: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    mutate_expr(node.node(), &mut |n| {
        let (_, k, _) = node_tags(n);
        if k == NK_SUBLINK && fd_get(n, FD_SL_TYPE) == PG_SL_EXPR {
            let ti = expressions::expression_info(unsafe { borrow_node(n) })?;
            return Ok(Some(checks::external_param(ti[0], ti[1], ti[2])?));
        }
        if k == NK_QUERY {
            return Ok(Some(n));
        }
        Ok(None)
    })
    .map(|p| unsafe { borrow_node(p) })
}
fn expr_has_preagg_raise_rs<'pg>(
    host: &mut PgCteHost<'pg>,
    node: NodeOpt<'pg>,
    chk: NodeOpt<'pg>,
    skip_plain_agg: bool,
    skip_float_agg: bool,
    quiet_args: bool,
) -> Result<bool, SiftError> {
    if node.is_none() {
        return Ok(false);
    }
    pg::ast_check_stack()?;
    if expressions::const_list(node)? != 0 {
        return Ok(false);
    }
    let (_, k, _) = node_tags(node.node());
    if k == NK_AGGREF && fd_get(node.node(), FD_AGG_LVLSUP) == 0 {
        let args = read::agg_args(node.node()).cast::<PgNode>();
        let skip_p = skip_plain_agg
            && fd_ptr(node.node(), FD_AGG_FILTER).is_null()
            && fd_ptr(node.node(), FD_AGG_DIRECTARGS).is_null()
            && !pg_contain_volatile(unsafe { borrow_node(args) })?
            && !planner_replaces(args)?;
        let skip_f = skip_float_agg && run_float_agg_ok(host, node, chk, quiet_args)?;
        if skip_p || skip_f {
            return Ok(false);
        }
        return Ok(checks::query_expr_raises(chk, node)? != 0);
    }
    if k == NK_SUBLINK || !expr_probe_rs(node, 3, 0, 0)? {
        return Ok(checks::query_expr_raises(chk, node)? != 0);
    }
    for c in walk_children(node.node(), false, 0)? {
        if expr_has_preagg_raise_rs(host, unsafe { borrow_node(c) }, chk, skip_plain_agg, skip_float_agg, quiet_args)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn bms_set(bms: NodeOpt<'_>) -> BTreeSet<u32> {
    bms_members(bms).into_iter().collect()
}
impl<'pg> CteReadEvalHost for PgCteHost<'pg> {
    fn relids_overlap(&mut self, n: NodeOpt<'pg>, bms: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let r_node = expressions::jointree_relids(n, 0)?;
        let r = r_node.node();
        let ov = expressions::bitmap_overlap(r_node, bms)? != 0;
        p_bms_free(r.cast());
        Ok(ov)
    }
    fn qual_quiet_for_full_join(&mut self, q: NodeOpt<'pg>, quals: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let ql = quals.node();
        Ok(checks::outer_refs(quals, 0)? == 0
            && !planner_replaces(ql.cast())?
            && !pg_contain_volatile(quals)?
            && checks::query_qual_raises(q, quals)? == 0)
    }
    fn expr_relabel_or_coalesce_arg(&self, n: NodeOpt<'pg>) -> (u8, NodeOpt<'pg>) {
        let k = node_kind(n);
        let arg = if k == NK_RELABEL {
            client::fd_ptr(n.cast(), FD_RELABEL_ARG).cast::<PgNode>()
        } else if k == NK_COALESCE {
            client::fd_ptr(n.cast(), FD_COALESCE_ARGS).cast::<PgNode>()
        } else {
            ptr::null_mut::<PgNode>()
        };
        (k, unsafe { borrow_node(arg) })
    }
    fn merged_nonnull_quals(&mut self, q: NodeOpt<'pg>) -> Result<Option<Vec<NodeOpt<'pg>>>, SiftError> {
        let quals = fd_ptr(client::fd_ptr(q.cast(), FD_Q_JOINTREE), FD_FROM_QUALS).cast::<PgNode>();
        if !self.qual_quiet_for_full_join(q, unsafe { borrow_node(quals) })? {
            return Ok(None);
        }
        let lp = expressions::implicit_ands(unsafe { borrow_node(quals) })?.node();
        Ok(Some(p_list_slice(lp).iter().copied().map(|p| unsafe { borrow_node(p) }).collect()))
    }
    fn qual_is_const_true_or_notnull(&self, c: NodeOpt<'pg>) -> (bool, bool, NodeOpt<'pg>) {
        let p = c.node();
        let (_, k, _) = node_tags(p);
        if k == NK_CONST {
            return (cte::is_true(p), false, None);
        }
        if k == NK_NULLTEST && fd_get(p, FD_NTEST_TYPE) == PG_NTEST_IS_NOT_NULL && fd_get(p, FD_NTEST_ISROW) == 0 {
            return (false, true, crate::plan::cte::leaf::child(c, FD_NTEST_ARG));
        }
        (false, false, None)
    }
    fn query_conds_implicit(&mut self, q: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let quals = fd_ptr(client::fd_ptr(q.node(), FD_Q_JOINTREE), FD_FROM_QUALS);
        let lp = expressions::implicit_ands(unsafe { borrow_node(quals) })?.node();
        Ok(p_list_slice(lp).iter().copied().map(|p| unsafe { borrow_node(p) }).collect())
    }
    fn having_non_agg_conds(&mut self, q: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let lp = expressions::implicit_ands(super::leaf::child(q, FD_Q_HAVING))?.node();
        let mut out = Vec::new();
        for &cl in p_list_slice(lp) {
            if expressions::aggs_at_level(unsafe { borrow_node(cl) }, 0)? == 0 {
                out.push(unsafe { borrow_node(cl) });
            }
        }
        Ok(out)
    }
    fn cond_on_folded_ok(&mut self, cond: NodeOpt<'pg>, rti: u32, folded: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let mut all = false;
        let mut cols = ptr::null_mut::<PgNode>();
        walk_expr(cond.node(), true, &mut |n| {
            let (_, k, _) = node_tags(n);
            if k == NK_VAR {
                if read::var_no(n) as u32 == rti && read::var_levelsup(n) == 0 {
                    let att = read::var_attno(n) as i32;
                    if att <= 0 {
                        all = true;
                    } else {
                        cols = p_bms_add(cols, att)?;
                    }
                }
                return Ok(WalkCtrl::Skip);
            }
            if k == NK_QUERY {
                return Ok(WalkCtrl::Skip);
            }
            Ok(WalkCtrl::Recurse)
        })?;
        let ok = !all
            && !p_bms_empty(cols)
            && expressions::bitmap_subset(unsafe { borrow_node(cols) }, folded)? != 0
            && !planner_replaces(cond.node())?;
        p_bms_free(cols);
        Ok(ok)
    }
    fn fold_having_keeps_rows(&mut self, q: NodeOpt<'pg>) -> Result<(bool, bool), SiftError> {
        let Some(having) = self.fold_spine_expr(super::leaf::child(q, FD_Q_HAVING))? else { return Ok((false, false)) };
        let lp = expressions::implicit_ands(having)?.node();
        let mut has_non_agg = false;
        for &cl in p_list_slice(lp) {
            if expressions::aggs_at_level(unsafe { borrow_node(cl) }, 0)? == 0 {
                has_non_agg = true;
                break;
            }
        }
        Ok((true, has_non_agg))
    }
    fn query_exprs_drop_rows(&mut self, q: NodeOpt<'pg>, body: NodeOpt<'pg>) -> Result<bool, SiftError> {
        if client::node_tags(q.node(), false).1 == NK_QUERY {
            for c in walk_children(q.node(), true, QTW_IGNORE_JOINALIASES)? {
                if run_drops_rows(self, unsafe { borrow_node(c) }, body)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if client::node_tags(q.node(), false).1 == NK_SUBLINK {
            let slt = client::fd_get(q.node(), FD_SL_TYPE);
            if matches!(slt, PG_SL_EXISTS | PG_SL_ANY | PG_SL_ALL) {
                return Ok(true);
            }
        }
        for c in walk_children(q.node(), false, 0)? {
            if run_drops_rows(self, unsafe { borrow_node(c) }, body)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn sgc_expr_is_col(&mut self, q: NodeOpt<'pg>, sgc: NodeOpt<'pg>, rti: u32, col: i16) -> Result<bool, SiftError> {
        let e = expressions::sort_expression(sgc, unsafe { borrow_node(read::query_target_list(q.node())) })?
            .cast::<PgNode>();
        Ok(node_tags(e).1 == NK_VAR
            && read::var_no(e) as u32 == rti
            && read::var_attno(e) as i16 == col
            && read::var_levelsup(e) == 0)
    }
    fn rtf_is_jsonb_srf(&mut self, rtf: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let fe = client::fd_ptr(rtf.cast(), FD_RTF_EXPR);
        Ok(node_tags(fe).1 == NK_FUNC && is_jsonb_srf_oid_rs(read::func_id(fe) as u32)?)
    }
    fn rte_subquery_step(
        &mut self,
        q: NodeOpt<'pg>,
        stack: NodeOpt<'pg>,
        varno: u32,
    ) -> Result<Option<(NodeOpt<'pg>, NodeOpt<'pg>)>, SiftError> {
        let stk = client::ptr_list_vec(stack.cast());
        if let Some((sub, new_stk)) = run_rte_subquery_rs(q, &stk, varno as i32, true)? {
            let sl = p_u64s_to_list(&new_stk)?;
            return Ok(Some((unsafe { borrow_node(crate::pg::node_ptr(sub)) }, unsafe { borrow_node(sl) })));
        }
        Ok(None)
    }
    fn list_free(&mut self, list: NodeOpt<'pg>) {
        p_list_free(list.cast());
    }
    fn expr_op_or_func_info(&mut self, n: NodeOpt<'pg>) -> Result<(u32, NodeOpt<'pg>), SiftError> {
        if client::node_tags(n.cast(), false).1 == NK_OP {
            pg::ast_set_op(n.cast())?;
            Ok((client::fd_get(n.cast(), FD_OPER_FUNCID) as u32, unsafe { borrow_node(read::op_args(n.node())) }))
        } else {
            Ok((read::func_id(n.node()) as u32, unsafe { borrow_node(read::func_args(n.node())) }))
        }
    }
    fn aggref_float_info(&mut self, a: NodeOpt<'pg>) -> Result<(u32, u32, NodeOpt<'pg>), SiftError> {
        let p = a.cast::<PgNode>();
        let args = read::agg_args(p).cast::<PgNode>();
        let fid = read::agg_fnoid(p) as u32;
        let flags = u32::from(fd_get(p, FD_AGG_KIND) == PG_AGGKIND_NORMAL)
            | (u32::from(
                checks::sort_raises(unsafe { borrow_node(fd_ptr(p, FD_AGG_ORDER).cast::<PgNode>()) }, unsafe {
                    borrow_node(args)
                })? != 0,
            ) << 1)
            | (u32::from(
                checks::sort_raises(unsafe { borrow_node(fd_ptr(p, FD_AGG_DISTINCT).cast::<PgNode>()) }, unsafe {
                    borrow_node(args)
                })? != 0,
            ) << 2);
        let l3 =
            p_list_of(&[unsafe { borrow_node(fd_ptr(p, FD_AGG_DIRECTARGS)) }, unsafe { borrow_node(args) }, unsafe {
                borrow_node(fd_ptr(p, FD_AGG_FILTER))
            }])?;
        Ok((fid, flags, unsafe { borrow_node(l3) }))
    }
    fn prepare_chk_query(
        &mut self,
        f: NodeOpt<'pg>,
        stack: NodeOpt<'pg>,
        owner: NodeOpt<'pg>,
        body: NodeOpt<'pg>,
        name: NodeOpt<'pg>,
        strip_float: bool,
        quiet_args: bool,
        strip_having: bool,
    ) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>, bool), SiftError> {
        let chk_node = expressions::copy_node(f)?;
        let chk = chk_node.node();
        let tail = expressions::copy_tail(stack, 1)?.node();
        jsonb::strip_srfs(chk, tail, owner.node(), body.node(), name.node())?;
        strip_sublinks(chk_node, true)?;
        let raw_tlist = read::query_target_list(chk).cast::<PgNode>();
        let raw_having = fd_ptr(chk, FD_Q_HAVING);
        let mut stripped = false;
        if strip_float {
            let nt = strip_safe_aggs_rs(self, unsafe { borrow_node(raw_tlist) }, chk_node, quiet_args, &mut stripped)?;
            fd_set_ptr(chk, FD_Q_TLIST, nt.node());
            if strip_having {
                let nh =
                    strip_safe_aggs_rs(self, unsafe { borrow_node(raw_having) }, chk_node, quiet_args, &mut false)?;
                fd_set_ptr(chk, FD_Q_HAVING, nh.node());
            }
        }
        Ok((chk_node, unsafe { borrow_node(raw_tlist) }, unsafe { borrow_node(raw_having) }, stripped))
    }
    fn rte_fn_raises(&mut self, chk: NodeOpt<'pg>, rte: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let nq = expressions::alloc_zero(q_sz)?;
        expressions::copy_bytes(nq, chk.node(), q_sz)?;
        fd_set_ptr(nq, FD_Q_JOINTREE, ptr::null_mut::<PgNode>());
        let r = checks::query_expr_raises(unsafe { borrow_node(nq) }, super::leaf::child(rte, FD_RTE_FUNCS))? != 0;
        pg::free(nq)?;
        Ok(r)
    }
    fn rte_other_raises(&mut self, chk: NodeOpt<'pg>, rte: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let rk = read::rte_kind(rte.node());
        if rk != PG_RTE_SUBQUERY && rk != PG_RTE_CTE && checks::rte_raises(rte)? != 0 {
            return Ok(true);
        }
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let nq = expressions::alloc_zero(q_sz)?;
        expressions::copy_bytes(nq, chk.node(), q_sz)?;
        fd_set_ptr(nq, FD_Q_JOINTREE, ptr::null_mut::<PgNode>());
        let l4 = p_list_of(&[
            crate::plan::cte::leaf::child(rte, FD_RTE_VALUES),
            crate::plan::cte::leaf::child(rte, FD_RTE_SEC_QUALS),
            crate::plan::cte::leaf::child(rte, FD_RTE_TABLESAMPLE),
            crate::plan::cte::leaf::child(rte, FD_RTE_TABLEFUNC),
        ])?;
        let mut r = checks::query_expr_raises(unsafe { borrow_node(nq) }, unsafe { borrow_node(l4) })? != 0;
        p_list_free(l4);
        pg::free(nq)?;
        if !r {
            let ge = client::fd_ptr(rte.node(), FD_RTE_GROUPEXPRS);
            if !ge.is_null() && checks::query_qual_raises(chk, unsafe { borrow_node(ge) })? != 0 {
                r = true;
            }
        }
        Ok(r)
    }
    fn pull_expr_varnos(&mut self, expr: NodeOpt<'pg>) -> Result<(BTreeSet<u32>, bool, bool), SiftError> {
        let bms_node = expressions::varnos(expr)?;

        let pr = planner_replaces(expr.cast())?;
        let ov = checks::outer_vars(expr.cast(), 0)? != 0;
        Ok((bms_set(bms_node), pr, ov))
    }
    fn sorts_or_having_raises(
        &mut self,
        chk: NodeOpt<'pg>,
        raw_having: NodeOpt<'pg>,
        allow_float_having: bool,
        where_raises: bool,
    ) -> Result<bool, SiftError> {
        if checks::sorts_raise(chk)? != 0 {
            return Ok(true);
        }
        let hv = client::fd_ptr(chk.cast(), FD_Q_HAVING).cast::<PgNode>();
        if !hv.is_null() && checks::query_expr_raises(chk, unsafe { borrow_node(hv) })? != 0 {
            if allow_float_having && !expr_has_preagg_raise_rs(self, raw_having, chk, false, true, where_raises)? {
                return Ok(false);
            }
            return Ok(true);
        }
        Ok(false)
    }
    fn inspect_tlist_entry(
        &mut self,
        chk: NodeOpt<'pg>,
        te_expr: NodeOpt<'pg>,
        raw_expr: NodeOpt<'pg>,
        orig_expr: NodeOpt<'pg>,
        skip_plain_agg: bool,
        quiet_args: bool,
    ) -> Result<TlistEntryProbe, SiftError> {
        let mr = checks::query_expr_raises(chk, te_expr)? != 0;
        if !mr {
            return Ok(TlistEntryProbe::default());
        }
        let has_aggs = client::fd_get(chk.cast(), FD_Q_HAS_AGGS) != 0;
        let pr = has_aggs && expr_has_preagg_raise_rs(self, raw_expr, chk, skip_plain_agg, true, quiet_args)?;
        let mut out = TlistEntryProbe { may_raise: true, preagg_raise: pr, ..TlistEntryProbe::default() };
        if orig_expr.is_some() && (!has_aggs || pr) {
            out.vnos = bms_set(expressions::varnos(te_expr)?);
            out.has_planner_replaces = planner_replaces(te_expr.cast())?;
            out.has_outer_vars = checks::outer_vars(te_expr.cast(), 0)? != 0;
            out.orig_has_lvl0_vars = expressions::vars_at_level(orig_expr, 0)? != 0;
            out.orig_bad_sublink = expr_probe_rs(orig_expr, 2, 0, 0)?;
            let stripped = strip_expr_sublink_rs(te_expr)?;
            out.stripped_may_raise = checks::query_expr_raises(chk, stripped)? != 0;
        }
        Ok(out)
    }
    fn te_kept_and_expr(&self, te: NodeOpt<'pg>, all: bool, used: NodeOpt<'pg>) -> (bool, NodeOpt<'pg>) {
        (cte_kept(te, all, used), unsafe { borrow_node(read::tle_expr(te.node())) })
    }
    fn te_by_resno(&self, tlist: NodeOpt<'pg>, attno: i16) -> NodeOpt<'pg> {
        unsafe {
            borrow_node(
                expressions::target_by_resno(tlist, attno as i64 as u64)
                    .map(|p: NodeOpt<'_>| p.cast::<PgNode>())
                    .unwrap_or(ptr::null_mut::<PgNode>()),
            )
        }
    }
    fn te_expr_only(&self, te: NodeOpt<'pg>) -> (bool, NodeOpt<'pg>) {
        (read::tle_resjunk(te.node()) != 0, unsafe { borrow_node(read::tle_expr(te.node())) })
    }
    fn has_any_sublink_in_expr(&mut self, expr: NodeOpt<'pg>) -> Result<bool, SiftError> {
        expr_probe_rs(expr, 1, 0, 0)
    }
    fn grouped_bounds_ok(&mut self, q: NodeOpt<'pg>) -> Result<bool, SiftError> {
        run_grouped_bounds_ok(self, q)
    }
    fn agg_arg_has_col(&mut self, expr: NodeOpt<'pg>, rti: u32, col: i16) -> Result<bool, SiftError> {
        expr_probe_rs(expr, 0, rti, col)
    }
    fn list_cons(&mut self, elem: NodeOpt<'pg>, list: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        Ok(expressions::prepend(elem, list)?)
    }
    fn expr_may_raise(&mut self, q: NodeOpt<'pg>, n: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::query_expr_raises(q, n)? != 0)
    }
    fn join_quals_raise(&mut self, _chk: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(false)
    }
    fn lateral_fn_after_body_ok(
        &mut self,
        f: NodeOpt<'pg>,
        rte: NodeOpt<'pg>,
        uncond_reach: NodeOpt<'pg>,
        stack: NodeOpt<'pg>,
        parents_tf: NodeOpt<'pg>,
        owner: NodeOpt<'pg>,
        body: NodeOpt<'pg>,
        name: NodeOpt<'pg>,
        safe_queries: NodeOpt<'pg>,
        where_raises_non_exact: bool,
    ) -> Result<(bool, bool), SiftError> {
        if f.is_none() || rte.is_none() {
            return Ok((false, false));
        }
        LeftLatCx {
            folded_cache: None,
            lat_q: f,
            owner,
            body,
            uncond_reach_rtis: uncond_reach,
            stack_list: stack,
            parents_top_first: parents_tf,
            safe_queries,
            // SAFETY: `name.node()` is null or a live NUL-terminated CTE name string.
            name_str: crate::plan::cte::leaf::cstr_string(unsafe {
                sift_pg_base::pg::borrow::PgRef::from_raw(name.cast())
            }),
            where_raises: where_raises_non_exact,
            is_jsonb_srf: Default::default(),
        }
        .function_after_body(rte)
    }
    fn where_qual_raises(&mut self, chk: NodeOpt<'pg>, qual: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::query_qual_raises(chk, qual)? != 0)
    }
    fn tlist_may_raise(&mut self, chk: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::query_expr_raises(chk, unsafe { borrow_node(read::query_target_list(chk.node())) })? != 0)
    }
    fn sorts_raise(&mut self, q: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::sorts_raise(q)? != 0)
    }
}
