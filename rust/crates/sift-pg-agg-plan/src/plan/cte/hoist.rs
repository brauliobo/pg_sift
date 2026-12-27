#![cfg(feature = "host-pg")]
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::ir::ptr_u;
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::pg_ast::pg_list_from;
use crate::plan::cte::engines::resolve_values_rtes_rs;
use crate::plan::cte::leaf::{
    FD_AGG_LVLSUP, FD_ALIAS_COLNAMES, FD_CTE_COLCOLLS, FD_CTE_COLNAMES, FD_CTE_COLTYPES,
    FD_CTE_COLTYPMODS, FD_CTE_MAT, FD_CTE_NAME, FD_CTE_QUERY, FD_CTE_REFCOUNT, FD_FE_LOC,
    FD_FROM_LIST, FD_FROM_QUALS, FD_FSCAN_FUNCS, FD_GF_LVLSUP, FD_PHV_LVLSUP, FD_PINFO_PARSE,
    FD_Q_CTES, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_RTE_ALIAS, FD_RTE_COLCOLLS,
    FD_RTE_COLTYPES, FD_RTE_COLTYPMODS, FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_EREF,
    FD_RTE_IN_FROM, FD_RTE_KIND, FD_RTE_SEC_QUALS, FD_RTE_SELF_REF, FD_RTE_SUBQUERY, FD_RTF_EXPR,
    FD_SL_SUBSELECT, FD_SL_TESTEXPR, FD_SL_TYPE, FD_TE_RESNAME, NK_AGGREF, NK_FUNC, NK_GF, NK_PHV,
    NK_QUERY, NK_RTE, NK_SUBLINK, NK_VAR, PG_CTE_MAT_ALWAYS, PG_RTE_CTE, PG_RTE_SUBQUERY,
    PG_SL_ANY, QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES,
    QTW_IGNORE_RT_SUBQUERIES, cstr_u64, deferred_fence_new, deferred_fence_ref, fd_get, fd_set,
    node_tags, p_bms_add, p_lappend, p_list_free, p_list_len, p_list_nth, p_list_nth_int,
    p_list_nth_oid, p_list_vec, with_cstr,
};
use crate::plan::cte::tree::{
    PlanWalkAct, WalkCtrl, make_int_const, make_tle, make_var, stmt_walk, walk_expr, walk_query,
};
use crate::plan::host::client;
use crate::plan::host::client::read;
use crate::plan::host::cte;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use sift_abi::pg::INT8OID;
use sift_host::SiftError;
use sift_plan_ir::cte::hoist::deferred_fence_hit_index;
use sift_plan_ir::cte::hoist_driver::{
    CteHoistHost, DeferredScanHit, run_hoistable_cte_ref, run_parents_top_first,
};
use sift_plan_ir::cte::props_driver::run_rel_unnullable_in_from;
use sift_plan_ir::cte::read_eval::is_jsonb_srf_oid;
use sift_plan_ir::cte::read_eval_driver::run_cte_inlined;
use sift_plan_ir::pg_ast::PgPtr;
pub fn is_jsonb_srf_oid_rs(fid: u32) -> Result<bool, SiftError> {
    let want = (cte::procedure_flags(u64::from(fid))? & 16) != 0;
    Ok(is_jsonb_srf_oid(fid, want))
}
fn outer_ref_walk(
    host: &mut PgCteHost,
    node: u64,
    owner: PgPtr,
    target: PgPtr,
    depth: i32,
) -> Result<bool, SiftError> {
    let qf = if !owner.is_null() {
        QTW_EXAMINE_RTES_BEFORE
    } else {
        0
    };
    crate::plan::cte::tree::walk_with_depth(node, depth, qf, &mut |n, d| {
        let (_, k, _) = node_tags(n);
        if (k == NK_VAR && (read::var_levelsup(n) as i32) > d)
            || (k == NK_PHV && (fd_get(n, FD_PHV_LVLSUP) as i32) > d)
            || (k == NK_AGGREF && (fd_get(n, FD_AGG_LVLSUP) as i32) > d)
            || (k == NK_GF && (fd_get(n, FD_GF_LVLSUP) as i32) > d)
        {
            return Ok(WalkCtrl::Stop);
        }
        if k == NK_RTE {
            if !owner.is_null() && read::rte_kind(n) == PG_RTE_CTE {
                let ok = run_hoistable_cte_ref(host, pg_ptr(n), owner, target, d)?;
                return Ok(if ok { WalkCtrl::Skip } else { WalkCtrl::Stop });
            }
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })
}
pub fn wrap_rte_offset_zero_rs(rte: u64) -> Result<(), SiftError> {
    if rte == 0 || fd_get(rte, FD_RTE_SEC_QUALS) != 0 {
        return Ok(());
    }
    let rk = read::rte_kind(rte);
    if rk == PG_RTE_SUBQUERY {
        let sub = fd_get(rte, FD_RTE_SUBQUERY);
        if sub != 0 && fd_get(sub, FD_Q_LIMIT_OFF) == 0 && fd_get(sub, FD_Q_LIMIT_CNT) == 0 {
            let zero = make_int_const(INT8OID, false, 0)?;
            fd_set(sub, FD_Q_LIMIT_OFF, zero)?;
        }
        return Ok(());
    }
    if rk != PG_RTE_CTE || fd_get(rte, FD_RTE_SELF_REF) != 0 {
        return Ok(());
    }
    let eref = fd_get(rte, FD_RTE_EREF);
    let colnames = if eref != 0 {
        fd_get(eref, FD_ALIAS_COLNAMES)
    } else {
        0
    };
    let coltypes = fd_get(rte, FD_RTE_COLTYPES);
    let coltypmods = fd_get(rte, FD_RTE_COLTYPMODS);
    let colcolls = fd_get(rte, FD_RTE_COLCOLLS);
    let n = p_list_len(colnames);
    if n != p_list_len(coltypes) || n != p_list_len(coltypmods) || n != p_list_len(colcolls) {
        return Ok(());
    }
    let inner = ptr_u(expressions::copy_node(pg_ptr(rte))?);
    fd_set(inner, FD_RTE_CTE_LVL, fd_get(inner, FD_RTE_CTE_LVL) + 1)?;
    fd_set(inner, FD_RTE_ALIAS, 0)?;
    fd_set(inner, FD_RTE_IN_FROM, 1)?;
    let mut tlist = 0u64;
    for i in 0..n {
        let nm_node = p_list_nth(colnames, i);
        let sval_ptr = crate::plan::cte::leaf::arr_get(nm_node, 8, 1, false);
        let v = make_var(
            1,
            (i + 1) as i16,
            p_list_nth_oid(coltypes, i),
            p_list_nth_int(coltypmods, i),
            p_list_nth_oid(colcolls, i),
            0,
        )?;
        let te = ptr_u(expressions::target_entry(
            pg_ptr(v),
            (i + 1) as u64,
            pg_ptr(sval_ptr),
            0,
        )?);
        tlist = p_lappend(tlist, te)?;
    }
    let sub = checks::single_rel_query(inner, 0, tlist)?;
    fd_set(sub, FD_Q_LIMIT_OFF, make_int_const(INT8OID, false, 0)?)?;
    fd_set(rte, FD_RTE_KIND, PG_RTE_SUBQUERY)?;
    fd_set(rte, FD_RTE_SUBQUERY, sub)?;
    fd_set(rte, FD_RTE_CTENAME, 0)?;
    fd_set(rte, FD_RTE_CTE_LVL, 0)?;
    fd_set(rte, FD_RTE_SELF_REF, 0)?;
    fd_set(rte, FD_RTE_COLTYPES, 0)?;
    fd_set(rte, FD_RTE_COLTYPMODS, 0)?;
    fd_set(rte, FD_RTE_COLCOLLS, 0)?;
    Ok(())
}
pub fn hit_deferred_fences_rs(stmt: u64, n_fences: i32) -> Result<u64, SiftError> {
    if stmt == 0 || n_fences <= 0 {
        return Ok(0);
    }
    let mut hits = 0u64;
    stmt_walk(stmt, &mut |p, _| {
        let (_, _, pk) = node_tags(p);
        if pk == 28 {
            let fns = fd_get(p, FD_FSCAN_FUNCS);
            if p_list_len(fns) == 1 {
                let fe = fd_get(p_list_nth(fns, 0), FD_RTF_EXPR);
                if node_tags(fe).1 == NK_FUNC {
                    let loc = fd_get(fe, FD_FE_LOC) as i32;
                    let is_js = is_jsonb_srf_oid_rs(read::func_id(fe) as u32)?;
                    let has_vp = expressions::has_vars(pg_ptr(fns))? != 0
                        || checks::exec_param(pg_ptr(fns))? != 0;
                    if let Some(idx) = deferred_fence_hit_index(loc, n_fences, is_js, has_vp) {
                        hits = p_bms_add(hits, idx)?;
                    }
                }
            }
        }
        Ok(PlanWalkAct::Continue)
    })?;
    Ok(hits)
}
impl CteHoistHost for PgCteHost {
    fn collect_sublinks_in_query(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let mut out = Vec::new();
        fn visit(n: u64, out: &mut Vec<PgPtr>) -> Result<(), SiftError> {
            walk_expr(n, true, &mut |x| {
                let (_, k, _) = node_tags(x);
                if k == NK_SUBLINK {
                    out.push(pg_ptr(x));
                    visit(fd_get(x, FD_SL_TESTEXPR), out)?;
                    return Ok(WalkCtrl::Skip);
                }
                Ok(if k == NK_QUERY {
                    WalkCtrl::Skip
                } else {
                    WalkCtrl::Recurse
                })
            })?;
            Ok(())
        }
        walk_query(
            ptr_u(q),
            QTW_IGNORE_JOINALIASES | QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES,
            true,
            &mut |x| {
                visit(x, &mut out)?;
                Ok(WalkCtrl::Skip)
            },
        )?;
        Ok(out)
    }
    fn sublink_info(&self, sl: PgPtr) -> (bool, PgPtr, PgPtr) {
        if sl.is_null() || client::node_tags(sl.raw.cast(), false).1 != NK_SUBLINK {
            return (false, PgPtr::default(), PgPtr::default());
        }
        (
            client::fd_get(sl.raw.cast(), FD_SL_TYPE) == PG_SL_ANY,
            pg_ptr(client::fd_get(sl.raw.cast(), FD_SL_SUBSELECT)),
            pg_ptr(client::fd_get(sl.raw.cast(), FD_SL_TESTEXPR)),
        )
    }
    fn cte_inlined(&mut self, cte: PgPtr) -> Result<bool, SiftError> {
        run_cte_inlined(self, cte)
    }
    fn outer_ref_check(
        &mut self,
        sub: PgPtr,
        owner: PgPtr,
        target: PgPtr,
    ) -> Result<bool, SiftError> {
        outer_ref_walk(self, ptr_u(sub), owner, target, -1)
    }
    fn rel_unnullable_in_from(&mut self, jt: PgPtr, rti: u32) -> Result<bool, SiftError> {
        Ok(run_rel_unnullable_in_from(self, jt, rti))
    }
    fn dep_may_raise_except(
        &mut self,
        ctequery: PgPtr,
        safe_queries: PgPtr,
    ) -> Result<bool, SiftError> {
        Ok(checks::query_raises_except(ptr_u(ctequery), ptr_u(safe_queries))? != 0)
    }
    fn check_inlined_dep_raises(
        &mut self,
        ancestors: PgPtr,
        dist: i32,
        dq: PgPtr,
        safe_queries: PgPtr,
    ) -> Result<(bool, bool), SiftError> {
        let da = ptr_u(expressions::copy_tail(ancestors, dist as u64)?);
        let dp = ptr_u(run_parents_top_first(self, pg_ptr(da))?);
        let cd = resolve_values_rtes_rs(ptr_u(dq), da)?;
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let chk = expressions::alloc_zero(q_sz)?;
        expressions::copy_bytes(chk, cd, q_sz)?;
        let cd_jt = fd_get(cd, FD_Q_JOINTREE);
        let fr = ptr_u(expressions::from_expr(
            pg_ptr(fd_get(cd_jt, FD_FROM_LIST)),
            Default::default(),
        )?);
        fd_set(chk, FD_Q_JOINTREE, fr)?;
        let b1 = checks::body_raises(pg_ptr(dp), pg_ptr(chk), pg_ptr(chk), safe_queries, 0)? != 0;
        let b2 = if !b1 {
            checks::body_raises(
                pg_ptr(dp),
                pg_ptr(cd),
                pg_ptr(fd_get(cd_jt, FD_FROM_QUALS)),
                safe_queries,
                0,
            )? != 0
        } else {
            false
        };
        pg::free(chk as *mut _)?;
        p_list_free(dp);
        if da != ptr_u(ancestors) {
            p_list_free(da);
        }
        Ok((b1, b2))
    }
    fn body_quals_implicit(&mut self, body: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let jt = client::fd_get(body.raw.cast(), FD_Q_JOINTREE);
        if jt == 0 {
            return Ok(Vec::new());
        }
        let lp = ptr_u(expressions::implicit_ands(pg_ptr(fd_get(
            jt,
            FD_FROM_QUALS,
        )))?);
        Ok(p_list_vec(lp).into_iter().map(pg_ptr).collect())
    }
    fn resolve_values_rtes(&mut self, body: PgPtr, ancestors: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(pg_ptr(resolve_values_rtes_rs(
            ptr_u(body),
            ptr_u(ancestors),
        )?))
    }
    fn body_expr_may_raise_stack(
        &mut self,
        parents_tf: PgPtr,
        chk_body: PgPtr,
        expr: PgPtr,
        safe_queries: PgPtr,
    ) -> Result<bool, SiftError> {
        Ok(checks::body_raises(parents_tf, chk_body, expr, safe_queries, 0)? != 0)
    }
    fn check_body_keep_raises(
        &mut self,
        parents_tf: PgPtr,
        body: PgPtr,
        chk_body: PgPtr,
        keep: &[PgPtr],
        safe_queries: PgPtr,
    ) -> Result<bool, SiftError> {
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let chk = expressions::alloc_zero(q_sz)?;
        expressions::copy_bytes(chk, ptr_u(chk_body), q_sz)?;
        let kl = ptr_u(pg_list_from(keep.iter().copied())?);
        let quals = if kl == 0 {
            0
        } else {
            ptr_u(expressions::explicit_ands(pg_ptr(kl))?)
        };
        let b_jt = client::fd_get(body.raw.cast(), FD_Q_JOINTREE);
        let jt = ptr_u(expressions::from_expr(
            pg_ptr(fd_get(b_jt, FD_FROM_LIST)),
            pg_ptr(quals),
        )?);
        fd_set(chk, FD_Q_JOINTREE, jt)?;
        let r = checks::body_raises(parents_tf, pg_ptr(chk), pg_ptr(chk), safe_queries, 0)? != 0;
        p_list_free(kl);
        pg::free(chk as *mut _)?;
        Ok(r)
    }
    fn drop_restated_sublink(&mut self, sl: PgPtr, owner_ctes: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::drop_restated(ptr_u(sl), ptr_u(owner_ctes))? != 0)
    }
    fn make_hoisted_cte(&mut self, sl: PgPtr, id: i32) -> Result<PgPtr, SiftError> {
        let cte = ptr_u(expressions::new_cte()?);
        let sub = client::fd_get(sl.raw.cast(), FD_SL_SUBSELECT);
        let rte = ptr_u(expressions::new_rte()?);
        pg::ast_increment_levels(sub as *mut _, -1, 1)?;
        let name_str = format!("sift_hoisted_{id}");
        let name_pg = with_cstr(&name_str, |s| expressions::copy_string(s))?;
        fd_set(cte, FD_CTE_NAME, name_pg)?;
        fd_set(cte, FD_CTE_MAT, PG_CTE_MAT_ALWAYS)?;
        fd_set(cte, FD_CTE_QUERY, sub)?;
        fd_set(cte, FD_CTE_REFCOUNT, 1)?;
        fd_set(rte, FD_RTE_KIND, PG_RTE_CTE)?;
        fd_set(rte, FD_RTE_CTENAME, name_pg)?;
        fd_set(rte, FD_RTE_CTE_LVL, 2)?;
        fd_set(rte, FD_RTE_IN_FROM, 1)?;
        let eref = ptr_u(expressions::make_alias(
            pg_ptr(name_pg),
            Default::default(),
        )?);
        fd_set(rte, FD_RTE_EREF, eref)?;
        let (mut cnames, mut ctypes, mut cmods, mut ccolls, mut tlist) =
            (0u64, 0u64, 0u64, 0u64, 0u64);
        let mut attno = 0i16;
        for tle in p_list_vec(read::query_target_list(sub)) {
            if read::tle_resjunk(tle) != 0 {
                continue;
            }
            attno += 1;
            let ex = read::tle_expr(tle);
            let ti = expressions::expression_info(pg_ptr(ex))?;
            let rname = fd_get(tle, FD_TE_RESNAME);
            let cname = if rname != 0 {
                cstr_u64(rname)
            } else {
                format!("c{}", read::tle_resno(tle) as i16)
            };
            let s_node = with_cstr(&cname, |s| expressions::make_string(pg_ptr(s)).map(ptr_u))?;
            cnames = p_lappend(cnames, s_node)?;
            ctypes = ptr_u(expressions::append_oid(pg_ptr(ctypes), ti[0])?);
            cmods = ptr_u(expressions::append_int(pg_ptr(cmods), ti[1])?);
            ccolls = ptr_u(expressions::append_oid(pg_ptr(ccolls), ti[2])?);
            let v = make_var(1, attno, ti[0] as u32, ti[1] as i32, ti[2] as u32, 0)?;
            let te = make_tle(v, attno, Some(&cname), false)?;
            tlist = p_lappend(tlist, te)?;
        }
        fd_set(cte, FD_CTE_COLNAMES, cnames)?;
        fd_set(cte, FD_CTE_COLTYPES, ctypes)?;
        fd_set(cte, FD_CTE_COLTYPMODS, cmods)?;
        fd_set(cte, FD_CTE_COLCOLLS, ccolls)?;
        fd_set(eref, FD_ALIAS_COLNAMES, cnames)?;
        fd_set(rte, FD_RTE_COLTYPES, ctypes)?;
        fd_set(rte, FD_RTE_COLTYPMODS, cmods)?;
        fd_set(rte, FD_RTE_COLCOLLS, ccolls)?;
        let wrap = checks::single_rel_query(rte, 0, tlist)?;
        client::fd_set(sl.raw.cast(), FD_SL_SUBSELECT, wrap);
        Ok(pg_ptr(cte))
    }
    fn insert_ctes_before(
        &mut self,
        owner: PgPtr,
        target: PgPtr,
        added: &[PgPtr],
    ) -> Result<(), SiftError> {
        let mut out = 0u64;
        for cte in p_list_vec(client::fd_get(owner.raw.cast(), FD_Q_CTES)) {
            if cte == ptr_u(target) {
                for &a in added {
                    out = p_lappend(out, ptr_u(a))?;
                }
            }
            out = p_lappend(out, cte)?;
        }
        client::fd_set(owner.raw.cast(), FD_Q_CTES, out);
        Ok(())
    }
    fn wrap_rte_offset_zero(&mut self, rte: PgPtr) -> Result<(), SiftError> {
        wrap_rte_offset_zero_rs(ptr_u(rte))
    }
    fn rtf_jsonb_funcexpr(&mut self, rtf: PgPtr) -> Result<Option<(PgPtr, i32)>, SiftError> {
        let fe = client::fd_get(rtf.raw.cast(), FD_RTF_EXPR);
        if node_tags(fe).1 == NK_FUNC && is_jsonb_srf_oid_rs(read::func_id(fe) as u32)? {
            return Ok(Some((pg_ptr(fe), fd_get(fe, FD_FE_LOC) as i32)));
        }
        Ok(None)
    }
    fn make_deferred_fence(
        &mut self,
        fence_rtes: &[PgPtr],
        func_exprs: &[PgPtr],
        orig_locs: &[i32],
    ) -> Result<PgPtr, SiftError> {
        let rl = ptr_u(pg_list_from(fence_rtes.iter().copied())?);
        let fl = ptr_u(pg_list_from(func_exprs.iter().copied())?);
        let mut ll = 0u64;
        for &loc in orig_locs {
            ll = ptr_u(expressions::append_int(pg_ptr(ll), loc as i64 as u64)?);
        }
        deferred_fence_new(pg_ptr(rl), pg_ptr(fl), pg_ptr(ll))
    }
    fn deferred_fence_parts(&self, df: PgPtr) -> (PgPtr, PgPtr, PgPtr) {
        deferred_fence_ref(df).map_or(
            (PgPtr::default(), PgPtr::default(), PgPtr::default()),
            |d| (d.fence_rtes, d.func_exprs, d.orig_locs),
        )
    }
    fn set_funcexpr_loc(&mut self, fe: PgPtr, loc: i32) {
        client::fd_set(fe.raw.cast(), FD_FE_LOC, loc as i64 as u64);
    }
    fn planner_info_rtable(&self, root: PgPtr) -> PgPtr {
        let parse = client::fd_get(root.raw.cast(), FD_PINFO_PARSE);
        pg_ptr(read::query_rtable(parse))
    }
    fn collect_stmt_fn_scans(&mut self, _stmt: PgPtr) -> Result<Vec<DeferredScanHit>, SiftError> {
        Ok(Vec::new())
    }
}
