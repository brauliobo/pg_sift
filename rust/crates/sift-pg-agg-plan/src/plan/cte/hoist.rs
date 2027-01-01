#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::bridge::pg_ast::{PgCteHost, pg_list_from};
use crate::plan::cte::engines::resolve_values_rtes_rs;
use crate::plan::cte::leaf::{
    FD_AGG_LVLSUP, FD_ALIAS_COLNAMES, FD_CTE_COLCOLLS, FD_CTE_COLNAMES, FD_CTE_COLTYPES, FD_CTE_COLTYPMODS, FD_CTE_MAT,
    FD_CTE_NAME, FD_CTE_QUERY, FD_CTE_REFCOUNT, FD_FE_LOC, FD_FROM_LIST, FD_FROM_QUALS, FD_FSCAN_FUNCS, FD_GF_LVLSUP,
    FD_PHV_LVLSUP, FD_PINFO_PARSE, FD_Q_CTES, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_RTE_ALIAS,
    FD_RTE_COLCOLLS, FD_RTE_COLTYPES, FD_RTE_COLTYPMODS, FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_EREF, FD_RTE_IN_FROM,
    FD_RTE_KIND, FD_RTE_SEC_QUALS, FD_RTE_SELF_REF, FD_RTE_SUBQUERY, FD_RTF_EXPR, FD_SL_SUBSELECT, FD_SL_TESTEXPR,
    FD_SL_TYPE, FD_TE_RESNAME, NK_AGGREF, NK_FUNC, NK_GF, NK_PHV, NK_QUERY, NK_RTE, NK_SUBLINK, NK_VAR,
    PG_CTE_MAT_ALWAYS, PG_RTE_CTE, PG_RTE_SUBQUERY, PG_SL_ANY, QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_CTE_SUBQUERIES,
    QTW_IGNORE_JOINALIASES, QTW_IGNORE_RT_SUBQUERIES, cstr_string, fd_get, fd_ptr, fd_set, fd_set_ptr, node_tags,
    p_bms_add, p_lappend, p_list_free, p_list_len, p_list_nth, p_list_slice, with_cstr,
};
use crate::plan::cte::tree::{
    PlanWalkAct, WalkCtrl, make_int_const, make_tle, make_var, stmt_walk, walk_expr, walk_query,
};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, cte, pg};
use crate::plan::join::pg::u64_p;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::INT8OID;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_plan_ir::cte::hoist::deferred_fence_hit_index;
use sift_plan_ir::cte::hoist_driver::{CteHoistHost, run_hoistable_cte_ref, run_parents_top_first};
use sift_plan_ir::cte::props_driver::run_rel_unnullable_in_from;
use sift_plan_ir::cte::read_eval::is_jsonb_srf_oid;

