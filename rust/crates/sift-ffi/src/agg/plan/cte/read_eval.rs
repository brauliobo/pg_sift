//! Safe Rust adapter for `sift-plan-ir::cte_read_eval`, backed by
//! `pl_cte_leaf`, `pl_cte_tree`, and direct Rust calls (zero C eval dispatcher).

#![cfg(feature = "host-pg")]

use std::collections::BTreeSet;

use sift_abi::pg::BOOLOID;
use sift_host::SiftError;
use sift_plan_ir::cte_body_driver::run_grouped_bounds_ok;
use sift_plan_ir::cte_fold_driver::run_fold_consts;
use sift_plan_ir::cte_read_eval_driver::{
    CteReadEvalHost, TlistEntryProbe, run_drops_rows, run_float_agg_ok,
};
use sift_plan_ir::pg_ast::PgPtr;

use crate::agg::plan::bridge::pg_ast_host::{
    PgCteHost, bms_members, node_kind, pg_contain_volatile,
};
use crate::agg::plan::cte::engines::{run_lateral_fn_after_body_ok_rs, run_rte_subquery_rs};
use crate::agg::plan::cte::hoist::is_jsonb_srf_oid_rs;
use crate::agg::plan::cte::leaf::{
    FD_AGG_ARGS, FD_AGG_COLLID, FD_AGG_DIRECTARGS, FD_AGG_DISTINCT, FD_AGG_FILTER, FD_AGG_FNOID,
    FD_AGG_KIND, FD_AGG_LVLSUP, FD_AGG_ORDER, FD_AGG_TYPE, FD_COALESCE_ARGS, FD_FE_ARGS,
    FD_FE_FUNCID, FD_FROM_QUALS, FD_NTEST_ARG, FD_NTEST_ISROW, FD_NTEST_TYPE, FD_OP_ARGS,
    FD_OP_FUNCID, FD_Q_HAS_AGGS, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_TLIST, FD_RELABEL_ARG,
    FD_RTE_FUNCS, FD_RTE_GROUPEXPRS, FD_RTE_KIND, FD_RTE_SEC_QUALS, FD_RTE_TABLEFUNC,
    FD_RTE_TABLESAMPLE, FD_RTE_VALUES, FD_RTF_EXPR, FD_SL_SUBSELECT, FD_SL_TESTEXPR, FD_SL_TYPE,
    FD_TE_EXPR, FD_TE_RESJUNK, FD_VAR_ATTNO, FD_VAR_LVLSUP, FD_VAR_NO, NK_AGGREF, NK_COALESCE,
    NK_CONST, NK_FUNC, NK_NULLTEST, NK_OP, NK_QUERY, NK_RELABEL, NK_SUBLINK, NK_VAR,
    PG_AGGKIND_NORMAL, PG_NTEST_IS_NOT_NULL, PG_RTE_CTE, PG_RTE_SUBQUERY, PG_SL_ALL, PG_SL_ANY,
    PG_SL_EXISTS, PG_SL_EXPR, QTW_IGNORE_JOINALIASES, fd_get, fd_set, leaf, node_tags, p_bms_add,
    p_bms_empty, p_bms_free, p_list_free, p_list_make3, p_list_make4, p_list_vec, p_ptrs_to_list,
    pred, pred_full, void_op,
};
use crate::agg::plan::cte::tree::{
    WalkCtrl, body_may_raise, cte_kept, mutate_expr, planner_replaces, strip_sublinks,
    walk_children, walk_expr,
};

