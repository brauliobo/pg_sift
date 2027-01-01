#![cfg(feature = "host-pg")]
use crate::pg::{NodeOpt, opt_abi, planner_node, required_node};
use crate::plan::bridge::pg_ast::{PgCteHost, pg_list_from};
use crate::plan::cte::engines::resolve_values_rtes_rs;
use crate::plan::cte::leaf::{
    NK_AGGREF, NK_FUNC, NK_GF, NK_PHV, NK_RTE, NK_SUBLINK, NK_VAR, PG_RTE_CTE, PG_RTE_SUBQUERY, PG_SL_ANY,
    QTW_EXAMINE_RTES_BEFORE, node_tags, p_bms_add, p_lappend, p_list_free, p_list_len, p_list_slice, with_cstr,
};
use crate::plan::cte::tree::{PlanWalkAct, WalkCtrl, make_int_const, make_tle, make_var, stmt_walk};
use crate::plan::fields::{child, list_node, set_fields, typed, write_fields};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, cte, pg};
use crate::plan::join::pg::u64_p;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::INT8OID;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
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
            || (k == NK_PHV && (required_node::<sys::PlaceHolderVar>(&n)?.phlevelsup() as i32) > d)
            || (k == NK_AGGREF && (required_node::<sys::Aggref>(&n)?.agglevelsup() as i32) > d)
            || (k == NK_GF && (required_node::<sys::GroupingFunc>(&n)?.agglevelsup() as i32) > d)
        {
            return Ok(WalkCtrl::Stop);
        }
        if k == NK_RTE {
            if owner.is_some() && read::rte_kind(planner_node(&n)) == PG_RTE_CTE {
                let ok = run_hoistable_cte_ref(host, Some(current), owner, target, d)?;
                return Ok(if ok { WalkCtrl::Skip } else { WalkCtrl::Stop });
            }
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })
}
pub fn wrap_rte_offset_zero_rs(rte: Option<PgRef<'_, PgNode>>) -> Result<(), SiftError> {
    let Some(rte) = rte else { return Ok(()) };
    let entry = Some(rte);
    let rte = rte.as_ptr();
    let range_entry_ref = required_node::<sys::RangeTblEntry>(&rte)?;
    if !range_entry_ref.security_quals().is_empty() {
        return Ok(());
    }
    let rk = range_entry_ref.rtekind().0 as u64;
    if rk == PG_RTE_SUBQUERY {
        if let Some(query) = range_entry_ref.subquery()
            && query.limit_offset().is_none()
            && query.limit_count().is_none()
        {
            write_fields!(query, limitOffset = make_int_const(INT8OID, false, 0)?.cast());
        }
        return Ok(());
    }
    if rk != PG_RTE_CTE || range_entry_ref.self_reference() {
        return Ok(());
    }
    let colnames = range_entry_ref.eref().and_then(|v| list_node(v.colnames())).as_ptr();
    let coltypes = range_entry_ref.coltypes().as_ptr().cast::<PgNode>();
    let coltypmods = range_entry_ref.coltypmods().as_ptr().cast::<PgNode>();
    let colcolls = range_entry_ref.colcollations().as_ptr().cast::<PgNode>();
    let n = p_list_len(colnames);
    if n != p_list_len(coltypes) || n != p_list_len(coltypmods) || n != p_list_len(colcolls) {
        return Ok(());
    }
    let inner = expressions::copy_node(entry)?.as_ptr();
    set_fields!(
        inner,
        RangeTblEntry,
        ctelevelsup = required_node::<sys::RangeTblEntry>(&inner)?.ctelevelsup() + 1,
        alias = ptr::null_mut(),
        inFromCl = true,
    );
    let mut tlist = ptr::null_mut();
    let raw = coltypes as *mut PgNode;
    let types = crate::pg::planner_oids(&raw).iter();
    let raw = coltypmods as *mut PgNode;
    let mods = crate::pg::planner_ints(&raw).iter();
    let raw = colcolls as *mut PgNode;
    let colls = crate::pg::planner_oids(&raw).iter();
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
    let sub =
        checks::single_rel_query(crate::pg::planner_node(&inner.cast()), None, u64_p(tlist))?.as_ptr().cast::<PgNode>();
    set_fields!(sub, Query, limitOffset = make_int_const(INT8OID, false, 0)?.cast());
    write_fields!(
        range_entry_ref,
        rtekind = sys::RTEKind::RTE_SUBQUERY,
        subquery = sub.cast(),
        ctename = ptr::null_mut(),
        ctelevelsup = 0,
        self_reference = false,
        coltypes = ptr::null_mut(),
        coltypmods = ptr::null_mut(),
        colcollations = ptr::null_mut(),
    );
    Ok(())
}
pub fn hit_deferred_fences_rs(stmt: Option<PgRef<'_, PgNode>>, n_fences: i32) -> Result<*mut PgNode, SiftError> {
    let Some(stmt) = stmt else { return Ok(ptr::null_mut()) };
    if n_fences <= 0 {
        return Ok(ptr::null_mut());
    }
    let mut hits = ptr::null_mut::<PgNode>();
    stmt_walk(stmt, &mut |plan, _| {
        let p = plan.as_ptr();
        let (_, _, pk) = node_tags(p);
        if pk == 28 {
            let fns = list_node(required_node::<sys::FunctionScan>(&p)?.functions());
            let functions = super::leaf::node_list(fns);
            if functions.len() == 1 {
                let fe = child!(functions.get(0), RangeTblFunction, funcexpr).as_ptr();
                if node_tags(fe).1 == NK_FUNC {
                    let loc = required_node::<sys::FuncExpr>(&fe)?.location() as i32;
                    let is_js = is_jsonb_srf_oid_rs(read::func_id(planner_node(&fe)) as u32)?;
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
        let link = typed::<sys::SubLink>(sl);
        (
            link.map_or(0, |v| v.sub_link_type().0 as u64) == PG_SL_ANY,
            opt_abi(link.and_then(|v| v.subselect())),
            opt_abi(link.and_then(|v| v.testexpr())),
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
        let cd_jt = child!(cd, Query, jointree);
        let fr =
            expressions::from_expr(child!(cd_jt, FromExpr, fromlist), Default::default())?.as_ptr().cast::<PgNode>();
        set_fields!(chk, Query, jointree = fr.cast());
        let b1 = checks::body_raises(dp, Some(chk_copy), Some(chk_copy), safe_queries, 0)? != 0;
        let b2 = if !b1 {
            checks::body_raises(dp, cd, child!(cd_jt, FromExpr, quals), safe_queries, 0)? != 0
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
        let jt = child!(body, Query, jointree);
        if jt.is_none() {
            return Ok(Vec::new());
        }
        let lp = expressions::implicit_ands(child!(jt, FromExpr, quals))?;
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
        let from = typed::<sys::FromExpr>(child!(body, Query, jointree)).and_then(|v| list_node(v.fromlist()));
        let jt = expressions::from_expr(from, quals)?.as_ptr();
        set_fields!(chk, Query, jointree = jt.cast());
        let r = checks::body_raises(parents_tf, Some(chk_copy), Some(chk_copy), safe_queries, 0)? != 0;
        p_list_free(kl.as_ptr().cast());
        pg::free(chk.cast::<PgNode>())?;
        Ok(r)
    }
    fn make_hoisted_cte(&mut self, sl: NodeOpt<'pg>, id: i32) -> Result<NodeOpt<'pg>, SiftError> {
        let cte_node = expressions::new_cte()?;
        let cte = cte_node.as_ptr();
        let query = child!(sl, SubLink, subselect);
        let sub = query.as_ptr();
        let rte = expressions::new_rte()?.as_ptr().cast::<PgNode>();
        pg::ast_increment_levels(sub, -1, 1)?;
        let name_str = format!("sift_hoisted_{id}");
        let (name_pg, eref) = with_cstr(&name_str, |s| {
            Ok((expressions::copy_string(s.as_ptr().cast_mut().cast())?, expressions::make_alias(s, None)?))
        })?;
        set_fields!(
            cte,
            CommonTableExpr,
            ctename = name_pg.cast(),
            ctematerialized = sys::CTEMaterialize::CTEMaterializeAlways,
            ctequery = sub.cast(),
            cterefcount = 1,
        );
        set_fields!(
            rte,
            RangeTblEntry,
            rtekind = sys::RTEKind::RTE_CTE,
            ctename = name_pg.cast(),
            ctelevelsup = 2,
            inFromCl = true,
        );
        set_fields!(rte, RangeTblEntry, eref = eref.as_ptr().cast());
        let mut cnames = None;
        let (mut ctypes, mut cmods, mut ccolls) = (None, None, None);
        let mut tlist = ptr::null_mut();
        let mut attno = 0i16;
        for tle in crate::plan::fields::required::<sys::Query>(query)?.target_list().of::<sys::TargetEntry>() {
            if tle.resjunk() {
                continue;
            }
            attno += 1;
            let ti = expressions::expression_info(opt_abi(tle.expr()))?;
            let cname = tle.resname().map_or_else(|| format!("c{}", tle.resno()), |s| s.to_string_lossy().into_owned());
            let s_node = with_cstr(&cname, |s| expressions::make_string(s))?;
            cnames = expressions::append(cnames, s_node)?;
            ctypes = expressions::append_oid(ctypes, ti[0])?;
            cmods = expressions::append_int(cmods, ti[1])?;
            ccolls = expressions::append_oid(ccolls, ti[2])?;
            let v = make_var(1, attno, ti[0] as u32, ti[1] as i32, ti[2] as u32, 0)?;
            let te = make_tle(v, attno, Some(&cname), false)?;
            tlist = p_lappend(tlist, te.as_ptr())?;
        }
        set_fields!(
            cte,
            CommonTableExpr,
            ctecolnames = cnames.as_ptr().cast(),
            ctecoltypes = ctypes.as_ptr().cast(),
            ctecoltypmods = cmods.as_ptr().cast(),
            ctecolcollations = ccolls.as_ptr().cast(),
        );
        set_fields!(eref.as_ptr(), Alias, colnames = cnames.as_ptr().cast());
        set_fields!(
            rte,
            RangeTblEntry,
            coltypes = ctypes.as_ptr().cast(),
            coltypmods = cmods.as_ptr().cast(),
            colcollations = ccolls.as_ptr().cast(),
        );
        let wrap = checks::single_rel_query(crate::pg::planner_node(&rte.cast()), None, u64_p(tlist))?
            .as_ptr()
            .cast::<PgNode>();
        set_fields!(sl.as_ptr(), SubLink, subselect = wrap.cast());
        Ok(cte_node)
    }
    fn insert_ctes_before(
        &mut self,
        owner: NodeOpt<'pg>,
        target: NodeOpt<'pg>,
        added: &[NodeOpt<'pg>],
    ) -> Result<(), SiftError> {
        let mut out = ptr::null_mut();
        for &cte in p_list_slice(child!(owner, Query, cte_list).as_ptr()) {
            if cte == target.as_ptr() {
                for &a in added {
                    out = p_lappend(out, a.as_ptr())?;
                }
            }
            out = p_lappend(out, cte)?;
        }
        set_fields!(owner.as_ptr(), Query, cteList = out.cast());
        Ok(())
    }
    fn rtf_jsonb_funcexpr(&mut self, rtf: NodeOpt<'pg>) -> Result<Option<(NodeOpt<'pg>, i32)>, SiftError> {
        let function = child!(rtf, RangeTblFunction, funcexpr);
        let fe = function.as_ptr();
        if node_tags(fe.cast()).1 == NK_FUNC && is_jsonb_srf_oid_rs(read::func_id(planner_node(&fe)) as u32)? {
            return Ok(Some((function, required_node::<sys::FuncExpr>(&fe)?.location() as i32)));
        }
        Ok(None)
    }
    fn set_funcexpr_loc(&mut self, fe: NodeOpt<'pg>, loc: i32) {
        if let Some(func) = typed::<sys::FuncExpr>(fe) {
            crate::plan::fields::write_fields!(func, location = loc);
        }
    }
    fn planner_info_rtable(&self, root: NodeOpt<'pg>) -> NodeOpt<'pg> {
        let parse = child!(root, PlannerInfo, parse);
        child!(parse, Query, rtable)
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
