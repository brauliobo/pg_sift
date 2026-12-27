#![cfg(feature = "host-pg")]
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::ir::ptr_u;
use crate::plan::bridge::pg_ast::{PgCteHost, bms_members, node_kind, pg_contain_volatile};
use crate::plan::cte::hoist::is_jsonb_srf_oid_rs;
use crate::plan::cte::leaf::{
    FD_AGG_COLLID, FD_AGG_DIRECTARGS, FD_AGG_DISTINCT, FD_AGG_FILTER, FD_AGG_KIND, FD_AGG_LVLSUP,
    FD_AGG_ORDER, FD_AGG_TYPE, FD_COALESCE_ARGS, FD_FROM_QUALS, FD_NTEST_ARG, FD_NTEST_ISROW,
    FD_NTEST_TYPE, FD_OPER_FUNCID, FD_Q_HAS_AGGS, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_TLIST,
    FD_RELABEL_ARG, FD_RTE_FUNCS, FD_RTE_GROUPEXPRS, FD_RTE_SEC_QUALS, FD_RTE_TABLEFUNC,
    FD_RTE_TABLESAMPLE, FD_RTE_VALUES, FD_RTF_EXPR, FD_SL_SUBSELECT, FD_SL_TESTEXPR, FD_SL_TYPE,
    NK_AGGREF, NK_COALESCE, NK_CONST, NK_FUNC, NK_NULLTEST, NK_OP, NK_QUERY, NK_RELABEL,
    NK_SUBLINK, NK_VAR, PG_AGGKIND_NORMAL, PG_NTEST_IS_NOT_NULL, PG_RTE_CTE, PG_RTE_SUBQUERY,
    PG_SL_ALL, PG_SL_ANY, PG_SL_EXISTS, PG_SL_EXPR, QTW_IGNORE_JOINALIASES, fd_get, fd_set,
    node_tags, p_bms_add, p_bms_empty, p_bms_free, p_list_free, p_list_make3, p_list_make4,
    p_list_vec, p_ptrs_to_list,
};
use crate::plan::cte::left::{run_lateral_fn_after_body_ok_rs, run_rte_subquery_rs};
use crate::plan::cte::tree::{
    WalkCtrl, body_may_raise, cte_kept, mutate_expr, planner_replaces, strip_sublinks,
    walk_children, walk_expr,
};
use crate::plan::host::client;
use crate::plan::host::client::read;
use crate::plan::host::cte;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use sift_host::SiftError;
use sift_plan_ir::cte::body_driver::run_grouped_bounds_ok;
use sift_plan_ir::cte::fold_driver::run_fold_consts;
use sift_plan_ir::cte::read_eval_driver::{
    CteReadEvalHost, TlistEntryProbe, run_drops_rows, run_float_agg_ok,
};
use sift_plan_ir::pg_ast::PgPtr;
use std::collections::BTreeSet;
fn expr_probe_rs(node: u64, mode: u8, rti: u32, col: i16) -> Result<bool, SiftError> {
    walk_expr(node, true, &mut |n| {
        let (_, k, _) = node_tags(n);
        if mode == 0
            && k == NK_AGGREF
            && fd_get(n, FD_AGG_LVLSUP) == 0
            && fd_get(n, FD_AGG_FILTER) == 0
        {
            for te in p_list_vec(read::agg_args(n)) {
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
            return Ok(if fd_get(n, FD_SL_TYPE) == PG_SL_ANY {
                WalkCtrl::Stop
            } else {
                WalkCtrl::Skip
            });
        }
        if mode == 2 && k == NK_SUBLINK {
            if fd_get(n, FD_SL_TYPE) != PG_SL_EXPR
                || checks::outer_vars(fd_get(n, FD_SL_SUBSELECT), 1)? != 0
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
            && run_float_agg_ok(host, pg_ptr(n), pg_ptr(chk), quiet_args)?
        {
            if checks::agg_raises(n)? != 0 {
                *stripped = true;
            }
            let p = checks::external_param(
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
            let ti = expressions::expression_info(pg_ptr(n))?;
            return Ok(Some(checks::external_param(ti[0], ti[1], ti[2])?));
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
    pg::ast_check_stack()?;
    if expressions::const_list(pg_ptr(node))? != 0 {
        return Ok(false);
    }
    let (_, k, _) = node_tags(node);
    if k == NK_AGGREF && fd_get(node, FD_AGG_LVLSUP) == 0 {
        let args = read::agg_args(node);
        let skip_p = skip_plain_agg
            && fd_get(node, FD_AGG_FILTER) == 0
            && fd_get(node, FD_AGG_DIRECTARGS) == 0
            && !pg_contain_volatile(pg_ptr(args))?
            && !planner_replaces(args)?;
        let skip_f =
            skip_float_agg && run_float_agg_ok(host, pg_ptr(node), pg_ptr(chk), quiet_args)?;
        if skip_p || skip_f {
            return Ok(false);
        }
        return Ok(checks::query_expr_raises(pg_ptr(chk), pg_ptr(node))? != 0);
    }
    if k == NK_SUBLINK || !expr_probe_rs(node, 3, 0, 0)? {
        return Ok(checks::query_expr_raises(pg_ptr(chk), pg_ptr(node))? != 0);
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
        let r = ptr_u(expressions::jointree_relids(n, 0)?);
        let ov = expressions::bitmap_overlap(pg_ptr(r), bms)? != 0;
        p_bms_free(r);
        Ok(ov)
    }
    fn qual_quiet_for_full_join(&mut self, q: PgPtr, quals: PgPtr) -> Result<bool, SiftError> {
        let ql = ptr_u(quals);
        Ok(checks::outer_refs(pg_ptr(ql), 0)? == 0
            && !planner_replaces(ql)?
            && !pg_contain_volatile(quals)?
            && checks::query_qual_raises(q, pg_ptr(ql))? == 0)
    }
    fn expr_relabel_or_coalesce_arg(&self, n: PgPtr) -> (u8, PgPtr) {
        let k = node_kind(n);
        let arg = if k == NK_RELABEL {
            client::fd_get(n.raw.cast(), FD_RELABEL_ARG)
        } else if k == NK_COALESCE {
            client::fd_get(n.raw.cast(), FD_COALESCE_ARGS)
        } else {
            0
        };
        (k, pg_ptr(arg))
    }
    fn merged_nonnull_quals(&mut self, q: PgPtr) -> Result<Option<Vec<PgPtr>>, SiftError> {
        let quals = fd_get(client::fd_get(q.raw.cast(), FD_Q_JOINTREE), FD_FROM_QUALS);
        if !self.qual_quiet_for_full_join(q, pg_ptr(quals))? {
            return Ok(None);
        }
        let lp = ptr_u(expressions::implicit_ands(pg_ptr(quals))?);
        Ok(Some(p_list_vec(lp).into_iter().map(pg_ptr).collect()))
    }
    fn qual_is_const_true_or_notnull(&self, c: PgPtr) -> (bool, bool, PgPtr) {
        let p = ptr_u(c);
        let (_, k, _) = node_tags(p);
        if k == NK_CONST {
            return (cte::is_true(p), false, PgPtr::default());
        }
        if k == NK_NULLTEST
            && fd_get(p, FD_NTEST_TYPE) == PG_NTEST_IS_NOT_NULL
            && fd_get(p, FD_NTEST_ISROW) == 0
        {
            return (false, true, pg_ptr(fd_get(p, FD_NTEST_ARG)));
        }
        (false, false, PgPtr::default())
    }
    fn cte_body_may_raise_pg(&mut self, chk: PgPtr) -> Result<bool, SiftError> {
        body_may_raise(ptr_u(chk))
    }
    fn has_any_sublink_in_expr(&mut self, expr: PgPtr) -> Result<bool, SiftError> {
        expr_probe_rs(ptr_u(expr), 1, 0, 0)
    }
    fn query_conds_implicit(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let quals = fd_get(client::fd_get(q.raw.cast(), FD_Q_JOINTREE), FD_FROM_QUALS);
        let lp = ptr_u(expressions::implicit_ands(pg_ptr(quals))?);
        Ok(p_list_vec(lp).into_iter().map(pg_ptr).collect())
    }
    fn having_non_agg_conds(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = ptr_u(expressions::implicit_ands(pg_ptr(client::fd_get(
            q.raw.cast(),
            FD_Q_HAVING,
        )))?);
        let mut out = Vec::new();
        for cl in p_list_vec(lp) {
            if expressions::aggs_at_level(pg_ptr(cl), 0)? == 0 {
                out.push(pg_ptr(cl));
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
        walk_expr(ptr_u(cond), true, &mut |n| {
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
            && expressions::bitmap_subset(pg_ptr(cols), folded)? != 0
            && !planner_replaces(ptr_u(cond))?;
        p_bms_free(cols);
        Ok(ok)
    }
    fn grouped_bounds_ok(&mut self, q: PgPtr) -> Result<bool, SiftError> {
        run_grouped_bounds_ok(self, q)
    }
    fn fold_having_keeps_rows(&mut self, q: PgPtr) -> Result<(bool, bool), SiftError> {
        let (ok, having) = run_fold_consts(
            self,
            pg_ptr(client::fd_get(q.raw.cast(), FD_Q_HAVING)),
            2,
            0,
        )?;
        if !ok {
            return Ok((false, false));
        }
        let lp = ptr_u(expressions::implicit_ands(having)?);
        let mut has_non_agg = false;
        for cl in p_list_vec(lp) {
            if expressions::aggs_at_level(pg_ptr(cl), 0)? == 0 {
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
        if client::node_tags(q.raw.cast(), false).1 == NK_QUERY {
            for c in walk_children(ptr_u(q), true, QTW_IGNORE_JOINALIASES)? {
                if run_drops_rows(self, pg_ptr(c), body)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if client::node_tags(q.raw.cast(), false).1 == NK_SUBLINK {
            let slt = client::fd_get(q.raw.cast(), FD_SL_TYPE);
            if matches!(slt, PG_SL_EXISTS | PG_SL_ANY | PG_SL_ALL) {
                return Ok(true);
            }
        }
        for c in walk_children(ptr_u(q), false, 0)? {
            if run_drops_rows(self, pg_ptr(c), body)? {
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
        let e = ptr_u(expressions::sort_expression(
            sgc,
            pg_ptr(read::query_target_list(ptr_u(q))),
        )?);
        Ok(node_tags(e).1 == NK_VAR
            && read::var_no(e) as u32 == rti
            && read::var_attno(e) as i16 == col
            && read::var_levelsup(e) == 0)
    }
    fn te_kept_and_expr(&self, te: PgPtr, all: bool, used: PgPtr) -> (bool, PgPtr) {
        (
            cte_kept(ptr_u(te), all, ptr_u(used)),
            pg_ptr(read::tle_expr(ptr_u(te))),
        )
    }
    fn agg_arg_has_col(&mut self, expr: PgPtr, rti: u32, col: i16) -> Result<bool, SiftError> {
        expr_probe_rs(ptr_u(expr), 0, rti, col)
    }
    fn rtf_is_jsonb_srf(&mut self, rtf: PgPtr) -> Result<bool, SiftError> {
        let fe = client::fd_get(rtf.raw.cast(), FD_RTF_EXPR);
        Ok(node_tags(fe).1 == NK_FUNC && is_jsonb_srf_oid_rs(read::func_id(fe) as u32)?)
    }
    fn rte_subquery_step(
        &mut self,
        q: PgPtr,
        stack: PgPtr,
        varno: u32,
    ) -> Result<Option<(PgPtr, PgPtr)>, SiftError> {
        let stk = client::ptr_list_vec(stack.raw.cast());
        if let Some((sub, new_stk)) = run_rte_subquery_rs(ptr_u(q), &stk, varno as i32, true)? {
            let sl = p_ptrs_to_list(&new_stk)?;
            return Ok(Some((pg_ptr(sub), pg_ptr(sl))));
        }
        Ok(None)
    }
    fn list_free(&mut self, list: PgPtr) {
        p_list_free(ptr_u(list));
    }
    fn list_cons(&mut self, elem: PgPtr, list: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(expressions::prepend(elem, list)?)
    }
    fn te_by_resno(&self, tlist: PgPtr, attno: i16) -> PgPtr {
        pg_ptr(
            expressions::target_by_resno(tlist, attno as i64 as u64)
                .map(ptr_u)
                .unwrap_or(0),
        )
    }
    fn expr_op_or_func_info(&mut self, n: PgPtr) -> Result<(u32, PgPtr), SiftError> {
        if client::node_tags(n.raw.cast(), false).1 == NK_OP {
            pg::ast_set_op(n.raw.cast())?;
            Ok((
                client::fd_get(n.raw.cast(), FD_OPER_FUNCID) as u32,
                pg_ptr(read::op_args(ptr_u(n))),
            ))
        } else {
            Ok((
                read::func_id(ptr_u(n)) as u32,
                pg_ptr(read::func_args(ptr_u(n))),
            ))
        }
    }
    fn expr_may_raise(&mut self, q: PgPtr, n: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::query_expr_raises(q, n)? != 0)
    }
    fn aggref_float_info(&mut self, a: PgPtr) -> Result<(u32, u32, PgPtr), SiftError> {
        let p = ptr_u(a);
        let args = read::agg_args(p);
        let fid = read::agg_fnoid(p) as u32;
        let flags = u32::from(fd_get(p, FD_AGG_KIND) == PG_AGGKIND_NORMAL)
            | (u32::from(checks::sort_raises(pg_ptr(fd_get(p, FD_AGG_ORDER)), pg_ptr(args))? != 0)
                << 1)
            | (u32::from(
                checks::sort_raises(pg_ptr(fd_get(p, FD_AGG_DISTINCT)), pg_ptr(args))? != 0,
            ) << 2);
        let l3 = p_list_make3(fd_get(p, FD_AGG_DIRECTARGS), args, fd_get(p, FD_AGG_FILTER))?;
        Ok((fid, flags, pg_ptr(l3)))
    }
    fn te_expr_only(&self, te: PgPtr) -> (bool, PgPtr) {
        (
            read::tle_resjunk(ptr_u(te)) != 0,
            pg_ptr(read::tle_expr(ptr_u(te))),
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
        let chk = ptr_u(expressions::copy_node(f)?);
        let tail = ptr_u(expressions::copy_tail(stack, 1)?);
        crate::ile::jsonb::strip_srfs(chk, tail, ptr_u(owner), ptr_u(body), ptr_u(name))?;
        strip_sublinks(chk, true)?;
        let raw_tlist = read::query_target_list(chk);
        let raw_having = fd_get(chk, FD_Q_HAVING);
        let mut stripped = false;
        if strip_float {
            let nt = strip_safe_aggs_rs(self, raw_tlist, chk, quiet_args, &mut stripped)?;
            fd_set(chk, FD_Q_TLIST, nt)?;
            if strip_having {
                let nh = strip_safe_aggs_rs(self, raw_having, chk, quiet_args, &mut false)?;
                fd_set(chk, FD_Q_HAVING, nh)?;
            }
        }
        Ok((pg_ptr(chk), pg_ptr(raw_tlist), pg_ptr(raw_having), stripped))
    }
    fn join_quals_raise(&mut self, _chk: PgPtr) -> Result<bool, SiftError> {
        Ok(false)
    }
    fn rte_fn_raises(&mut self, chk: PgPtr, rte: PgPtr) -> Result<bool, SiftError> {
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let nq = expressions::alloc_zero(q_sz)?;
        expressions::copy_bytes(nq, ptr_u(chk), q_sz)?;
        fd_set(nq, FD_Q_JOINTREE, 0)?;
        let r = checks::query_expr_raises(
            pg_ptr(nq),
            pg_ptr(client::fd_get(rte.raw.cast(), FD_RTE_FUNCS)),
        )? != 0;
        pg::free(nq as *mut _)?;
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
            ptr_u(f),
            ptr_u(rte),
            ptr_u(uncond_reach),
            ptr_u(stack),
            ptr_u(parents_tf),
            ptr_u(owner),
            ptr_u(body),
            ptr_u(name),
            ptr_u(safe_queries),
            where_raises_non_exact,
        )
    }
    fn rte_other_raises(&mut self, chk: PgPtr, rte: PgPtr) -> Result<bool, SiftError> {
        let rk = read::rte_kind(ptr_u(rte));
        if rk != PG_RTE_SUBQUERY && rk != PG_RTE_CTE && checks::rte_raises(rte)? != 0 {
            return Ok(true);
        }
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let nq = expressions::alloc_zero(q_sz)?;
        expressions::copy_bytes(nq, ptr_u(chk), q_sz)?;
        fd_set(nq, FD_Q_JOINTREE, 0)?;
        let l4 = p_list_make4(
            client::fd_get(rte.raw.cast(), FD_RTE_VALUES),
            client::fd_get(rte.raw.cast(), FD_RTE_SEC_QUALS),
            client::fd_get(rte.raw.cast(), FD_RTE_TABLESAMPLE),
            client::fd_get(rte.raw.cast(), FD_RTE_TABLEFUNC),
        )?;
        let mut r = checks::query_expr_raises(pg_ptr(nq), pg_ptr(l4))? != 0;
        p_list_free(l4);
        pg::free(nq as *mut _)?;
        if !r {
            let ge = client::fd_get(rte.raw.cast(), FD_RTE_GROUPEXPRS);
            if ge != 0 && checks::query_qual_raises(chk, pg_ptr(ge))? != 0 {
                r = true;
            }
        }
        Ok(r)
    }
    fn where_qual_raises(&mut self, chk: PgPtr, qual: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::query_qual_raises(chk, qual)? != 0)
    }
    fn pull_expr_varnos(&mut self, expr: PgPtr) -> Result<(BTreeSet<u32>, bool, bool), SiftError> {
        let bms = ptr_u(expressions::varnos(expr)?);
        let pr = planner_replaces(ptr_u(expr))?;
        let ov = checks::outer_vars(ptr_u(expr), 0)? != 0;
        Ok((bms_set(pg_ptr(bms)), pr, ov))
    }
    fn sorts_or_having_raises(
        &mut self,
        chk: PgPtr,
        raw_having: PgPtr,
        allow_float_having: bool,
        where_raises: bool,
    ) -> Result<bool, SiftError> {
        if checks::sorts_raise(chk)? != 0 {
            return Ok(true);
        }
        let hv = client::fd_get(chk.raw.cast(), FD_Q_HAVING);
        if hv != 0 && checks::query_expr_raises(chk, pg_ptr(hv))? != 0 {
            if allow_float_having
                && !expr_has_preagg_raise_rs(
                    self,
                    ptr_u(raw_having),
                    ptr_u(chk),
                    false,
                    true,
                    where_raises,
                )?
            {
                return Ok(false);
            }
            return Ok(true);
        }
        Ok(false)
    }
    fn tlist_may_raise(&mut self, chk: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::query_expr_raises(chk, pg_ptr(read::query_target_list(ptr_u(chk))))? != 0)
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
        let mr = checks::query_expr_raises(chk, te_expr)? != 0;
        if !mr {
            return Ok(TlistEntryProbe::default());
        }
        let has_aggs = client::fd_get(chk.raw.cast(), FD_Q_HAS_AGGS) != 0;
        let pr = has_aggs
            && expr_has_preagg_raise_rs(
                self,
                ptr_u(raw_expr),
                ptr_u(chk),
                skip_plain_agg,
                true,
                quiet_args,
            )?;
        let mut out = TlistEntryProbe {
            may_raise: true,
            preagg_raise: pr,
            ..TlistEntryProbe::default()
        };
        if !orig_expr.is_null() && (!has_aggs || pr) {
            out.vnos = bms_set(expressions::varnos(te_expr)?);
            out.has_planner_replaces = planner_replaces(ptr_u(te_expr))?;
            out.has_outer_vars = checks::outer_vars(ptr_u(te_expr), 0)? != 0;
            out.orig_has_lvl0_vars = expressions::vars_at_level(orig_expr, 0)? != 0;
            out.orig_bad_sublink = expr_probe_rs(ptr_u(orig_expr), 2, 0, 0)?;
            let stripped = strip_expr_sublink_rs(ptr_u(te_expr))?;
            out.stripped_may_raise = checks::query_expr_raises(chk, pg_ptr(stripped))? != 0;
        }
        Ok(out)
    }
    fn sorts_raise(&mut self, q: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::sorts_raise(q)? != 0)
    }
}
