//! Safe Rust adapter for `sift-plan-ir::cte_hoist_driver`, backed by
//! Rust-owned `DeferredFenceRs`, `pl_cte_leaf`, `pl_cte_tree`, and direct Rust calls
//! (zero C hoist dispatcher).

#![cfg(feature = "host-pg")]

use crate::plan::host::cte;
use crate::plan::host::pg;
use sift_abi::pg::INT8OID;
use sift_host::SiftError;
use sift_plan_ir::cte::hoist::deferred_fence_hit_index;
use sift_plan_ir::cte::hoist_driver::CteHoistHost;
use sift_plan_ir::cte::hoist_driver::DeferredScanHit;
use sift_plan_ir::cte::hoist_driver::run_hoistable_cte_ref;
use sift_plan_ir::cte::hoist_driver::run_parents_top_first;
use sift_plan_ir::cte::props_driver::run_rel_unnullable_in_from;
use sift_plan_ir::cte::read_eval::is_jsonb_srf_oid;
use sift_plan_ir::cte::read_eval_driver::run_cte_inlined;
use sift_plan_ir::pg_ast::PgPtr;

use crate::plan::bridge::pg_ast::PgCteHost;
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
    p_list_nth_oid, p_list_vec, p_ptrs_to_list, pred, pred_full, with_cstr,
};
use crate::plan::cte::tree::{
    PlanWalkAct, WalkCtrl, make_int_const, make_tle, make_var, stmt_walk, walk_expr, walk_query,
};
use crate::plan::host::client::read;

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
                let ok = run_hoistable_cte_ref(host, PgPtr(n), owner, target, d)?;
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
    let inner = pred(63, rte, 0, 0)?;
    fd_set(inner, FD_RTE_CTE_LVL, fd_get(inner, FD_RTE_CTE_LVL) + 1)?;
    fd_set(inner, FD_RTE_ALIAS, 0)?;
    fd_set(inner, FD_RTE_IN_FROM, 1)?;
    let mut tlist = 0u64;
    for i in 0..n {
        let nm_node = p_list_nth(colnames, i);
        // PG String node has sval right after NodeTag, or read via make_tle with strVal?
        // Actually `String` struct is `{ NodeTag type; char *sval; }` -> sval is at offset 8 on 64-bit!
        // Safer: use `pred(130, ...)`? Wait: `strVal` is just `((String *) n)->sval`, let's read `sval` safely via `arr_get(nm_node, 8, 1, false)`?
        // Wait: `NodeTag` is 4 bytes + 4 bytes pad = offset 8! On 64-bit Linux `sizeof(NodeTag)==4`, alignof(char*)==8, so `sval` is ALWAYS at offset 8!
        let sval_ptr = crate::plan::cte::leaf::arr_get(nm_node, 8, 1, false);
        let v = make_var(
            1,
            (i + 1) as i16,
            p_list_nth_oid(coltypes, i),
            p_list_nth_int(coltypmods, i),
            p_list_nth_oid(colcolls, i),
            0,
        )?;
        let te = pred_full(130, &[v, (i + 1) as u64, sval_ptr, 0])?[0];
        tlist = p_lappend(tlist, te)?;
    }
    let sub = pred(140, inner, 0, tlist)?;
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
                    let has_vp = pred(109, fns, 0, 0)? != 0 || pred(24, fns, 0, 0)? != 0;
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
                    out.push(PgPtr(x));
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
            q.0,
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
        if sl.is_null() || node_tags(sl.0).1 != NK_SUBLINK {
            return (false, PgPtr::default(), PgPtr::default());
        }
        (
            fd_get(sl.0, FD_SL_TYPE) == PG_SL_ANY,
            PgPtr(fd_get(sl.0, FD_SL_SUBSELECT)),
            PgPtr(fd_get(sl.0, FD_SL_TESTEXPR)),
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
        outer_ref_walk(self, sub.0, owner, target, -1)
    }

    fn rel_unnullable_in_from(&mut self, jt: PgPtr, rti: u32) -> Result<bool, SiftError> {
        Ok(run_rel_unnullable_in_from(self, jt, rti))
    }

    fn dep_may_raise_except(
        &mut self,
        ctequery: PgPtr,
        safe_queries: PgPtr,
    ) -> Result<bool, SiftError> {
        Ok(pred(16, ctequery.0, safe_queries.0, 0)? != 0)
    }

    fn check_inlined_dep_raises(
        &mut self,
        ancestors: PgPtr,
        dist: i32,
        dq: PgPtr,
        safe_queries: PgPtr,
    ) -> Result<(bool, bool), SiftError> {
        let da = pred(80, ancestors.0, dist as u64, 0)?;
        let dp = run_parents_top_first(self, PgPtr(da))?.0;
        let cd = resolve_values_rtes_rs(dq.0, da)?;
        let q_sz = (pred(151, 0, 0, 0)? >> 32) & 0xffff;
        let chk = pred(64, q_sz, 0, 0)?;
        pred(150, chk, cd, q_sz)?;
        let cd_jt = fd_get(cd, FD_Q_JOINTREE);
        let fr = pred(131, fd_get(cd_jt, FD_FROM_LIST), 0, 0)?;
        fd_set(chk, FD_Q_JOINTREE, fr)?;
        let b1 = pred_full(17, &[dp, chk, chk, safe_queries.0, 0])?[0] != 0;
        let b2 = if !b1 {
            pred_full(
                17,
                &[dp, cd, fd_get(cd_jt, FD_FROM_QUALS), safe_queries.0, 0],
            )?[0]
                != 0
        } else {
            false
        };
        pg::free(chk as *mut _)?;
        p_list_free(dp);
        if da != ancestors.0 {
            p_list_free(da);
        }
        Ok((b1, b2))
    }

    fn body_quals_implicit(&mut self, body: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let jt = fd_get(body.0, FD_Q_JOINTREE);
        if jt == 0 {
            return Ok(Vec::new());
        }
        let lp = pred(102, fd_get(jt, FD_FROM_QUALS), 0, 0)?;
        Ok(p_list_vec(lp).into_iter().map(PgPtr).collect())
    }

    fn resolve_values_rtes(&mut self, body: PgPtr, ancestors: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(PgPtr(resolve_values_rtes_rs(body.0, ancestors.0)?))
    }

    fn body_expr_may_raise_stack(
        &mut self,
        parents_tf: PgPtr,
        chk_body: PgPtr,
        expr: PgPtr,
        safe_queries: PgPtr,
    ) -> Result<bool, SiftError> {
        Ok(pred_full(17, &[parents_tf.0, chk_body.0, expr.0, safe_queries.0, 0])?[0] != 0)
    }

    fn check_body_keep_raises(
        &mut self,
        parents_tf: PgPtr,
        body: PgPtr,
        chk_body: PgPtr,
        keep: &[PgPtr],
        safe_queries: PgPtr,
    ) -> Result<bool, SiftError> {
        let q_sz = (pred(151, 0, 0, 0)? >> 32) & 0xffff;
        let chk = pred(64, q_sz, 0, 0)?;
        pred(150, chk, chk_body.0, q_sz)?;
        let raw: Vec<u64> = keep.iter().map(|p| p.0).collect();
        let kl = p_ptrs_to_list(&raw)?;
        let quals = if kl == 0 { 0 } else { pred(45, kl, 0, 0)? };
        let b_jt = fd_get(body.0, FD_Q_JOINTREE);
        let jt = pred(131, fd_get(b_jt, FD_FROM_LIST), quals, 0)?;
        fd_set(chk, FD_Q_JOINTREE, jt)?;
        let r = pred_full(17, &[parents_tf.0, chk, chk, safe_queries.0, 0])?[0] != 0;
        p_list_free(kl);
        pg::free(chk as *mut _)?;
        Ok(r)
    }

    fn drop_restated_sublink(&mut self, sl: PgPtr, owner_ctes: PgPtr) -> Result<bool, SiftError> {
        Ok(pred(35, sl.0, owner_ctes.0, 0)? != 0)
    }

    fn make_hoisted_cte(&mut self, sl: PgPtr, id: i32) -> Result<PgPtr, SiftError> {
        let cte = pred(121, 0, 0, 0)?;
        let sub = fd_get(sl.0, FD_SL_SUBSELECT);
        let rte = pred(120, 0, 0, 0)?;
        pg::ast_increment_levels(sub as *mut _, -1, 1)?;
        let name_str = format!("sift_hoisted_{id}");
        let name_pg = with_cstr(&name_str, |s| pred(65, s, 0, 0))?;
        fd_set(cte, FD_CTE_NAME, name_pg)?;
        fd_set(cte, FD_CTE_MAT, PG_CTE_MAT_ALWAYS)?;
        fd_set(cte, FD_CTE_QUERY, sub)?;
        fd_set(cte, FD_CTE_REFCOUNT, 1)?;
        fd_set(rte, FD_RTE_KIND, PG_RTE_CTE)?;
        fd_set(rte, FD_RTE_CTENAME, name_pg)?;
        fd_set(rte, FD_RTE_CTE_LVL, 2)?;
        fd_set(rte, FD_RTE_IN_FROM, 1)?;
        let eref = pred(134, name_pg, 0, 0)?;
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
            let ti = pred_full(71, &[ex])?;
            let rname = fd_get(tle, FD_TE_RESNAME);
            let cname = if rname != 0 {
                cstr_u64(rname)
            } else {
                format!("c{}", read::tle_resno(tle) as i16)
            };
            let s_node = with_cstr(&cname, |s| pred(135, s, 0, 0))?;
            cnames = p_lappend(cnames, s_node)?;
            ctypes = pred(83, ctypes, ti[0], 0)?;
            cmods = pred(82, cmods, ti[1], 0)?;
            ccolls = pred(83, ccolls, ti[2], 0)?;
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
        let wrap = pred(140, rte, 0, tlist)?;
        fd_set(sl.0, FD_SL_SUBSELECT, wrap)?;
        Ok(PgPtr(cte))
    }

    fn insert_ctes_before(
        &mut self,
        owner: PgPtr,
        target: PgPtr,
        added: &[PgPtr],
    ) -> Result<(), SiftError> {
        let mut out = 0u64;
        for cte in p_list_vec(fd_get(owner.0, FD_Q_CTES)) {
            if cte == target.0 {
                for &a in added {
                    out = p_lappend(out, a.0)?;
                }
            }
            out = p_lappend(out, cte)?;
        }
        fd_set(owner.0, FD_Q_CTES, out)
    }

    fn wrap_rte_offset_zero(&mut self, rte: PgPtr) -> Result<(), SiftError> {
        wrap_rte_offset_zero_rs(rte.0)
    }

    fn rtf_jsonb_funcexpr(&mut self, rtf: PgPtr) -> Result<Option<(PgPtr, i32)>, SiftError> {
        let fe = fd_get(rtf.0, FD_RTF_EXPR);
        if node_tags(fe).1 == NK_FUNC && is_jsonb_srf_oid_rs(read::func_id(fe) as u32)? {
            return Ok(Some((PgPtr(fe), fd_get(fe, FD_FE_LOC) as i32)));
        }
        Ok(None)
    }

    fn make_deferred_fence(
        &mut self,
        fence_rtes: &[PgPtr],
        func_exprs: &[PgPtr],
        orig_locs: &[i32],
    ) -> Result<PgPtr, SiftError> {
        let r_raw: Vec<u64> = fence_rtes.iter().map(|p| p.0).collect();
        let f_raw: Vec<u64> = func_exprs.iter().map(|p| p.0).collect();
        let rl = p_ptrs_to_list(&r_raw)?;
        let fl = p_ptrs_to_list(&f_raw)?;
        let mut ll = 0u64;
        for &loc in orig_locs {
            ll = pred(82, ll, loc as i64 as u64, 0)?;
        }
        deferred_fence_new(PgPtr(rl), PgPtr(fl), PgPtr(ll))
    }

    fn deferred_fence_parts(&self, df: PgPtr) -> (PgPtr, PgPtr, PgPtr) {
        deferred_fence_ref(df).map_or(
            (PgPtr::default(), PgPtr::default(), PgPtr::default()),
            |d| (d.fence_rtes, d.func_exprs, d.orig_locs),
        )
    }

    fn set_funcexpr_loc(&mut self, fe: PgPtr, loc: i32) {
        let _ = fd_set(fe.0, FD_FE_LOC, loc as i64 as u64);
    }

    fn planner_info_rtable(&self, root: PgPtr) -> PgPtr {
        let parse = fd_get(root.0, FD_PINFO_PARSE);
        PgPtr(read::query_rtable(parse))
    }

    fn collect_stmt_fn_scans(&mut self, _stmt: PgPtr) -> Result<Vec<DeferredScanHit>, SiftError> {
        Ok(Vec::new())
    }
}