fn expr_probe_rs(node: u64, mode: u8, rti: u32, col: i16) -> Result<bool, SiftError> {
    walk_expr(node, true, &mut |n| {
        let (_, k, _) = node_tags(n);
        if mode == 0
            && k == NK_AGGREF
            && fd_get(n, FD_AGG_LVLSUP) == 0
            && fd_get(n, FD_AGG_FILTER) == 0
        {
            for te in p_list_vec(fd_get(n, FD_AGG_ARGS)) {
                let e = fd_get(te, FD_TE_EXPR);
                if node_tags(e).1 == NK_VAR
                    && fd_get(e, FD_VAR_NO) as u32 == rti
                    && fd_get(e, FD_VAR_ATTNO) as i16 == col
                    && fd_get(e, FD_VAR_LVLSUP) == 0
                {
                    return Ok(WalkCtrl::Stop);
                }
            }
        }
        if mode == 1 && k == NK_SUBLINK {
            return Ok(if fd_get(n, FD_SL_TYPE) == PG_SL_ANY {
                WalkCtrl::Stop
            } else {
                WalkCtrl::Skip
            });
        }
        if mode == 2 && k == NK_SUBLINK {
            if fd_get(n, FD_SL_TYPE) != PG_SL_EXPR
                || pred(32, fd_get(n, FD_SL_SUBSELECT), 1, 0)? != 0
            {
                return Ok(WalkCtrl::Stop);
            }
            if expr_probe_rs(fd_get(n, FD_SL_TESTEXPR), 2, 0, 0)? {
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

fn strip_safe_aggs_rs(
    host: &mut PgCteHost,
    node: u64,
    chk: u64,
    quiet_args: bool,
    stripped: &mut bool,
) -> Result<u64, SiftError> {
    mutate_expr(node, &mut |n| {
        if node_tags(n).1 == NK_AGGREF
            && fd_get(n, FD_AGG_LVLSUP) == 0
            && run_float_agg_ok(host, PgPtr(n), PgPtr(chk), quiet_args)?
        {
            if pred(18, n, 0, 0)? != 0 {
                *stripped = true;
            }
            let p = pred(
                133,
                fd_get(n, FD_AGG_TYPE),
                (-1i32) as i64 as u64,
                fd_get(n, FD_AGG_COLLID),
            )?;
            return Ok(Some(p));
        }
        Ok(None)
    })
}

fn strip_expr_sublink_rs(node: u64) -> Result<u64, SiftError> {
    mutate_expr(node, &mut |n| {
        let (_, k, _) = node_tags(n);
        if k == NK_SUBLINK && fd_get(n, FD_SL_TYPE) == PG_SL_EXPR {
            let ti = pred_full(71, &[n])?;
            return Ok(Some(pred(133, ti[0], ti[1], ti[2])?));
        }
        if k == NK_QUERY {
            return Ok(Some(n));
        }
        Ok(None)
    })
}

fn expr_has_preagg_raise_rs(
    host: &mut PgCteHost,
    node: u64,
    chk: u64,
    skip_plain_agg: bool,
    skip_float_agg: bool,
    quiet_args: bool,
) -> Result<bool, SiftError> {
    if node == 0 {
        return Ok(false);
    }
    void_op(13, &[])?;
    if pred(44, node, 0, 0)? != 0 {
        return Ok(false);
    }
    let (_, k, _) = node_tags(node);
    if k == NK_AGGREF && fd_get(node, FD_AGG_LVLSUP) == 0 {
        let args = fd_get(node, FD_AGG_ARGS);
        let skip_p = skip_plain_agg
            && fd_get(node, FD_AGG_FILTER) == 0
            && fd_get(node, FD_AGG_DIRECTARGS) == 0
            && !pg_contain_volatile(PgPtr(args))?
            && !planner_replaces(args)?;
        let skip_f = skip_float_agg && run_float_agg_ok(host, PgPtr(node), PgPtr(chk), quiet_args)?;
        if skip_p || skip_f {
            return Ok(false);
        }
        return Ok(pred(5, chk, node, 0)? != 0);
    }
    if k == NK_SUBLINK || !expr_probe_rs(node, 3, 0, 0)? {
        return Ok(pred(5, chk, node, 0)? != 0);
    }
    for c in walk_children(node, false, 0)? {
        if expr_has_preagg_raise_rs(host, c, chk, skip_plain_agg, skip_float_agg, quiet_args)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn bms_set(bms: PgPtr) -> BTreeSet<u32> {
    bms_members(bms).into_iter().collect()
}

impl CteReadEvalHost for PgCteHost {
    fn relids_overlap(&mut self, n: PgPtr, bms: PgPtr) -> Result<bool, SiftError> {
        let r = pred(46, n.0, 0, 0)?;
        let ov = pred(91, r, bms.0, 0)? != 0;
        p_bms_free(r);
        Ok(ov)
    }

    fn qual_quiet_for_full_join(&mut self, q: PgPtr, quals: PgPtr) -> Result<bool, SiftError> {
        let ql = quals.0;
        Ok(pred(107, ql, 0, 0)? == 0
            && !planner_replaces(ql)?
            && !pg_contain_volatile(quals)?
            && pred(6, q.0, ql, 0)? == 0)
    }

    fn expr_relabel_or_coalesce_arg(&self, n: PgPtr) -> (u8, PgPtr) {
        let k = node_kind(n);
        let arg = if k == NK_RELABEL {
            fd_get(n.0, FD_RELABEL_ARG)
        } else if k == NK_COALESCE {
            fd_get(n.0, FD_COALESCE_ARGS)
        } else {
            0
        };
        (k, PgPtr(arg))
    }

    fn merged_nonnull_quals(&mut self, q: PgPtr) -> Result<Option<Vec<PgPtr>>, SiftError> {
        let quals = fd_get(fd_get(q.0, FD_Q_JOINTREE), FD_FROM_QUALS);
        if !self.qual_quiet_for_full_join(q, PgPtr(quals))? {
            return Ok(None);
        }
        let lp = pred(102, quals, 0, 0)?;
        Ok(Some(p_list_vec(lp).into_iter().map(PgPtr).collect()))
    }

    fn qual_is_const_true_or_notnull(&self, c: PgPtr) -> (bool, bool, PgPtr) {
        let p = c.0;
        let (_, k, _) = node_tags(p);
        if k == NK_CONST {
            let ci = leaf(10, &[p, 0]).unwrap_or([1; 8]);
            return (
                ci[0] == 0 && ci[1] as u32 == BOOLOID && ci[2] != 0,
                false,
                PgPtr::default(),
            );
        }
        if k == NK_NULLTEST
            && fd_get(p, FD_NTEST_TYPE) == PG_NTEST_IS_NOT_NULL
            && fd_get(p, FD_NTEST_ISROW) == 0
        {
            return (false, true, PgPtr(fd_get(p, FD_NTEST_ARG)));
        }
        (false, false, PgPtr::default())
    }

    fn cte_body_may_raise_pg(&mut self, chk: PgPtr) -> Result<bool, SiftError> {
        body_may_raise(chk.0)
    }

    fn has_any_sublink_in_expr(&mut self, expr: PgPtr) -> Result<bool, SiftError> {
        expr_probe_rs(expr.0, 1, 0, 0)
    }

    fn query_conds_implicit(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let quals = fd_get(fd_get(q.0, FD_Q_JOINTREE), FD_FROM_QUALS);
        let lp = pred(102, quals, 0, 0)?;
        Ok(p_list_vec(lp).into_iter().map(PgPtr).collect())
    }

    fn having_non_agg_conds(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = pred(102, fd_get(q.0, FD_Q_HAVING), 0, 0)?;
        let mut out = Vec::new();
        for cl in p_list_vec(lp) {
            if pred(2, cl, 0, 0)? == 0 {
                out.push(PgPtr(cl));
            }
        }
        Ok(out)
    }

    fn cond_on_folded_ok(
        &mut self,
        cond: PgPtr,
        rti: u32,
        folded: PgPtr,
    ) -> Result<bool, SiftError> {
        let mut all = false;
        let mut cols = 0u64;
        walk_expr(cond.0, true, &mut |n| {
            let (_, k, _) = node_tags(n);
            if k == NK_VAR {
                if fd_get(n, FD_VAR_NO) as u32 == rti && fd_get(n, FD_VAR_LVLSUP) == 0 {
                    let att = fd_get(n, FD_VAR_ATTNO) as i32;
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
            && pred(92, cols, folded.0, 0)? != 0
            && !planner_replaces(cond.0)?;
        p_bms_free(cols);
        Ok(ok)
    }

    fn grouped_bounds_ok(&mut self, q: PgPtr) -> Result<bool, SiftError> {
        run_grouped_bounds_ok(self, q)
    }

    fn fold_having_keeps_rows(&mut self, q: PgPtr) -> Result<(bool, bool), SiftError> {
        let (ok, having) = run_fold_consts(self, PgPtr(fd_get(q.0, FD_Q_HAVING)), 2, 0)?;
        if !ok {
            return Ok((false, false));
        }
        let lp = pred(102, having.0, 0, 0)?;
        let mut has_non_agg = false;
        for cl in p_list_vec(lp) {
            if pred(2, cl, 0, 0)? == 0 {
                has_non_agg = true;
                break;
            }
        }
        Ok((true, has_non_agg))
    }

    fn expr_has_early_stop_sublink(&mut self, _n: PgPtr) -> Result<bool, SiftError> {
        Ok(false)
    }

    fn query_exprs_drop_rows(&mut self, q: PgPtr, body: PgPtr) -> Result<bool, SiftError> {
        if node_tags(q.0).1 == NK_QUERY {
            for c in walk_children(q.0, true, QTW_IGNORE_JOINALIASES)? {
                if run_drops_rows(self, PgPtr(c), body)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if node_tags(q.0).1 == NK_SUBLINK {
            let slt = fd_get(q.0, FD_SL_TYPE);
            if matches!(slt, PG_SL_EXISTS | PG_SL_ANY | PG_SL_ALL) {
                return Ok(true);
            }
        }
        for c in walk_children(q.0, false, 0)? {
            if run_drops_rows(self, PgPtr(c), body)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn sgc_expr_is_col(
        &mut self,
        q: PgPtr,
        sgc: PgPtr,
        rti: u32,
        col: i16,
    ) -> Result<bool, SiftError> {
        let e = pred(42, sgc.0, fd_get(q.0, FD_Q_TLIST), 0)?;
        Ok(node_tags(e).1 == NK_VAR
            && fd_get(e, FD_VAR_NO) as u32 == rti
            && fd_get(e, FD_VAR_ATTNO) as i16 == col
            && fd_get(e, FD_VAR_LVLSUP) == 0)
    }

    fn te_kept_and_expr(&self, te: PgPtr, all: bool, used: PgPtr) -> (bool, PgPtr) {
        (cte_kept(te.0, all, used.0), PgPtr(fd_get(te.0, FD_TE_EXPR)))
    }

    fn agg_arg_has_col(&mut self, expr: PgPtr, rti: u32, col: i16) -> Result<bool, SiftError> {
        expr_probe_rs(expr.0, 0, rti, col)
    }

    fn rtf_is_jsonb_srf(&mut self, rtf: PgPtr) -> Result<bool, SiftError> {
        let fe = fd_get(rtf.0, FD_RTF_EXPR);
        Ok(node_tags(fe).1 == NK_FUNC && is_jsonb_srf_oid_rs(fd_get(fe, FD_FE_FUNCID) as u32)?)
    }

    fn rte_subquery_step(
        &mut self,
        q: PgPtr,
        stack: PgPtr,
        varno: u32,
    ) -> Result<Option<(PgPtr, PgPtr)>, SiftError> {
        let stk = p_list_vec(stack.0);
        if let Some((sub, new_stk)) = run_rte_subquery_rs(q.0, &stk, varno as i32, true)? {
            let sl = p_ptrs_to_list(&new_stk)?;
            return Ok(Some((PgPtr(sub), PgPtr(sl))));
        }
        Ok(None)
    }

    fn list_free(&mut self, list: PgPtr) {
        p_list_free(list.0);
    }

    fn list_cons(&mut self, elem: PgPtr, list: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(PgPtr(pred(81, elem.0, list.0, 0)?))
    }

    fn te_by_resno(&self, tlist: PgPtr, attno: i16) -> PgPtr {
        PgPtr(pred(105, tlist.0, attno as i64 as u64, 0).unwrap_or(0))
    }

    fn expr_op_or_func_info(&mut self, n: PgPtr) -> Result<(u32, PgPtr), SiftError> {
        if node_tags(n.0).1 == NK_OP {
            void_op(8, &[n.0])?;
            Ok((
                fd_get(n.0, FD_OP_FUNCID) as u32,
                PgPtr(fd_get(n.0, FD_OP_ARGS)),
            ))
        } else {
            Ok((
                fd_get(n.0, FD_FE_FUNCID) as u32,
                PgPtr(fd_get(n.0, FD_FE_ARGS)),
            ))
        }
    }

    fn expr_may_raise(&mut self, q: PgPtr, n: PgPtr) -> Result<bool, SiftError> {
        Ok(pred(5, q.0, n.0, 0)? != 0)
    }

    fn aggref_float_info(&mut self, a: PgPtr) -> Result<(u32, u32, PgPtr), SiftError> {
        let p = a.0;
        let args = fd_get(p, FD_AGG_ARGS);
        let fid = fd_get(p, FD_AGG_FNOID) as u32;
        let flags = u32::from(fd_get(p, FD_AGG_KIND) == PG_AGGKIND_NORMAL)
            | (u32::from(pred(27, fd_get(p, FD_AGG_ORDER), args, 0)? != 0) << 1)
            | (u32::from(pred(27, fd_get(p, FD_AGG_DISTINCT), args, 0)? != 0) << 2);
        let l3 = p_list_make3(fd_get(p, FD_AGG_DIRECTARGS), args, fd_get(p, FD_AGG_FILTER))?;
        Ok((fid, flags, PgPtr(l3)))
    }

    fn te_expr_only(&self, te: PgPtr) -> (bool, PgPtr) {
        (
            fd_get(te.0, FD_TE_RESJUNK) != 0,
            PgPtr(fd_get(te.0, FD_TE_EXPR)),
        )
    }

    fn prepare_chk_query(
        &mut self,
        f: PgPtr,
        stack: PgPtr,
        owner: PgPtr,
        body: PgPtr,
        name: PgPtr,
        strip_float: bool,
        quiet_args: bool,
        strip_having: bool,
    ) -> Result<(PgPtr, PgPtr, PgPtr, bool), SiftError> {
        let chk = pred(63, f.0, 0, 0)?;
        let tail = pred(80, stack.0, 1, 0)?;
        void_op(6, &[chk, tail, owner.0, body.0, name.0])?;
        strip_sublinks(chk, true)?;
        let raw_tlist = fd_get(chk, FD_Q_TLIST);
        let raw_having = fd_get(chk, FD_Q_HAVING);
        let mut stripped = false;
        if strip_float {
            let nt = strip_safe_aggs_rs(self, raw_tlist, chk, quiet_args, &mut stripped)?;
            fd_set(chk, FD_Q_TLIST, nt)?;
            if strip_having {
                let nh = strip_safe_aggs_rs(self, raw_having, chk, quiet_args, &mut stripped)?;
                fd_set(chk, FD_Q_HAVING, nh)?;
            }
        }
        Ok((PgPtr(chk), PgPtr(raw_tlist), PgPtr(raw_having), stripped))
    }

    fn join_quals_raise(&mut self, _chk: PgPtr) -> Result<bool, SiftError> {
        Ok(false)
    }

    fn rte_fn_raises(&mut self, chk: PgPtr, rte: PgPtr) -> Result<bool, SiftError> {
        let q_sz = (pred(151, 0, 0, 0)? >> 32) & 0xffff;
        let nq = pred(64, q_sz, 0, 0)?;
        pred(150, nq, chk.0, q_sz)?;
        fd_set(nq, FD_Q_JOINTREE, 0)?;
        let r = pred(5, nq, fd_get(rte.0, FD_RTE_FUNCS), 0)? != 0;
        void_op(5, &[nq])?;
        Ok(r)
    }

    fn lateral_fn_after_body_ok(
        &mut self,
        f: PgPtr,
        rte: PgPtr,
        uncond_reach: PgPtr,
        stack: PgPtr,
        parents_tf: PgPtr,
        owner: PgPtr,
        body: PgPtr,
        name: PgPtr,
        safe_queries: PgPtr,
        where_raises_non_exact: bool,
    ) -> Result<(bool, bool), SiftError> {
        run_lateral_fn_after_body_ok_rs(
            f.0,
            rte.0,
            uncond_reach.0,
            stack.0,
            parents_tf.0,
            owner.0,
            body.0,
            name.0,
            safe_queries.0,
            where_raises_non_exact,
        )
    }

    fn rte_other_raises(&mut self, chk: PgPtr, rte: PgPtr) -> Result<bool, SiftError> {
        let rk = fd_get(rte.0, FD_RTE_KIND);
        if rk != PG_RTE_SUBQUERY && rk != PG_RTE_CTE && pred(21, rte.0, 0, 0)? != 0 {
            return Ok(true);
        }
        let q_sz = (pred(151, 0, 0, 0)? >> 32) & 0xffff;
        let nq = pred(64, q_sz, 0, 0)?;
        pred(150, nq, chk.0, q_sz)?;
        fd_set(nq, FD_Q_JOINTREE, 0)?;
        let l4 = p_list_make4(
            fd_get(rte.0, FD_RTE_VALUES),
            fd_get(rte.0, FD_RTE_SEC_QUALS),
            fd_get(rte.0, FD_RTE_TABLESAMPLE),
            fd_get(rte.0, FD_RTE_TABLEFUNC),
        )?;
        let mut r = pred(5, nq, l4, 0)? != 0;
        p_list_free(l4);
        void_op(5, &[nq])?;
        if !r {
            let ge = fd_get(rte.0, FD_RTE_GROUPEXPRS);
            if ge != 0 && pred(6, chk.0, ge, 0)? != 0 {
                r = true;
            }
        }
        Ok(r)
    }

    fn where_qual_raises(&mut self, chk: PgPtr, qual: PgPtr) -> Result<bool, SiftError> {
        Ok(pred(6, chk.0, qual.0, 0)? != 0)
    }

    fn pull_expr_varnos(&mut self, expr: PgPtr) -> Result<(BTreeSet<u32>, bool, bool), SiftError> {
        let bms = pred(104, expr.0, 0, 0)?;
        let pr = planner_replaces(expr.0)?;
        let ov = pred(32, expr.0, 0, 0)? != 0;
        Ok((bms_set(PgPtr(bms)), pr, ov))
    }

    fn sorts_or_having_raises(
        &mut self,
        chk: PgPtr,
        raw_having: PgPtr,
        allow_float_having: bool,
        where_raises: bool,
    ) -> Result<bool, SiftError> {
        if pred(7, chk.0, 0, 0)? != 0 {
            return Ok(true);
        }
        let hv = fd_get(chk.0, FD_Q_HAVING);
        if hv != 0 && pred(5, chk.0, hv, 0)? != 0 {
            if allow_float_having
                && !expr_has_preagg_raise_rs(self, raw_having.0, chk.0, false, true, where_raises)?
            {
                return Ok(false);
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn tlist_may_raise(&mut self, chk: PgPtr) -> Result<bool, SiftError> {
        Ok(pred(5, chk.0, fd_get(chk.0, FD_Q_TLIST), 0)? != 0)
    }

    fn inspect_tlist_entry(
        &mut self,
        chk: PgPtr,
        te_expr: PgPtr,
        raw_expr: PgPtr,
        orig_expr: PgPtr,
        skip_plain_agg: bool,
        quiet_args: bool,
    ) -> Result<TlistEntryProbe, SiftError> {
        let mr = pred(5, chk.0, te_expr.0, 0)? != 0;
        if !mr {
            return Ok(TlistEntryProbe::default());
        }
        let has_aggs = fd_get(chk.0, FD_Q_HAS_AGGS) != 0;
        let pr = has_aggs
            && expr_has_preagg_raise_rs(self, raw_expr.0, chk.0, skip_plain_agg, true, quiet_args)?;
        let mut out = TlistEntryProbe {
            may_raise: true,
            preagg_raise: pr,
            ..TlistEntryProbe::default()
        };
        if !orig_expr.is_null() && (!has_aggs || pr) {
            out.vnos = bms_set(PgPtr(pred(104, te_expr.0, 0, 0)?));
            out.has_planner_replaces = planner_replaces(te_expr.0)?;
            out.has_outer_vars = pred(32, te_expr.0, 0, 0)? != 0;
            out.orig_has_lvl0_vars = pred(110, orig_expr.0, 0, 0)? != 0;
            out.orig_bad_sublink = expr_probe_rs(orig_expr.0, 2, 0, 0)?;
            let stripped = strip_expr_sublink_rs(te_expr.0)?;
            out.stripped_may_raise = pred(5, chk.0, stripped, 0)? != 0;
        }
        Ok(out)
    }

    fn sorts_raise(&mut self, q: PgPtr) -> Result<bool, SiftError> {
        Ok(pred(7, q.0, 0, 0)? != 0)
    }
}
