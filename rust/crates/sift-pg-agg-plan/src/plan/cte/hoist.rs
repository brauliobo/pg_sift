#![cfg(feature = "host-pg")]
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::pg_ast::pg_list_from;
use crate::plan::cte::engines::resolve_values_rtes_rs;
use crate::plan::cte::leaf::fd_ptr;
use crate::plan::cte::leaf::fd_set_ptr;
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
    p_list_nth_oid, p_list_slice, with_cstr,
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
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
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
    node: *mut sift_abi::PgNode,
    owner: PgPtr,
    target: PgPtr,
    depth: i32,
) -> Result<bool, SiftError> {
    let qf = if !owner.is_null() {
        QTW_EXAMINE_RTES_BEFORE
    } else {
        0
    };
    crate::plan::cte::tree::walk_with_depth(node.cast::<PgNode>(), depth, qf, &mut |n, d| {
        let (_, k, _) = node_tags(n.cast());
        if (k == NK_VAR && (read::var_levelsup(n) as i32) > d)
            || (k == NK_PHV && (fd_get(n, FD_PHV_LVLSUP) as i32) > d)
            || (k == NK_AGGREF && (fd_get(n, FD_AGG_LVLSUP) as i32) > d)
            || (k == NK_GF && (fd_get(n, FD_GF_LVLSUP) as i32) > d)
        {
            return Ok(WalkCtrl::Stop);
        }
        if k == NK_RTE {
            if !owner.is_null() && read::rte_kind(n) == PG_RTE_CTE {
                let ok = run_hoistable_cte_ref(host, PgPtr::new(n), owner, target, d)?;
                return Ok(if ok { WalkCtrl::Skip } else { WalkCtrl::Stop });
            }
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })
}
pub fn wrap_rte_offset_zero_rs(rte: *mut PgNode) -> Result<(), SiftError> {
    if rte.is_null() || fd_get(rte, FD_RTE_SEC_QUALS) != 0 {
        return Ok(());
    }
    let rk = read::rte_kind(rte);
    if rk == PG_RTE_SUBQUERY {
        let sub = fd_ptr(rte, FD_RTE_SUBQUERY);
        if !sub.is_null()
            && fd_ptr(sub, FD_Q_LIMIT_OFF).is_null()
            && fd_ptr(sub, FD_Q_LIMIT_CNT).is_null()
        {
            let zero = make_int_const(INT8OID, false, 0)?.cast::<sift_abi::PgNode>();
            fd_set_ptr(sub, FD_Q_LIMIT_OFF, zero)?;
        }
        return Ok(());
    }
    if rk != PG_RTE_CTE || fd_get(rte, FD_RTE_SELF_REF) != 0 {
        return Ok(());
    }
    let eref = fd_ptr(rte, FD_RTE_EREF);
    let colnames = if !eref.is_null() {
        fd_ptr(eref, FD_ALIAS_COLNAMES)
    } else {
        ptr::null_mut::<c_void>().cast()
    };
    let coltypes = fd_ptr(rte, FD_RTE_COLTYPES);
    let coltypmods = fd_ptr(rte, FD_RTE_COLTYPMODS);
    let colcolls = fd_ptr(rte, FD_RTE_COLCOLLS);
    let n = p_list_len(colnames);
    if n != p_list_len(coltypes) || n != p_list_len(coltypmods) || n != p_list_len(colcolls) {
        return Ok(());
    }
    let inner = expressions::copy_node(PgPtr::new(rte))?
        .raw
        .cast::<sift_abi::PgNode>();
    fd_set(inner, FD_RTE_CTE_LVL, fd_get(inner, FD_RTE_CTE_LVL) + 1)?;
    fd_set_ptr(inner, FD_RTE_ALIAS, ptr::null_mut::<c_void>())?;
    fd_set(inner, FD_RTE_IN_FROM, 1)?;
    let mut tlist = 0u64;
    for i in 0..n {
        let nm_node = p_list_nth(colnames, i).cast::<sift_abi::PgNode>();
        let sval_ptr =
            crate::plan::cte::leaf::arr_get(nm_node, 8, 1, false) as usize as *mut PgNode;
        let v = make_var(
            1,
            (i + 1) as i16,
            p_list_nth_oid(coltypes, i),
            p_list_nth_int(coltypmods, i),
            p_list_nth_oid(colcolls, i),
            0,
        )? as usize as *mut PgNode;
        let te = expressions::target_entry(PgPtr::new(v), (i + 1) as u64, PgPtr::new(sval_ptr), 0)?
            .raw
            .cast::<sift_abi::PgNode>();
        tlist = p_lappend(tlist, (te) as usize as u64)?;
    }
    let sub = checks::single_rel_query(inner, ptr::null_mut(), tlist)?;
    fd_set_ptr(
        sub,
        FD_Q_LIMIT_OFF,
        make_int_const(INT8OID, false, 0)?.cast::<sift_abi::PgNode>(),
    )?;
    fd_set(rte, FD_RTE_KIND, PG_RTE_SUBQUERY)?;
    fd_set_ptr(rte, FD_RTE_SUBQUERY, sub)?;
    fd_set_ptr(rte, FD_RTE_CTENAME, ptr::null_mut::<c_void>())?;
    fd_set(rte, FD_RTE_CTE_LVL, 0)?;
    fd_set(rte, FD_RTE_SELF_REF, 0)?;
    fd_set_ptr(rte, FD_RTE_COLTYPES, ptr::null_mut::<c_void>())?;
    fd_set_ptr(rte, FD_RTE_COLTYPMODS, ptr::null_mut::<c_void>())?;
    fd_set_ptr(rte, FD_RTE_COLCOLLS, ptr::null_mut::<c_void>())?;
    Ok(())
}
pub fn hit_deferred_fences_rs(
    stmt: *mut sift_abi::PgNode,
    n_fences: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if stmt.is_null() || n_fences <= 0 {
        return Ok(ptr::null_mut());
    }
    let mut hits = ptr::null_mut::<c_void>();
    stmt_walk(stmt, &mut |p, _| {
        let (_, _, pk) = node_tags(p as usize as *mut sift_abi::PgNode);
        if pk == 28 {
            let fns = fd_ptr(p as usize as *mut sift_abi::PgNode, FD_FSCAN_FUNCS).cast::<PgNode>();
            if p_list_len(fns.cast()) == 1 {
                let fe = fd_ptr(p_list_nth(fns.cast(), 0), FD_RTF_EXPR);
                if node_tags(fe).1 == NK_FUNC {
                    let loc = fd_get(fe, FD_FE_LOC) as i32;
                    let is_js = is_jsonb_srf_oid_rs(read::func_id(fe) as u32)?;
                    let has_vp = expressions::has_vars(PgPtr::new(fns))? != 0
                        || checks::exec_param(PgPtr::new(fns))? != 0;
                    if let Some(idx) = deferred_fence_hit_index(loc, n_fences, is_js, has_vp) {
                        hits =
                            (p_bms_add(hits.cast(), idx)? as usize as *mut sift_abi::PgNode).cast();
                    }
                }
            }
        }
        Ok(PlanWalkAct::Continue)
    })?;
    Ok(hits.cast())
}
impl CteHoistHost for PgCteHost {
    fn collect_sublinks_in_query(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let mut out = Vec::new();
        fn visit(n: u64, out: &mut Vec<PgPtr>) -> Result<(), SiftError> {
            walk_expr(n, true, &mut |x| {
                let (_, k, _) = node_tags(x as usize as *mut sift_abi::PgNode);
                if k == NK_SUBLINK {
                    out.push(pg_ptr(x));
                    visit(
                        fd_get(x as usize as *mut sift_abi::PgNode, FD_SL_TESTEXPR),
                        out,
                    )?;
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
            q.raw.cast::<sift_abi::PgNode>(),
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
            super::leaf::child(sl, FD_SL_SUBSELECT),
            super::leaf::child(sl, FD_SL_TESTEXPR),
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
        outer_ref_walk(self, sub.raw.cast(), owner, target, -1)
    }
    fn rel_unnullable_in_from(&mut self, jt: PgPtr, rti: u32) -> Result<bool, SiftError> {
        Ok(run_rel_unnullable_in_from(self, jt, rti))
    }
    fn dep_may_raise_except(
        &mut self,
        ctequery: PgPtr,
        safe_queries: PgPtr,
    ) -> Result<bool, SiftError> {
        Ok(checks::query_raises_except(ctequery.raw.cast(), safe_queries.raw.cast())? != 0)
    }
    fn check_inlined_dep_raises(
        &mut self,
        ancestors: PgPtr,
        dist: i32,
        dq: PgPtr,
        safe_queries: PgPtr,
    ) -> Result<(bool, bool), SiftError> {
        let da = expressions::copy_tail(ancestors, dist as u64)?.raw;
        let dp = run_parents_top_first(self, PgPtr::new(da))?.raw;
        let cd = resolve_values_rtes_rs(dq.raw.cast(), da.cast())?;
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let chk = expressions::alloc_zero(q_sz)?.cast::<PgNode>();
        expressions::copy_bytes((chk).cast(), cd.cast(), q_sz)?;
        let cd_jt = fd_ptr(cd, FD_Q_JOINTREE);
        let fr = expressions::from_expr(
            PgPtr::new(fd_ptr(cd_jt, FD_FROM_LIST).cast::<PgNode>()),
            Default::default(),
        )?
        .raw
        .cast::<sift_abi::PgNode>();
        fd_set_ptr(chk, FD_Q_JOINTREE, fr)?;
        let b1 = checks::body_raises(
            PgPtr::new(dp),
            PgPtr::new(chk),
            PgPtr::new(chk),
            safe_queries,
            0,
        )? != 0;
        let b2 = if !b1 {
            checks::body_raises(
                PgPtr::new(dp),
                PgPtr::new(cd),
                PgPtr::new(fd_ptr(cd_jt, FD_FROM_QUALS).cast::<PgNode>()),
                safe_queries,
                0,
            )? != 0
        } else {
            false
        };
        pg::free(chk.cast::<sift_abi::PgNode>())?;
        p_list_free(dp.cast());
        if da.cast::<sift_abi::PgNode>() != ancestors.raw.cast::<sift_abi::PgNode>() {
            p_list_free(da.cast());
        }
        Ok((b1, b2))
    }
    fn body_quals_implicit(&mut self, body: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let jt = client::fd_ptr(body.raw.cast(), FD_Q_JOINTREE);
        if jt.is_null() {
            return Ok(Vec::new());
        }
        let lp =
            expressions::implicit_ands(PgPtr::new(fd_ptr(jt, FD_FROM_QUALS).cast::<PgNode>()))?
                .raw
                .cast::<sift_abi::PgNode>();
        Ok(p_list_slice(lp).iter().copied().map(pg_ptr).collect())
    }
    fn resolve_values_rtes(&mut self, body: PgPtr, ancestors: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(PgPtr::new(resolve_values_rtes_rs(
            body.raw.cast(),
            ancestors.raw.cast(),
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
        let chk = expressions::alloc_zero(q_sz)?.cast::<PgNode>();
        expressions::copy_bytes((chk).cast(), chk_body.raw.cast(), q_sz)?;
        let kl = pg_list_from(keep.iter().copied())?.raw;
        let quals = if kl.is_null() {
            ptr::null_mut::<PgNode>()
        } else {
            expressions::explicit_ands(PgPtr::new(kl))?.raw
        };
        let b_jt = client::fd_ptr(body.raw.cast(), FD_Q_JOINTREE);
        let jt = expressions::from_expr(
            PgPtr::new(fd_ptr(b_jt, FD_FROM_LIST).cast::<PgNode>()),
            PgPtr::new(quals),
        )?
        .raw
        .cast::<sift_abi::PgNode>();
        fd_set_ptr(chk, FD_Q_JOINTREE, jt)?;
        let r = checks::body_raises(
            parents_tf,
            PgPtr::new(chk),
            PgPtr::new(chk),
            safe_queries,
            0,
        )? != 0;
        p_list_free(kl.cast());
        pg::free(chk.cast::<sift_abi::PgNode>())?;
        Ok(r)
    }
    fn drop_restated_sublink(&mut self, sl: PgPtr, owner_ctes: PgPtr) -> Result<bool, SiftError> {
        Ok(checks::drop_restated(sl.raw.cast(), owner_ctes.raw.cast())? != 0)
    }
    fn make_hoisted_cte(&mut self, sl: PgPtr, id: i32) -> Result<PgPtr, SiftError> {
        let cte = expressions::new_cte()?.raw;
        let sub = client::fd_ptr(sl.raw.cast(), FD_SL_SUBSELECT);
        let rte = expressions::new_rte()?.raw.cast::<sift_abi::PgNode>();
        pg::ast_increment_levels(sub, -1, 1)?;
        let name_str = format!("sift_hoisted_{id}");
        let name_pg =
            with_cstr(&name_str, |s| expressions::copy_string(s.cast()))?.cast::<PgNode>();
        fd_set_ptr(cte, FD_CTE_NAME, name_pg.cast::<sift_abi::PgNode>())?;
        fd_set(cte, FD_CTE_MAT, PG_CTE_MAT_ALWAYS)?;
        fd_set_ptr(cte, FD_CTE_QUERY, sub)?;
        fd_set(cte, FD_CTE_REFCOUNT, 1)?;
        fd_set(rte, FD_RTE_KIND, PG_RTE_CTE)?;
        fd_set_ptr(rte, FD_RTE_CTENAME, name_pg.cast::<sift_abi::PgNode>())?;
        fd_set(rte, FD_RTE_CTE_LVL, 2)?;
        fd_set(rte, FD_RTE_IN_FROM, 1)?;
        let eref = expressions::make_alias(PgPtr::new(name_pg), Default::default())?
            .raw
            .cast::<sift_abi::PgNode>();
        fd_set_ptr(rte, FD_RTE_EREF, eref)?;
        let (mut cnames, mut ctypes, mut cmods, mut ccolls, mut tlist) = (
            0u64,
            ptr::null_mut::<PgNode>(),
            ptr::null_mut::<PgNode>(),
            ptr::null_mut::<PgNode>(),
            0u64,
        );
        let mut attno = 0i16;
        for &tle in p_list_slice(read::query_target_list(sub).cast()) {
            if read::tle_resjunk(tle as usize as *mut sift_abi::PgNode) != 0 {
                continue;
            }
            attno += 1;
            let ex = read::tle_expr(tle as usize as *mut sift_abi::PgNode);
            let ti = expressions::expression_info(PgPtr::new(ex))?;
            let rname = fd_ptr(tle as usize as *mut sift_abi::PgNode, FD_TE_RESNAME);
            let cname = if !rname.is_null() {
                cstr_u64((rname) as usize as u64)
            } else {
                format!(
                    "c{}",
                    read::tle_resno(tle as usize as *mut sift_abi::PgNode) as i16
                )
            };
            let s_node = with_cstr(&cname, |s| {
                expressions::make_string(PgPtr::new(s))
                    .map(|p: PgPtr| p.raw.cast::<sift_abi::PgNode>())
            })?;
            cnames = p_lappend(cnames, (s_node) as usize as u64)?;
            ctypes = expressions::append_oid(PgPtr::new(ctypes), ti[0])?.raw;
            cmods = expressions::append_int(PgPtr::new(cmods), ti[1])?.raw;
            ccolls = expressions::append_oid(PgPtr::new(ccolls), ti[2])?.raw;
            let v = make_var(1, attno, ti[0] as u32, ti[1] as i32, ti[2] as u32, 0)? as usize
                as *mut sift_abi::PgNode;
            let te = make_tle(v.cast(), attno, Some(&cname), false)?;
            tlist = p_lappend(tlist, te)?;
        }
        fd_set(cte, FD_CTE_COLNAMES, cnames)?;
        fd_set_ptr(cte, FD_CTE_COLTYPES, ctypes.cast::<sift_abi::PgNode>())?;
        fd_set_ptr(cte, FD_CTE_COLTYPMODS, cmods.cast::<sift_abi::PgNode>())?;
        fd_set_ptr(cte, FD_CTE_COLCOLLS, ccolls.cast::<sift_abi::PgNode>())?;
        fd_set(eref, FD_ALIAS_COLNAMES, cnames)?;
        fd_set_ptr(rte, FD_RTE_COLTYPES, ctypes.cast::<sift_abi::PgNode>())?;
        fd_set_ptr(rte, FD_RTE_COLTYPMODS, cmods.cast::<sift_abi::PgNode>())?;
        fd_set_ptr(rte, FD_RTE_COLCOLLS, ccolls.cast::<sift_abi::PgNode>())?;
        let wrap = checks::single_rel_query(rte, ptr::null_mut(), tlist)?;
        client::fd_set_ptr(sl.raw.cast(), FD_SL_SUBSELECT, wrap);
        Ok(PgPtr::new(cte))
    }
    fn insert_ctes_before(
        &mut self,
        owner: PgPtr,
        target: PgPtr,
        added: &[PgPtr],
    ) -> Result<(), SiftError> {
        let mut out = 0u64;
        for &cte in p_list_slice(client::fd_ptr(owner.raw.cast(), FD_Q_CTES)) {
            if cte as usize as *mut sift_abi::PgNode == target.raw.cast::<sift_abi::PgNode>() {
                for &a in added {
                    out = p_lappend(out, (a.raw) as usize as u64)?;
                }
            }
            out = p_lappend(out, cte)?;
        }
        client::fd_set_ptr(
            owner.raw.cast(),
            FD_Q_CTES,
            out as usize as *mut sift_abi::PgNode,
        );
        Ok(())
    }
    fn wrap_rte_offset_zero(&mut self, rte: PgPtr) -> Result<(), SiftError> {
        wrap_rte_offset_zero_rs(rte.raw)
    }
    fn rtf_jsonb_funcexpr(&mut self, rtf: PgPtr) -> Result<Option<(PgPtr, i32)>, SiftError> {
        let fe = client::fd_ptr(rtf.raw.cast(), FD_RTF_EXPR).cast::<PgNode>();
        if node_tags(fe.cast()).1 == NK_FUNC && is_jsonb_srf_oid_rs(read::func_id(fe) as u32)? {
            return Ok(Some((PgPtr::new(fe), fd_get(fe, FD_FE_LOC) as i32)));
        }
        Ok(None)
    }
    fn make_deferred_fence(
        &mut self,
        fence_rtes: &[PgPtr],
        func_exprs: &[PgPtr],
        orig_locs: &[i32],
    ) -> Result<PgPtr, SiftError> {
        let rl = pg_list_from(fence_rtes.iter().copied())?.raw;
        let fl = pg_list_from(func_exprs.iter().copied())?.raw;
        let mut ll = ptr::null_mut::<PgNode>();
        for &loc in orig_locs {
            ll = expressions::append_int(PgPtr::new(ll), loc as i64 as u64)?.raw;
        }
        deferred_fence_new(PgPtr::new(rl), PgPtr::new(fl), PgPtr::new(ll))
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
        let parse = client::fd_ptr(root.raw.cast(), FD_PINFO_PARSE);
        PgPtr::new(read::query_rtable(parse).cast())
    }
    fn collect_stmt_fn_scans(&mut self, _stmt: PgPtr) -> Result<Vec<DeferredScanHit>, SiftError> {
        Ok(Vec::new())
    }
}
