use crate::pg::{node_ptr, opt_abi, planner_ints, planner_list, planner_node, required_node};
use crate::plan::host::client;
use crate::plan::host::pg::RelationPaths;
use sift_abi::{PgList, PgNode};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
#[cfg(feature = "host-pg")]
pub mod exec;
use crate::hooks::sift_distinct_type_ok;
use crate::plan::consts::OUTER_VAR;
use crate::plan::host::join as join_host;
use crate::plan::join::batch_pipe::SIFT_PIPE_MAX_COLS;
use crate::plan::join::pg::{
    list_append, list_make_ints, list_member, pg_call, pg_call_ret, pg_cost_gucs, pg_expr_type_mod_coll, pg_var_info,
    u64_p,
};
use crate::plan::join::search::exports::{batch_path_rows, child_resno, child_targets, target_has};
use core::ffi::c_void;
use core::ptr;
use sift_abi::agg::SAGG_COUNT_STAR;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::SIFT_AGG_MAX_KEYS;
use sift_planner::join::batch_agg::{bagg_classify_agg_packed, bagg_plan_costs, bagg_plan_gate_ok};
pub const BAGG_MAX_KEYS: usize = SIFT_AGG_MAX_KEYS;
pub const BAGG_MAX_AGGS: usize = 64;
fn plan_has_sift(p_r: Option<PgRef<'_, sift_pg_sys::pg::Node>>) -> Result<bool, SiftError> {
    let Some(p_r) = p_r else {
        return Ok(false);
    };
    let p: *mut PgNode = p_r.as_ptr().cast();
    let p0 = join_host::structs::tail::plan(planner_node(&p))?;
    let p1 = join_host::structs::tail::plan_children(planner_node(&p))?;
    let p2 = join_host::structs::tail::scan(planner_node(&p))?;
    let p3 = join_host::structs::tail::custom_scan(planner_node(&p))?;
    let tag = (p0.0 & 0xffff) as u32;
    if tag == 6 && p3.2 != 0 {
        return Ok(true);
    }
    if matches!(tag, 6 | 13 | 14) && p2.2.is_some() {
        let items = crate::plan::pb::node_list(p2.2);
        for item in items.iter().flatten() {
            if plan_has_sift(Some(item))? {
                return Ok(true);
            }
        }
    }
    let [r3, r0, r1] = [p3.3, p0.3, p1[0]].map(crate::pg::tagged);
    Ok((tag == 10 && plan_has_sift(r3)?) || plan_has_sift(r0)? || plan_has_sift(r1)?)
}
fn cte_touches_sift(
    root: PgRef<'_, sys::PlannerInfo>,
    entry: PgRef<'_, sys::RangeTblEntry>,
) -> Result<bool, SiftError> {
    let mut level = root;
    for _ in 0..entry.ctelevelsup() {
        let Some(parent) = level.parent_root() else { return Ok(false) };
        level = parent;
    }
    let (Some(query), Some(global)) = (level.parse(), root.glob()) else { return Ok(false) };
    for (cte, pid) in query.cte_list().of::<sys::CommonTableExpr>().zip(level.cte_plan_ids().iter()) {
        if cte.ctename() == entry.ctename() {
            return if pid > 0 { plan_has_sift(global.subplans().get(pid as usize - 1)) } else { Ok(false) };
        }
    }
    Ok(false)
}
fn transparent_input(path: PgRef<'_, sys::Path>) -> Option<PgRef<'_, sys::Path>> {
    path.cast::<sys::GatherPath>()
        .and_then(|p| p.subpath())
        .or_else(|| path.cast::<sys::GatherMergePath>()?.subpath())
        .or_else(|| path.cast::<sys::ProjectionPath>()?.subpath())
        .or_else(|| path.cast::<sys::SortPath>()?.subpath())
}
pub fn path_has_sift(
    root: PgRef<'_, sys::PlannerInfo>,
    path: Option<PgRef<'_, sys::Path>>,
    allow_base_rel: bool,
) -> Result<bool, SiftError> {
    let Some(path) = path else { return Ok(false) };
    if let Some(cp) = path.cast::<sys::CustomPath>()
        && crate::plan::pb::misc_plan::is_agg_path_rs(Some(cp))
    {
        return Ok(true);
    }
    if let Some(child) = transparent_input(path).or_else(|| path.cast::<sys::LimitPath>()?.subpath()) {
        return path_has_sift(root, Some(child), allow_base_rel);
    }
    if let Some(sub) = path.cast::<sys::SubqueryScanPath>() {
        let subroot = path.parent().and_then(|r| r.subroot()).unwrap_or(root);
        return path_has_sift(subroot, sub.subpath(), allow_base_rel);
    }
    if let Some(children) = super::search::errors::append_children(path) {
        for child in children.of::<sys::Path>() {
            if path_has_sift(root, Some(child), allow_base_rel)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if let Some(join) = path.cast::<sys::JoinPath>() {
        return Ok(path_has_sift(root, join.outerjoinpath(), allow_base_rel)?
            || path_has_sift(root, join.innerjoinpath(), allow_base_rel)?);
    }
    let Some(rel) = path.parent().filter(|r| r.reloptkind() == sys::RelOptKind::RELOPT_BASEREL) else {
        return Ok(false);
    };
    let Some(entry) =
        root.rte(rel.relid()).or_else(|| root.parse()?.rtable().get(rel.relid().checked_sub(1)? as usize)?.cast())
    else {
        return Ok(false);
    };
    match entry.rtekind() {
        sys::RTEKind::RTE_CTE => cte_touches_sift(root, entry),
        sys::RTEKind::RTE_RELATION if allow_base_rel => super::search::relations::indexed(root, rel.relids()),
        _ => Ok(false),
    }
}
pub fn sift_agg_path_has_sift_op(root: PgRef<'_, sys::PlannerInfo>, path: Option<PgRef<'_, sys::Path>>) -> bool {
    pg_call_ret(false, || path_has_sift(root, path, false))
}
struct VarCheck<'a> {
    target: PgListRef<'a, sys::Node>,
    ok: bool,
}
impl crate::plan::join::pg::ExprWalk for VarCheck<'_> {
    fn step(&mut self, n: u64) -> Result<bool, SiftError> {
        if n == 0 || !self.ok {
            return Ok(false);
        }
        let exprs = u64_p(self.target.as_ptr());
        if list_member(exprs, n)? {
            return Ok(false);
        }
        let tag = join_host::jpg_node_tag(planner_node(&node_ptr(n).cast()))? as u32;
        let is_exec_param = tag == 3 && (join_host::structs::parameter(n, None)?[0] & 0xffff_ffff) == 1;
        if matches!(tag, 1 | 11 | 8 | 12 | 13 | 10) || is_exec_param {
            self.ok = if tag == 1 {
                let (rel, att, _, level, ..) = pg_var_info(planner_node(&node_ptr(n)))?;
                level == 0 && target_has(self.target, rel, att)
            } else {
                false
            };
            return Ok(false);
        }
        Ok(join_host::walk_expr(n, self)? != 0)
    }
}
fn expr_resolvable(target: PgListRef<'_, sys::Node>, n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(true);
    }
    if crate::plan::host::pg::ast_volatile(node_ptr(n))? != 0 {
        return Ok(false);
    }
    let mut vc = VarCheck { target, ok: true };
    crate::plan::join::pg::ExprWalk::step(&mut vc, n)?;
    Ok(vc.ok)
}
struct BaggPlanItem {
    kind: u32,
    aggref: *mut PgNode,
    arg: *mut PgNode,
    filter: *mut PgNode,
    arg_typid: u32,
    restype: u32,
    is_gen: bool,
}
struct BaggPlan<'a> {
    in_pt: PgListRef<'a, sys::Node>,
    keys: u64,
    aggs: Vec<BaggPlanItem>,
    ok: bool,
    keys_pass: bool,
}
impl crate::plan::join::pg::ExprWalk for BaggPlan<'_> {
    fn step(&mut self, n: u64) -> Result<bool, SiftError> {
        let bp = self;
        if n == 0 || !bp.ok {
            return Ok(false);
        }
        let tag = join_host::jpg_node_tag(planner_node(&node_ptr(n).cast()))? as u32;
        if bp.keys_pass {
            if tag == 12 {
                return Ok(false);
            }
            for item in client::list_ptrs(crate::pg::u64_ptr::<PgList>(bp.keys).cast()) {
                if join_host::equal(node_ptr(n), item.cast())? != 0 {
                    return Ok(false);
                }
            }
            if tag == 1 {
                bp.ok = false;
                return Ok(false);
            }
            return Ok(join_host::walk_expr(n, bp)? != 0);
        }
        if tag == 12 {
            for it in &bp.aggs {
                if join_host::equal(it.aggref, node_ptr(n))? != 0 {
                    return Ok(false);
                }
            }
            let ag = join_host::complex::aggregate_properties(planner_node(&node_ptr(n).cast()))?;
            let flags0 = ag.0;
            let pkind = ((flags0 >> 8) & 0xff) as u32;
            let agglevelsup = ((flags0 >> 16) & 0xffff) as u32;
            let nargs = (flags0 >> 32) as i32;
            let arg = ag.1;
            let filter = ag.2;
            let restype = ag.3 as u32;
            let incoll = (ag.3 >> 32) as u32;
            let (atyp, acoll) = if arg != 0 {
                let e = pg_expr_type_mod_coll(planner_node(&node_ptr(arg)))?;
                (e.0, e.2)
            } else {
                (0, 0)
            };
            let a_info = if atyp != 0 { join_host::ext::aggregate_class(u64::from(atyp), 0)? } else { [0; 4] };
            let fl = ((flags0 & 1) as u32)
                | (((flags0 >> 1) as u32 & 1) << 1)
                | (((flags0 >> 2) as u32 & 1) << 2)
                | (((flags0 >> 3) as u32 & 1) << 3)
                | (((flags0 >> 4) as u32 & 1) << 4)
                | (u32::from(filter == 0 || expr_resolvable(bp.in_pt, filter)?) << 5)
                | (((flags0 >> 5) as u32 & 1) << 6)
                | (u32::from(arg != 0 && expr_resolvable(bp.in_pt, arg)?) << 7)
                | (u32::from(atyp != 0 && a_info[2] != 0) << 8)
                | (u32::from(atyp != 0 && sift_distinct_type_ok(atyp)) << 9)
                | (u32::from(arg != 0 && join_host::ext::aggregate_class(u64::from(acoll), 1)?[3] != 0) << 10)
                | (((flags0 >> 6) as u32 & 1) << 11)
                | (u32::from(join_host::ext::aggregate_class(u64::from(incoll), 1)?[1] != 0) << 12);
            let cls = if atyp != 0 { a_info[0] as u32 } else { 0 };
            let res = bagg_classify_agg_packed(fl, agglevelsup, pkind, nargs, atyp, cls);
            if bp.aggs.len() >= BAGG_MAX_AGGS || !res.ok {
                bp.ok = false;
            } else {
                bp.aggs.push(BaggPlanItem {
                    kind: res.kind,
                    aggref: node_ptr(n),
                    arg: if pkind == SAGG_COUNT_STAR { ptr::null_mut() } else { node_ptr(arg) },
                    filter: node_ptr(filter),
                    arg_typid: res.arg_typid,
                    restype,
                    is_gen: res.is_gen,
                });
            }
            return Ok(false);
        }
        if tag == 31 || tag == 13 {
            bp.ok = false;
            return Ok(false);
        }
        Ok(join_host::walk_expr(n, bp)? != 0)
    }
}
struct RemapOuterCtx<'a> {
    tlist: PgListRef<'a, sys::Node>,
}
impl crate::plan::join::pg::ExprMutate for RemapOuterCtx<'_> {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        if n == 0 {
            return Ok(0);
        }
        let c = self;
        for te in c.tlist.iter().flatten() {
            let ti = join_host::structs::target_fields(te.cast());
            if ti.2 == 0 && (join_host::equal(ti.0.as_ptr(), node_ptr(n))? != 0) {
                let (ty, tm, co) = pg_expr_type_mod_coll(planner_node(&ti.0.as_ptr()))?;
                return join_host::complex::make_var(
                    u64::from(OUTER_VAR),
                    ti.1,
                    u64::from(ty),
                    tm as u32 as u64,
                    u64::from(co),
                )
                .map(|v| v[0]);
            }
        }
        if (join_host::jpg_node_tag(planner_node(&node_ptr(n).cast()))? as u32) == 1 {
            let (rel, att, ty, _, tm, co, _) = pg_var_info(planner_node(&node_ptr(n)))?;
            let resno = child_resno(c.tlist, rel, att);
            if resno > 0 {
                return join_host::complex::make_var(
                    u64::from(OUTER_VAR),
                    resno as u64,
                    u64::from(ty),
                    tm as u32 as u64,
                    u64::from(co),
                )
                .map(|v| v[0]);
            }
            return Ok(n);
        }
        join_host::mutate_expr(n, c)
    }
}
pub extern "C" fn sift_agg_batch_agg_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
) {
    pg_call(|| {
        if input_rel.is_null() {
            return Ok(());
        }
        let (r, in_r, out_r, ex) =
            (root.cast::<c_void>(), input_rel.cast::<c_void>(), output_rel.cast::<c_void>(), extra);
        let (planner, input) = unsafe {
            (
                sift_pg_base::pg::planner::live::<sys::PlannerInfo, _>(root)?,
                sift_pg_base::pg::planner::live::<sys::RelOptInfo, _>(input_rel)?,
            )
        };
        let Some(path) = input.cheapest_total_path() else { return Ok(()) };
        let in_path = path.as_ptr().cast::<PgNode>();
        let output = unsafe { sift_pg_base::pg::planner::live::<sys::RelOptInfo, _>(output_rel)? };
        let mut has_native = false;
        let mut lists = RelationPaths::new(output);
        for mut q in lists.paths().of::<sys::Path>().chain(lists.partial().of::<sys::Path>()) {
            while let Some(child) = transparent_input(q) {
                q = child
            }
            if q.cast::<sys::CustomPath>().is_some() && join_host::ext::tail::custom_path(q.node())?.0 & 32 != 0 {
                has_native = true;
                break;
            }
        }
        // SAFETY: `r` is the planner state of this call.
        let gexprs = crate::plan::pb::core::group_exprs_of_rs(unsafe { PgRef::from_raw(r.cast()) })?;
        let gucs = pg_cost_gucs()?;
        let r0 = join_host::structs::planner(planner_node(&r.cast()))?;
        let q0 = join_host::structs::query_flags(r0[0])?;
        let q1 = join_host::structs::query_clauses(r0[0])?;
        let in0 = join_host::structs::relation(planner_node(&in_r.cast()))?;
        let root = unsafe { PgRef::from_raw(r.cast()) };
        let is_base_rel = (in0[0] & 0xff) == 0
            && join_host::complex::tail::planner_entry(root, in0[0] >> 32).is_none_or(|r| r.rtekind().0 == 0);
        let fail = u32::from(!gucs.sift_enable_agg)
            | (u32::from(gucs.sift_planning_without_sift_agg) << 1)
            | (u32::from((q0[0] & 0xff) != 1) << 2)
            | (u32::from(q1[3] != 0) << 3)
            | (u32::from(crate::ile::safety::query_has_rls_root_impl(planner_node(&r.cast()))?) << 4)
            | (u32::from(((r0[3] >> 2) & 1) != 0) << 5)
            | (u32::from(((q0[0] >> 14) & 1) != 0) << 6)
            | (u32::from(((q0[0] >> 9) & 1) != 0) << 7)
            | (u32::from(join_host::complex::tail::path_info(planner_node(&in_path.cast()))?[3] != 0) << 8)
            | (u32::from(is_base_rel) << 9)
            | (u32::from(!path_has_sift(planner, Some(path), false)?) << 10)
            | (u32::from(has_native) << 11);
        let in_pt = path.pathtarget().map_or(PgListRef::NIL, |t| t.exprs());
        let in_ncols = in_pt.len() as i32;
        if !bagg_plan_gate_ok(fail, in_ncols, SIFT_PIPE_MAX_COLS as i32, gexprs.len() as i32, BAGG_MAX_KEYS as i32) {
            return Ok(());
        }
        let mut bp = BaggPlan { in_pt, keys: 0, aggs: Vec::new(), ok: true, keys_pass: false };
        for k in client::list_ptrs(gexprs.as_ptr().cast()) {
            if !expr_resolvable(bp.in_pt, k as usize as u64)? {
                return Ok(());
            }
            bp.keys = list_append(
                bp.keys,
                crate::plan::bridge::pg::copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(&k.cast())))?,
            )?;
        }
        let having = if !ex.is_null() { join_host::grouppathextradata_havingqual(ex.cast())? } else { 0 };
        let out_exprs = join_host::structs::relation(planner_node(&out_r.cast()))?[3];
        for pass in 0..2 {
            bp.keys_pass = pass == 1;
            crate::plan::join::pg::ExprWalk::step(&mut bp, out_exprs)?;
            if having != 0 {
                crate::plan::join::pg::ExprWalk::step(&mut bp, having)?;
            }
            if !bp.ok || (pass == 0 && bp.keys == 0 && bp.aggs.is_empty()) {
                return Ok(());
            }
        }
        let (mut scan_tlist, mut agg_items) = (0u64, 0u64);
        for item in client::list_ptrs(crate::pg::u64_ptr::<PgList>(bp.keys).cast()) {
            let k = crate::plan::bridge::pg::copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(&item.cast())))?;
            let resno = client::list_length(crate::pg::u64_ptr(scan_tlist)) + 1;
            scan_tlist = list_append(scan_tlist, join_host::make_target_entry(k, resno)?)?;
        }
        for it in &bp.aggs {
            let meta = list_make_ints(&[it.kind as i32, it.arg_typid as i32, it.restype as i32, i32::from(it.is_gen)])?;
            let resno = client::list_length(crate::pg::u64_ptr(scan_tlist)) + 1;
            scan_tlist = list_append(
                scan_tlist,
                join_host::make_target_entry(
                    crate::plan::bridge::pg::copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(&it.aggref)))?,
                    resno,
                )?,
            )?;
            let item = join_host::complex::make_list(&[
                meta,
                crate::plan::bridge::pg::copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(&it.arg)))?,
                crate::plan::bridge::pg::copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(&it.filter)))?,
                crate::plan::bridge::pg::copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(&it.aggref)))?,
            ])?
            .as_ptr()
            .cast::<PgNode>();
            agg_items = list_append(agg_items, u64_p(item))?;
        }
        let ip1 = join_host::structs::tail::path_costs(planner_node(&in_path))?;
        let in_rows = f64::from_bits(ip1[0]);
        let groups = crate::plan::host::pg::estimate_groups(r.cast(), node_ptr(bp.keys), f64::from_bits(ip1[0]))?;
        let (startup, total) = bagg_plan_costs(
            f64::from_bits(ip1[2]),
            gucs.cpu_operator_cost,
            gucs.cpu_tuple_cost,
            client::list_length(crate::pg::u64_ptr::<PgList>(bp.keys)) as i32,
            bp.aggs.len() as i32,
            in_ncols,
            in_rows,
            batch_path_rows(path)?,
            groups,
        );
        let priv_l = join_host::complex::make_list(&[
            scan_tlist,
            bp.keys,
            agg_items,
            crate::plan::bridge::pg::copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(&node_ptr(having))))?,
        ])?
        .as_ptr()
        .cast::<PgNode>();
        let cpaths = join_host::complex::make_list(&[u64_p(in_path)])?.as_ptr().cast::<PgNode>();
        join_host::complex::tail::join_custom_path(
            2,
            required_node(&out_r.cast())?,
            [startup, total, groups],
            planner_list(&priv_l.cast()),
            unsafe { PgListRef::from_raw(cpaths.cast()) },
            (ip1[3] >> 32) as i32,
            false,
            false,
            0,
        )?
        .publish(&mut lists)
    });
}
pub fn bagg_plan_path<'pg>(
    _root: PgRef<'pg, sift_pg_sys::pg::Node>,
    _rel: Option<PgRef<'pg, sift_pg_sys::pg::Node>>,
    best_r: PgRef<'pg, sift_pg_sys::pg::Node>,
    tlist_r: PgListRef<'pg, sift_pg_sys::pg::Node>,
    _clauses: PgListRef<'pg, sift_pg_sys::pg::Node>,
    custom_plans_r: PgListRef<'pg, sift_pg_sys::pg::Node>,
) -> Result<Option<PgRef<'pg, PgNode>>, SiftError> {
    let (best, tlist, custom_plans) =
        (best_r.as_ptr().cast::<PgNode>(), tlist_r.as_ptr().cast::<PgNode>(), custom_plans_r.as_ptr().cast::<PgNode>());
    let (_, cp) = join_host::ext::tail::custom_path(best_r)?;
    let priv_l = cp.custom_private().map_or(ptr::null_mut(), |n| n.as_ptr().cast::<PgNode>());
    let ctlist = child_targets(custom_plans_r, 0)?;
    let mut rctx = RemapOuterCtx { tlist: ctlist };
    let mut keys_out = 0u64;
    let keys_in = client::list_node(priv_l.cast(), 1).cast::<c_void>();
    for k in client::list_ptrs((keys_in).cast()) {
        let m = crate::plan::join::pg::ExprMutate::step(
            &mut rctx,
            crate::plan::bridge::pg::copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(&k.cast())))?,
        )?;
        let dres = if m != 0 && (join_host::jpg_node_tag(planner_node(&node_ptr(m).cast()))? as u32) == 1 {
            let v = pg_var_info(planner_node(&node_ptr(m)))?;
            if v.0 == OUTER_VAR { i32::from(v.1) } else { 0 }
        } else {
            0
        };
        let coll = pg_expr_type_mod_coll(planner_node(&k.cast()))?.2;
        let entry = join_host::complex::make_list(&[
            join_host::make_integer(i64::from(dres) as u64)?,
            join_host::make_integer(u64::from(coll))?,
            m,
        ])?
        .as_ptr()
        .cast::<PgNode>();
        keys_out = list_append(keys_out, u64_p(entry))?;
    }
    let mut aggs_out = 0u64;
    let aggs_in = client::list_node(priv_l.cast(), 2);
    for (i, item) in client::list_ptrs(aggs_in.cast()).map(|p| p.cast::<PgList>()).enumerate() {
        let meta = client::list_node(item, 0);
        let marg = crate::plan::join::pg::ExprMutate::step(
            &mut rctx,
            crate::plan::bridge::pg::copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(
                &client::list_node(item, 1).cast(),
            )))?,
        )?;
        let mfilt = crate::plan::join::pg::ExprMutate::step(
            &mut rctx,
            crate::plan::bridge::pg::copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(
                &client::list_node(item, 2).cast(),
            )))?,
        )?;
        let gref = if (client::list_int(planner_ints(&(meta as *mut PgNode)), 3) as i32) != 0 {
            join_host::complex::copy(
                planner_node(&(client::list_node(item, 3)).cast()),
                (i + 1) as u64,
                client::list_int(planner_ints(&(meta as *mut PgNode)), 1),
            )?
            .as_ptr()
            .cast::<PgNode>()
        } else {
            ptr::null_mut()
        };
        let dres = if marg != 0 && (join_host::jpg_node_tag(planner_node(&node_ptr(marg).cast()))? as u32) == 1 {
            let v = pg_var_info(planner_node(&node_ptr(marg)))?;
            if v.0 == OUTER_VAR { i32::from(v.1) } else { 0 }
        } else {
            0
        };
        let entry = join_host::complex::make_list(&[
            u64_p(meta),
            join_host::make_integer(i64::from(dres) as u64)?,
            marg,
            mfilt,
            u64_p(gref),
        ])?
        .as_ptr()
        .cast::<PgNode>();
        aggs_out = list_append(aggs_out, u64_p(entry))?;
    }
    let best_rows = f64::from_bits(join_host::structs::tail::path_costs(planner_node(&best))?[0]);
    let rows_int = best_rows.min(f64::from(i32::MAX)) as i32;
    let cpriv =
        join_host::complex::make_list(&[keys_out, aggs_out, join_host::make_integer(i64::from(rows_int) as u64)?])?
            .as_ptr()
            .cast::<PgNode>();
    join_host::complex::tail::custom_scan_plan(
        2,
        planner_list(&tlist.cast()),
        planner_list(&(client::list_node(priv_l.cast(), 3)).cast()),
        u64::from(cp.flags()),
        planner_list(&custom_plans.cast()),
        planner_list(&(client::list_node(priv_l.cast(), 0)).cast()),
        planner_list(&cpriv.cast()),
        0,
    )
    .map(|v| unsafe { PgRef::from_raw(v.as_ptr().cast::<PgNode>()) })
}