pub fn is_jsonb_srf_oid_rs(fid: u32) -> Result<bool, SiftError> {
    let want = (cte::procedure_flags(u64::from(fid))? & 16) != 0;
    Ok(is_jsonb_srf_oid(fid, want))
}
fn outer_ref_walk<'pg>(
    host: &mut PgCteHost<'pg>,
    node: NodeOpt<'pg>,
    owner: NodeOpt<'pg>,
    target: NodeOpt<'pg>,
    depth: i32,
) -> Result<bool, SiftError> {
    let qf = if owner.is_some() { QTW_EXAMINE_RTES_BEFORE } else { 0 };
    crate::plan::cte::tree::walk_with_depth(node, depth, qf, &mut |n, d| {
        let (_, k, _) = node_tags(n.cast());
        if (k == NK_VAR && (read::var_levelsup(n) as i32) > d)
            || (k == NK_PHV && (fd_get(n, FD_PHV_LVLSUP) as i32) > d)
            || (k == NK_AGGREF && (fd_get(n, FD_AGG_LVLSUP) as i32) > d)
            || (k == NK_GF && (fd_get(n, FD_GF_LVLSUP) as i32) > d)
        {
            return Ok(WalkCtrl::Stop);
        }
        if k == NK_RTE {
            if owner.is_some() && read::rte_kind(n) == PG_RTE_CTE {
                let ok = run_hoistable_cte_ref(host, unsafe { borrow_node(n) }, owner, target, d)?;
                return Ok(if ok { WalkCtrl::Skip } else { WalkCtrl::Stop });
            }
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })
}
pub fn wrap_rte_offset_zero_rs(rte: Option<PgRef<'_, PgNode>>) -> Result<(), SiftError> {
    let Some(rte) = rte else {
        return Ok(());
    };
    let rte = rte.as_ptr();
    if fd_get(rte, FD_RTE_SEC_QUALS) != 0 {
        return Ok(());
    }
    let rk = read::rte_kind(rte);
    if rk == PG_RTE_SUBQUERY {
        let sub = fd_ptr(rte, FD_RTE_SUBQUERY);
        if !sub.is_null() && fd_ptr(sub, FD_Q_LIMIT_OFF).is_null() && fd_ptr(sub, FD_Q_LIMIT_CNT).is_null() {
            let zero = make_int_const(INT8OID, false, 0)?.cast::<PgNode>();
            fd_set_ptr(sub, FD_Q_LIMIT_OFF, zero);
        }
        return Ok(());
    }
    if rk != PG_RTE_CTE || fd_get(rte, FD_RTE_SELF_REF) != 0 {
        return Ok(());
    }
    let eref = fd_ptr(rte, FD_RTE_EREF);
    let colnames = if !eref.is_null() { fd_ptr(eref, FD_ALIAS_COLNAMES) } else { ptr::null_mut() };
    let coltypes = fd_ptr(rte, FD_RTE_COLTYPES);
    let coltypmods = fd_ptr(rte, FD_RTE_COLTYPMODS);
    let colcolls = fd_ptr(rte, FD_RTE_COLCOLLS);
    let n = p_list_len(colnames);
    if n != p_list_len(coltypes) || n != p_list_len(coltypmods) || n != p_list_len(colcolls) {
        return Ok(());
    }
    let inner = expressions::copy_node(unsafe { borrow_node(rte) })?.node();
    fd_set(inner, FD_RTE_CTE_LVL, fd_get(inner, FD_RTE_CTE_LVL) + 1);
    fd_set_ptr(inner, FD_RTE_ALIAS, ptr::null_mut::<PgNode>());
    fd_set(inner, FD_RTE_IN_FROM, 1);
    let mut tlist = ptr::null_mut();
    let types = crate::plan::host::client::list_oids(coltypes);
    let mods = crate::plan::host::client::list_ints(coltypmods);
    let colls = crate::plan::host::client::list_oids(colcolls);
    for (i, ((&nm_node, ty), (typmod, coll))) in
        p_list_slice(colnames).iter().zip(types).zip(mods.zip(colls)).enumerate()
    {
        let sval_ptr = crate::pg::node_ptr(crate::plan::cte::leaf::arr_get(nm_node, 8, 1, false));
        let v = crate::pg::node_ptr(make_var(1, (i + 1) as i16, ty, typmod, coll, 0)?);
        let te =
            expressions::target_entry(unsafe { borrow_node(v) }, (i + 1) as u64, unsafe { borrow_node(sval_ptr) }, 0)?
                .node();
        tlist = p_lappend(tlist, te)?;
    }
    let sub = checks::single_rel_query(inner, ptr::null_mut(), u64_p(tlist))?;
    fd_set_ptr(sub, FD_Q_LIMIT_OFF, make_int_const(INT8OID, false, 0)?);
    fd_set(rte, FD_RTE_KIND, PG_RTE_SUBQUERY);
    fd_set_ptr(rte, FD_RTE_SUBQUERY, sub);
    fd_set_ptr(rte, FD_RTE_CTENAME, ptr::null_mut::<PgNode>());
    fd_set(rte, FD_RTE_CTE_LVL, 0);
    fd_set(rte, FD_RTE_SELF_REF, 0);
    fd_set_ptr(rte, FD_RTE_COLTYPES, ptr::null_mut::<PgNode>());
    fd_set_ptr(rte, FD_RTE_COLTYPMODS, ptr::null_mut::<PgNode>());
    fd_set_ptr(rte, FD_RTE_COLCOLLS, ptr::null_mut::<PgNode>());
    Ok(())
}
pub fn hit_deferred_fences_rs(stmt: Option<PgRef<'_, PgNode>>, n_fences: i32) -> Result<*mut PgNode, SiftError> {
    let Some(stmt) = stmt else {
        return Ok(ptr::null_mut());
    };
    if n_fences <= 0 {
        return Ok(ptr::null_mut());
    }
    let mut hits = ptr::null_mut::<PgNode>();
    stmt_walk(stmt.as_ptr(), &mut |p, _| {
        let (_, _, pk) = node_tags(p);
        if pk == 28 {
            let fns = fd_ptr(p, FD_FSCAN_FUNCS);
            if p_list_len(fns) == 1 {
                let fe = fd_ptr(p_list_nth(fns, 0), FD_RTF_EXPR);
                if node_tags(fe).1 == NK_FUNC {
                    let loc = fd_get(fe, FD_FE_LOC) as i32;
                    let is_js = is_jsonb_srf_oid_rs(read::func_id(fe) as u32)?;
                    let has_vp = expressions::has_vars(unsafe { borrow_node(fns) })? != 0
                        || checks::exec_param(unsafe { borrow_node(fns) })? != 0;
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
impl<'pg> CteHoistHost for PgCteHost<'pg> {
    fn collect_sublinks_in_query(&mut self, q: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let mut out = Vec::new();
        fn visit<'pg>(n: NodeOpt<'pg>, out: &mut Vec<NodeOpt<'pg>>) -> Result<(), SiftError> {
            walk_expr(n.node(), true, &mut |x| {
                let (_, k, _) = node_tags(x);
                if k == NK_SUBLINK {
                    out.push(unsafe { borrow_node(x) });
                    visit(unsafe { borrow_node(fd_ptr(x, FD_SL_TESTEXPR)) }, out)?;
                    return Ok(WalkCtrl::Skip);
                }
                Ok(if k == NK_QUERY { WalkCtrl::Skip } else { WalkCtrl::Recurse })
            })?;
            Ok(())
        }
        walk_query(
            q.node(),
            QTW_IGNORE_JOINALIASES | QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES,
            true,
            &mut |x| {
                visit(unsafe { borrow_node(x) }, &mut out)?;
                Ok(WalkCtrl::Skip)
            },
        )?;
        Ok(out)
    }
    fn sublink_info(&self, sl: NodeOpt<'pg>) -> (bool, NodeOpt<'pg>, NodeOpt<'pg>) {
        if sl.is_none() || client::node_tags(sl.cast(), false).1 != NK_SUBLINK {
            return (false, None, None);
        }
        (
            client::fd_get(sl.cast(), FD_SL_TYPE) == PG_SL_ANY,
            super::leaf::child(sl, FD_SL_SUBSELECT),
            super::leaf::child(sl, FD_SL_TESTEXPR),
        )
    }
    fn check_inlined_dep_raises(
        &mut self,
        ancestors: NodeOpt<'pg>,
        dist: i32,
        dq: NodeOpt<'pg>,
        safe_queries: NodeOpt<'pg>,
    ) -> Result<(bool, bool), SiftError> {
        let da_node = expressions::copy_tail(ancestors, dist as u64)?;
        let da = da_node.node();
        let dp = run_parents_top_first(self, da_node)?.node();
        let cd = resolve_values_rtes_rs(dq, da_node)?;
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let chk = expressions::alloc_zero(q_sz)?.cast::<PgNode>();
        expressions::copy_bytes((chk).cast(), cd.cast(), q_sz)?;
        let cd_jt = fd_ptr(cd.node(), FD_Q_JOINTREE);
        let fr = expressions::from_expr(
            unsafe { borrow_node(fd_ptr(cd_jt, FD_FROM_LIST).cast::<PgNode>()) },
            Default::default(),
        )?
        .cast::<PgNode>();
        fd_set_ptr(chk, FD_Q_JOINTREE, fr);
        let b1 = checks::body_raises(
            unsafe { borrow_node(dp) },
            unsafe { borrow_node(chk) },
            unsafe { borrow_node(chk) },
            safe_queries,
            0,
        )? != 0;
        let b2 = if !b1 {
            checks::body_raises(
                unsafe { borrow_node(dp) },
                cd,
                unsafe { borrow_node(fd_ptr(cd_jt, FD_FROM_QUALS).cast::<PgNode>()) },
                safe_queries,
                0,
            )? != 0
        } else {
            false
        };
        pg::free(chk.cast::<PgNode>())?;
        p_list_free(dp.cast());
        if da.cast::<PgNode>() != ancestors.cast::<PgNode>() {
            p_list_free(da.cast());
        }
        Ok((b1, b2))
    }
    fn body_quals_implicit(&mut self, body: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let jt = client::fd_ptr(body.cast(), FD_Q_JOINTREE);
        if jt.is_null() {
            return Ok(Vec::new());
        }
        let lp = expressions::implicit_ands(unsafe { borrow_node(fd_ptr(jt, FD_FROM_QUALS)) })?.node();
        Ok(p_list_slice(lp).iter().copied().map(|p| unsafe { borrow_node(p) }).collect())
    }
    fn check_body_keep_raises(
        &mut self,
        parents_tf: NodeOpt<'pg>,
        body: NodeOpt<'pg>,
        chk_body: NodeOpt<'pg>,
        keep: &[NodeOpt<'pg>],
        safe_queries: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
        let chk = expressions::alloc_zero(q_sz)?.cast::<PgNode>();
        expressions::copy_bytes((chk).cast(), chk_body.cast(), q_sz)?;
        let kl = pg_list_from(keep.iter().copied())?.node();
        let quals = if kl.is_null() {
            ptr::null_mut::<PgNode>()
        } else {
            expressions::explicit_ands(unsafe { borrow_node(kl) })?.node()
        };
        let b_jt = client::fd_ptr(body.cast(), FD_Q_JOINTREE);
        let jt = expressions::from_expr(unsafe { borrow_node(fd_ptr(b_jt, FD_FROM_LIST).cast::<PgNode>()) }, unsafe {
            borrow_node(quals)
        })?
        .cast::<PgNode>();
        fd_set_ptr(chk, FD_Q_JOINTREE, jt);
        let r =
            checks::body_raises(parents_tf, unsafe { borrow_node(chk) }, unsafe { borrow_node(chk) }, safe_queries, 0)?
                != 0;
        p_list_free(kl.cast());
        pg::free(chk.cast::<PgNode>())?;
        Ok(r)
    }
    fn make_hoisted_cte(&mut self, sl: NodeOpt<'pg>, id: i32) -> Result<NodeOpt<'pg>, SiftError> {
        let cte_node = expressions::new_cte()?;
        let cte = cte_node.node();
        let sub = client::fd_ptr(sl.cast(), FD_SL_SUBSELECT);
        let rte = expressions::new_rte()?.cast::<PgNode>();
        pg::ast_increment_levels(sub, -1, 1)?;
        let name_str = format!("sift_hoisted_{id}");
        let name_pg = with_cstr(&name_str, |s| expressions::copy_string(s.cast()))?.cast::<PgNode>();
        fd_set_ptr(cte, FD_CTE_NAME, name_pg.cast::<PgNode>());
        fd_set(cte, FD_CTE_MAT, PG_CTE_MAT_ALWAYS);
        fd_set_ptr(cte, FD_CTE_QUERY, sub);
        fd_set(cte, FD_CTE_REFCOUNT, 1);
        fd_set(rte, FD_RTE_KIND, PG_RTE_CTE);
        fd_set_ptr(rte, FD_RTE_CTENAME, name_pg.cast::<PgNode>());
        fd_set(rte, FD_RTE_CTE_LVL, 2);
        fd_set(rte, FD_RTE_IN_FROM, 1);
        let eref = expressions::make_alias(unsafe { borrow_node(name_pg) }, Default::default())?.cast::<PgNode>();
        fd_set_ptr(rte, FD_RTE_EREF, eref);
        let (mut cnames, mut ctypes, mut cmods, mut ccolls, mut tlist) = (
            ptr::null_mut(),
            ptr::null_mut::<PgNode>(),
            ptr::null_mut::<PgNode>(),
            ptr::null_mut::<PgNode>(),
            ptr::null_mut(),
        );
        let mut attno = 0i16;
        for &tle in p_list_slice(read::query_target_list(sub).cast()) {
            if read::tle_resjunk(tle) != 0 {
                continue;
            }
            attno += 1;
            let ex = read::tle_expr(tle);
            let ti = expressions::expression_info(unsafe { borrow_node(ex) })?;
            let rname = fd_ptr(tle, FD_TE_RESNAME);
            let cname = if !rname.is_null() {
                // SAFETY: `rname` is a live NUL-terminated `TargetEntry.resname`.
                cstr_string(unsafe { PgRef::from_raw(rname.cast()) })
            } else {
                format!("c{}", read::tle_resno(tle) as i16)
            };
            let s_node = with_cstr(&cname, |s| {
                expressions::make_string(unsafe { borrow_node(s) }).map(|p: NodeOpt<'_>| p.node())
            })?;
            cnames = p_lappend(cnames, s_node)?;
            ctypes = expressions::append_oid(unsafe { borrow_node(ctypes) }, ti[0])?.node();
            cmods = expressions::append_int(unsafe { borrow_node(cmods) }, ti[1])?.node();
            ccolls = expressions::append_oid(unsafe { borrow_node(ccolls) }, ti[2])?.node();
            let v = crate::pg::node_ptr(make_var(1, attno, ti[0] as u32, ti[1] as i32, ti[2] as u32, 0)?);
            let te = make_tle(unsafe { borrow_node(v) }, attno, Some(&cname), false)?;
            tlist = p_lappend(tlist, te)?;
        }
        fd_set_ptr(cte, FD_CTE_COLNAMES, cnames);
        fd_set_ptr(cte, FD_CTE_COLTYPES, ctypes);
        fd_set_ptr(cte, FD_CTE_COLTYPMODS, cmods);
        fd_set_ptr(cte, FD_CTE_COLCOLLS, ccolls);
        fd_set_ptr(eref, FD_ALIAS_COLNAMES, cnames);
        fd_set_ptr(rte, FD_RTE_COLTYPES, ctypes);
        fd_set_ptr(rte, FD_RTE_COLTYPMODS, cmods);
        fd_set_ptr(rte, FD_RTE_COLCOLLS, ccolls);
        let wrap = checks::single_rel_query(rte, ptr::null_mut(), u64_p(tlist))?;
        client::fd_set_ptr(sl.node(), FD_SL_SUBSELECT, wrap);
        Ok(cte_node)
    }
    fn insert_ctes_before(
        &mut self,
        owner: NodeOpt<'pg>,
        target: NodeOpt<'pg>,
        added: &[NodeOpt<'pg>],
    ) -> Result<(), SiftError> {
        let mut out = ptr::null_mut();
        for &cte in p_list_slice(client::fd_ptr(owner.node(), FD_Q_CTES)) {
            if cte == target.node() {
                for &a in added {
                    out = p_lappend(out, a.node())?;
                }
            }
            out = p_lappend(out, cte)?;
        }
        client::fd_set_ptr(owner.node(), FD_Q_CTES, out);
        Ok(())
    }
    fn rtf_jsonb_funcexpr(&mut self, rtf: NodeOpt<'pg>) -> Result<Option<(NodeOpt<'pg>, i32)>, SiftError> {
        let fe = client::fd_ptr(rtf.cast(), FD_RTF_EXPR).cast::<PgNode>();
        if node_tags(fe.cast()).1 == NK_FUNC && is_jsonb_srf_oid_rs(read::func_id(fe) as u32)? {
            return Ok(Some((unsafe { borrow_node(fe) }, fd_get(fe, FD_FE_LOC) as i32)));
        }
        Ok(None)
    }
    fn set_funcexpr_loc(&mut self, fe: NodeOpt<'pg>, loc: i32) {
        client::fd_set(fe.cast(), FD_FE_LOC, loc as i64 as u64);
    }
    fn planner_info_rtable(&self, root: NodeOpt<'pg>) -> NodeOpt<'pg> {
        let parse = client::fd_ptr(root.cast(), FD_PINFO_PARSE);
        unsafe { borrow_node(read::query_rtable(parse)) }
    }
    fn outer_ref_check(
        &mut self,
        sub: NodeOpt<'pg>,
        owner: NodeOpt<'pg>,
        target: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        outer_ref_walk(self, sub, owner, target, -1)
    }
    fn rel_unnullable_in_from(&mut self, jt: NodeOpt<'pg>, rti: u32) -> Result<bool, SiftError> {
        Ok(run_rel_unnullable_in_from(self, jt, rti))
    }
    fn dep_may_raise_except(&mut self, ctequery: NodeOpt<'pg>, safe_queries: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(unsafe {
            checks::query_raises_except(PgRef::from_raw(ctequery.cast()), PgRef::from_raw(safe_queries.cast()))
        }? != 0)
    }
    fn resolve_values_rtes(&mut self, body: NodeOpt<'pg>, ancestors: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        resolve_values_rtes_rs(body, ancestors)
    }
    fn body_expr_may_raise_stack(
        &mut self,
        parents_tf: NodeOpt<'pg>,
        chk_body: NodeOpt<'pg>,
        expr: NodeOpt<'pg>,
        safe_queries: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        Ok(checks::body_raises(parents_tf, chk_body, expr, safe_queries, 0)? != 0)
    }
    fn drop_restated_sublink(&mut self, sl: NodeOpt<'pg>, owner_ctes: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::drop_restated(sl.cast(), owner_ctes.cast())? != 0)
    }
    fn wrap_rte_offset_zero(&mut self, rte: NodeOpt<'pg>) -> Result<(), SiftError> {
        // SAFETY: `rte` is a live `RangeTblEntry` from the planner query.
        wrap_rte_offset_zero_rs(rte)
    }
}
