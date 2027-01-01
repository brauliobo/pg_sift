#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;

use crate::plan::bridge::pg_ast::{PgCteHost, pg_list_from};
use crate::plan::cte::engines::resolve_values_rtes_rs;
use crate::plan::cte::leaf::{
    FD_AGG_LVLSUP, FD_ALIAS_COLNAMES, FD_CTE_COLCOLLS, FD_CTE_COLNAMES, FD_CTE_COLTYPES, FD_CTE_COLTYPMODS, FD_CTE_MAT,
    FD_CTE_NAME, FD_CTE_QUERY, FD_CTE_REFCOUNT, FD_FE_LOC, FD_FROM_LIST, FD_FROM_QUALS, FD_FSCAN_FUNCS, FD_GF_LVLSUP,
    FD_PHV_LVLSUP, FD_PINFO_PARSE, FD_Q_CTES, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_RTE_ALIAS,
    FD_RTE_COLCOLLS, FD_RTE_COLTYPES, FD_RTE_COLTYPMODS, FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_EREF, FD_RTE_IN_FROM,
    FD_RTE_KIND, FD_RTE_SEC_QUALS, FD_RTE_SELF_REF, FD_RTE_SUBQUERY, FD_RTF_EXPR, FD_SL_SUBSELECT, FD_SL_TESTEXPR,
    FD_SL_TYPE, FD_TE_RESNAME, NK_AGGREF, NK_FUNC, NK_GF, NK_PHV, NK_RTE, NK_SUBLINK, NK_VAR, PG_CTE_MAT_ALWAYS,
    PG_RTE_CTE, PG_RTE_SUBQUERY, PG_SL_ANY, QTW_EXAMINE_RTES_BEFORE, cstr_string, fd_get, fd_ptr, fd_set, fd_set_ptr,
    node_tags, p_bms_add, p_lappend, p_list_free, p_list_len, p_list_slice, with_cstr,
};
use crate::plan::cte::tree::{PlanWalkAct, WalkCtrl, make_int_const, make_tle, make_var, stmt_walk};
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
    crate::plan::cte::tree::walk_with_depth(node, depth, qf, &mut |current, d| {
        let n = current.as_ptr();
        let (_, k, _) = node_tags(n.cast());
        if (k == NK_VAR && (read::var_levelsup(n) as i32) > d)
            || (k == NK_PHV && (fd_get(n, FD_PHV_LVLSUP) as i32) > d)
            || (k == NK_AGGREF && (fd_get(n, FD_AGG_LVLSUP) as i32) > d)
            || (k == NK_GF && (fd_get(n, FD_GF_LVLSUP) as i32) > d)
        {
            return Ok(WalkCtrl::Stop);
        }
        if k == NK_RTE {
            if owner.is_some() && read::rte_kind(crate::pg::planner_node(&n)) == PG_RTE_CTE {
                let ok = run_hoistable_cte_ref(host, Some(current), owner, target, d)?;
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
    let entry = Some(rte);
    let rte = rte.as_ptr();
    if fd_get(rte, FD_RTE_SEC_QUALS) != 0 {
        return Ok(());
    }
    let rk = read::rte_kind(crate::pg::planner_node(&rte));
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
    let inner = expressions::copy_node(entry)?.as_ptr();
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
        let v = make_var(1, (i + 1) as i16, ty, typmod, coll, 0)?;
        let te = expressions::target_entry(
            v,
            (i + 1) as i16,
            (!sval_ptr.is_null()).then(|| unsafe { core::ffi::CStr::from_ptr(sval_ptr.cast()) }),
            false,
        )?
        .as_ptr();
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
    stmt_walk(stmt, &mut |plan, _| {
        let p = plan.as_ptr();
        let (_, _, pk) = node_tags(p);
        if pk == 28 {
            let fns = super::leaf::child(Some(plan), FD_FSCAN_FUNCS);
            let functions = super::leaf::node_list(fns);
            if functions.len() == 1 {
                let fe = super::leaf::child(functions.get(0), FD_RTF_EXPR).as_ptr();
                if node_tags(fe).1 == NK_FUNC {
                    let loc = fd_get(fe, FD_FE_LOC) as i32;
                    let is_js = is_jsonb_srf_oid_rs(read::func_id(crate::pg::planner_node(&fe)) as u32)?;
                    let has_vp = expressions::has_vars(fns)? != 0 || checks::exec_param(fns)? != 0;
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
        super::tree::query_parts(q, |node, kind| {
            if kind == NK_SUBLINK {
                out.push(node);
            }
        })?;
        Ok(out)
    }
    fn sublink_info(&self, sl: NodeOpt<'pg>) -> (bool, NodeOpt<'pg>, NodeOpt<'pg>) {
        if sl.is_none() || client::node_tags(sl.as_ptr().cast(), false).1 != NK_SUBLINK {
            return (false, None, None);
        }
        (
            client::fd_get(sl.as_ptr().cast(), FD_SL_TYPE) == PG_SL_ANY,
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
        let da = da_node.as_ptr();
        let dp = run_parents_top_first(self, da_node)?;
        let cd = resolve_values_rtes_rs(dq, da_node)?;
        let chk_copy = expressions::shallow_query(cd)?;
        let chk = chk_copy.as_ptr();
        let cd_jt = super::leaf::child(cd, FD_Q_JOINTREE);
        let fr = expressions::from_expr(super::leaf::child(cd_jt, FD_FROM_LIST), Default::default())?
            .as_ptr()
            .cast::<PgNode>();
        fd_set_ptr(chk, FD_Q_JOINTREE, fr);
        let b1 = checks::body_raises(dp, Some(chk_copy), Some(chk_copy), safe_queries, 0)? != 0;
        let b2 = if !b1 {
            checks::body_raises(dp, cd, super::leaf::child(cd_jt, FD_FROM_QUALS), safe_queries, 0)? != 0
        } else {
            false
        };
        pg::free(chk.cast::<PgNode>())?;
        p_list_free(dp.as_ptr().cast());
        if da.cast::<PgNode>() != ancestors.as_ptr().cast::<PgNode>() {
            p_list_free(da.cast());
        }
        Ok((b1, b2))
    }
    fn body_quals_implicit(&mut self, body: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let jt = super::leaf::child(body, FD_Q_JOINTREE);
        if jt.is_none() {
            return Ok(Vec::new());
        }
        let lp = expressions::implicit_ands(super::leaf::child(jt, FD_FROM_QUALS))?;
        Ok(lp.iter().collect())
    }
    fn check_body_keep_raises(
        &mut self,
        parents_tf: NodeOpt<'pg>,
        body: NodeOpt<'pg>,
        chk_body: NodeOpt<'pg>,
        keep: &[NodeOpt<'pg>],
        safe_queries: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        let chk_copy = expressions::shallow_query(chk_body)?;
        let chk = chk_copy.as_ptr();
        let kl = pg_list_from(keep.iter().copied())?;
        let quals = if kl.is_none() { None } else { expressions::explicit_ands(kl)? };
        let from = super::leaf::child(super::leaf::child(body, FD_Q_JOINTREE), FD_FROM_LIST);
        let jt = expressions::from_expr(from, quals)?.as_ptr();
        fd_set_ptr(chk, FD_Q_JOINTREE, jt);
        let r = checks::body_raises(parents_tf, Some(chk_copy), Some(chk_copy), safe_queries, 0)? != 0;
        p_list_free(kl.as_ptr().cast());
        pg::free(chk.cast::<PgNode>())?;
        Ok(r)
    }
    fn make_hoisted_cte(&mut self, sl: NodeOpt<'pg>, id: i32) -> Result<NodeOpt<'pg>, SiftError> {
        let cte_node = expressions::new_cte()?;
        let cte = cte_node.as_ptr();
        let query = super::leaf::child(sl, FD_SL_SUBSELECT);
        let sub = query.as_ptr();
        let rte = expressions::new_rte()?.as_ptr().cast::<PgNode>();
        pg::ast_increment_levels(sub, -1, 1)?;
        let name_str = format!("sift_hoisted_{id}");
        let (name_pg, eref) = with_cstr(&name_str, |s| {
            Ok((expressions::copy_string(s.as_ptr().cast_mut().cast())?, expressions::make_alias(s, None)?))
        })?;
        fd_set_ptr(cte, FD_CTE_NAME, name_pg.cast::<PgNode>());
        fd_set(cte, FD_CTE_MAT, PG_CTE_MAT_ALWAYS);
        fd_set_ptr(cte, FD_CTE_QUERY, sub);
        fd_set(cte, FD_CTE_REFCOUNT, 1);
        fd_set(rte, FD_RTE_KIND, PG_RTE_CTE);
        fd_set_ptr(rte, FD_RTE_CTENAME, name_pg.cast::<PgNode>());
        fd_set(rte, FD_RTE_CTE_LVL, 2);
        fd_set(rte, FD_RTE_IN_FROM, 1);

        fd_set_ptr(rte, FD_RTE_EREF, eref.as_ptr());
        let mut cnames = None;
        let (mut ctypes, mut cmods, mut ccolls) = (None, None, None);
        let mut tlist = ptr::null_mut();
        let mut attno = 0i16;
        for entry in super::leaf::node_list(super::leaf::child(query, super::leaf::FD_Q_TLIST)).iter() {
            let tle = entry.as_ptr();
            if read::tle_resjunk(crate::pg::planner_node(&tle)) != 0 {
                continue;
            }
            attno += 1;
            let ex = super::leaf::child(entry, super::leaf::FD_TE_EXPR);
            let ti = expressions::expression_info(ex)?;
            let rname = fd_ptr(tle, FD_TE_RESNAME);
            let cname = if !rname.is_null() {
                // SAFETY: `rname` is a live NUL-terminated `TargetEntry.resname`.
                cstr_string(unsafe { PgRef::from_raw(rname.cast()) })
            } else {
                format!("c{}", read::tle_resno(crate::pg::planner_node(&tle)) as i16)
            };
            let s_node = with_cstr(&cname, |s| expressions::make_string(s))?;
            cnames = expressions::append(cnames, s_node)?;
            ctypes = expressions::append_oid(ctypes, ti[0])?;
            cmods = expressions::append_int(cmods, ti[1])?;
            ccolls = expressions::append_oid(ccolls, ti[2])?;
            let v = make_var(1, attno, ti[0] as u32, ti[1] as i32, ti[2] as u32, 0)?;
            let te = make_tle(v, attno, Some(&cname), false)?;
            tlist = p_lappend(tlist, te.as_ptr())?;
        }
        fd_set_ptr(cte, FD_CTE_COLNAMES, cnames.as_ptr());
        fd_set_ptr(cte, FD_CTE_COLTYPES, ctypes.as_ptr());
        fd_set_ptr(cte, FD_CTE_COLTYPMODS, cmods.as_ptr());
        fd_set_ptr(cte, FD_CTE_COLCOLLS, ccolls.as_ptr());
        fd_set_ptr(eref.as_ptr(), FD_ALIAS_COLNAMES, cnames.as_ptr());
        fd_set_ptr(rte, FD_RTE_COLTYPES, ctypes.as_ptr());
        fd_set_ptr(rte, FD_RTE_COLTYPMODS, cmods.as_ptr());
        fd_set_ptr(rte, FD_RTE_COLCOLLS, ccolls.as_ptr());
        let wrap = checks::single_rel_query(rte, ptr::null_mut(), u64_p(tlist))?;
        client::fd_set_ptr(sl.as_ptr(), FD_SL_SUBSELECT, wrap);
        Ok(cte_node)
    }
    fn insert_ctes_before(
        &mut self,
        owner: NodeOpt<'pg>,
        target: NodeOpt<'pg>,
        added: &[NodeOpt<'pg>],
    ) -> Result<(), SiftError> {
        let mut out = ptr::null_mut();
        for &cte in p_list_slice(client::fd_ptr(owner.as_ptr(), FD_Q_CTES)) {
            if cte == target.as_ptr() {
                for &a in added {
                    out = p_lappend(out, a.as_ptr())?;
                }
            }
            out = p_lappend(out, cte)?;
        }
        client::fd_set_ptr(owner.as_ptr(), FD_Q_CTES, out);
        Ok(())
    }
    fn rtf_jsonb_funcexpr(&mut self, rtf: NodeOpt<'pg>) -> Result<Option<(NodeOpt<'pg>, i32)>, SiftError> {
        let function = super::leaf::child(rtf, FD_RTF_EXPR);
        let fe = function.as_ptr();
        if node_tags(fe.cast()).1 == NK_FUNC && is_jsonb_srf_oid_rs(read::func_id(crate::pg::planner_node(&fe)) as u32)?
        {
            return Ok(Some((function, fd_get(fe, FD_FE_LOC) as i32)));
        }
        Ok(None)
    }
    fn set_funcexpr_loc(&mut self, fe: NodeOpt<'pg>, loc: i32) {
        client::fd_set(fe.as_ptr().cast(), FD_FE_LOC, loc as i64 as u64);
    }
    fn planner_info_rtable(&self, root: NodeOpt<'pg>) -> NodeOpt<'pg> {
        let parse = super::leaf::child(root, FD_PINFO_PARSE);
        super::leaf::child(parse, super::leaf::FD_Q_RTABLE)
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
            checks::query_raises_except(
                PgRef::from_raw(ctequery.as_ptr().cast()),
                PgRef::from_raw(safe_queries.as_ptr().cast()),
            )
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
        crate::plan::tail::placeholder::drop_restated(sl, owner_ctes)
    }
    fn wrap_rte_offset_zero(&mut self, rte: NodeOpt<'pg>) -> Result<(), SiftError> {
        // SAFETY: `rte` is a live `RangeTblEntry` from the planner query.
        wrap_rte_offset_zero_rs(rte)
    }
}

use sift_pg_base::pg::borrow::PgRefOpt;
