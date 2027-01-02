use super::key_rels::{Expr, Root};
use super::lat_keys::subquery_rte_impl;
use super::lat_plan::{DimSup, KeyedSup, dim_sup_cb, keyed_sup_cb};
use super::native;
use crate::abi::consts::{RTE_CTE, RTE_FUNCTION, RTE_SUBQUERY};
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    MutAction, TAG_FUNCEXPR, TAG_NEST_PATH, TAG_PROJECTION_PATH, TAG_VAR, add_named_target, list_append, list_first,
    list_len, node_tag, own_column, remap_var, set_join_quals, tree_mutate, u64_ptr,
};
use crate::pg::node_ptr;
use crate::plan::bridge::ast::{PgAstBridge, impl_pg_ast_host_forward};
use crate::plan::bridge::ast_helpers::make_query_impl;
use crate::plan::dim::lateral_memo::{lat_memo_with_reg, sift_rs_lat_memo_gone};

use crate::plan::host::pg::bms_free;
use crate::plan::join::pg::u64_p;
use crate::plan::pb::read::probe_run_cost_rs;
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::INT8OID;
use sift_abi::{PgList, PgNode};
use sift_agg_vexpr::ast::PgPtr;
use sift_agg_vexpr::lateral_memo::{
    LatKeyedPlanSnap, LateralMemoHost, SIFT_DEFERRED_LOC_BASE, memo_find_dim, memo_plan_keyed, memo_put_dim,
};
use sift_host::SiftError;
use sift_pg_agg_exec::shared::fields;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_base::pg::tree::{QueryWalk, any_child, any_query_child};
use sift_pg_base::pg::{McxtOps, McxtRef, guard, planner};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg as sys;
/// C-ABI mirror of `SiftAggLatLevels` (`src/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggLatLevels {
    pub local: bool,
    pub up1: bool,
    pub up2: bool,
    pub deeper: bool,
}
pub fn lat_levels_walk(n: Expr<'_>, r: &mut CSiftAggLatLevels) -> Result<(), SiftError> {
    let Some(node) = n else { return Ok(()) };
    if let Some(var) = node.cast::<sys::Var>() {
        let up = var.varlevelsup();
        r.local |= up == 0;
        r.up1 |= up == 1;
        r.up2 |= up == 2;
        r.deeper |= up > 2;
    } else if node.cast::<sys::PlaceHolderVar>().is_some() {
        match plain_placeholder(node) {
            Some(var) => return lat_levels_walk(Some(var), r),
            None => r.deeper = true,
        }
    } else if matches!(node.tag(), sys::NodeTag::T_SubLink | sys::NodeTag::T_Aggref | sys::NodeTag::T_WindowFunc) {
        r.deeper = true;
    } else {
        any_child(node, |part| lat_levels_walk(Some(part), r).map(|()| false))?;
    }
    Ok(())
}
/// The column of the level above that a placeholder without nulling joins computes.
fn plain_placeholder(node: PgRef<'_, sift_pg_sys::Node>) -> Option<PgRef<'_, sift_pg_sys::Node>> {
    let holder = node.cast::<sys::PlaceHolderVar>()?;
    let plain = holder.phnullingrels().is_empty() && holder.phlevelsup() == 1;
    holder.phexpr().filter(|expr| plain && expr.tag() == sys::NodeTag::T_Var)
}
pub fn lat_levels_query(q: PgRef<'_, sys::Query>, r: &mut CSiftAggLatLevels) -> Result<(), SiftError> {
    any_query_child(q, QueryWalk::All, |part| lat_levels_walk(Some(part), r).map(|()| false))?;
    Ok(())
}
pub fn lat_levels_of_impl(n: Expr<'_>) -> Result<CSiftAggLatLevels, SiftError> {
    let mut r = CSiftAggLatLevels::default();
    lat_levels_walk(n, &mut r)?;
    Ok(r)
}
pub fn lat_lift_columns_impl<'a>(n: Expr<'a>, map: Option<&[u32]>) -> Result<(Expr<'a>, bool), SiftError> {
    if n.is_none() {
        return Ok((None, true));
    }
    let mut ok = true;
    let res = tree_mutate(n, false, 0, |cur| {
        if let Some(var) = cur.and_then(plain_placeholder) {
            let (lifted, lok) = lat_lift_columns_impl(Some(var), map)?;
            ok &= lok;
            return Ok(MutAction::Replace(lifted));
        }
        let Some(mut var) = own_column(cur)? else {
            return Ok(MutAction::Recurse);
        };
        let lifted = map.filter(|_| var.varlevelsup == 1);
        let mapped = lifted.map(|map| map.get(var.varno as usize).copied().unwrap_or(0));
        ok &= mapped != Some(0);
        remap_var(&mut var, mapped, None, Some(0));
        Ok(MutAction::put(var))
    })?;
    Ok((res, ok))
}
/* ---- MemoBridge replacing `sift_lat_memo_pg_cb` ---- */
fn path_has_func_scan(path: PgRef<'_, sys::Path>) -> bool {
    use crate::plan::pb::read::{join_sides, subpath};
    use sys::NodeTag;
    if path.pathtype() == NodeTag::T_FunctionScan {
        return true;
    }
    if let Some((outer, inner)) = join_sides(path) {
        return outer.is_some_and(path_has_func_scan) || inner.is_some_and(path_has_func_scan);
    }
    if let Some(custom) = path.node().cast::<sys::CustomPath>() {
        return custom.custom_paths().of::<sys::Path>().any(path_has_func_scan);
    }
    let input = match path.tag() {
        NodeTag::T_GroupPath => path.node().cast::<sys::GroupPath>().and_then(|p| p.subpath()),
        NodeTag::T_BitmapHeapPath => path.node().cast::<sys::BitmapHeapPath>().and_then(|p| p.bitmapqual()),
        NodeTag::T_GatherPath | NodeTag::T_GatherMergePath => None,
        _ => subpath(path),
    };
    input.is_some_and(path_has_func_scan)
}
fn fence_deferred_keys(query: PgRef<'_, sys::Query>) -> Result<bool, SiftError> {
    let keys = query.as_ptr().cast::<PgNode>();
    let rtable = pg_fields::rtable(planner_node(&keys.cast())).as_ptr().cast::<c_void>();
    let n = list_len(planner_node(&rtable.cast())) as usize;
    if n > 18 {
        return Ok(false);
    }
    let mut base_map = [0u32; 19];
    let mut lat_map = [0u32; 19];
    let mut lat_set: *mut PgNode = ptr::null_mut();
    let mut sub_rtes = PgListRef::NIL;
    let mut sub_from = PgListRef::NIL;
    let mut lat_rtes = PgListRef::NIL;
    let mut out_from = list_append(PgListRef::NIL, unsafe { PgRef::from_raw(planner::range_ref(1)?.cast()) })?;
    for (idx, rte) in crate::plan::host::client::list_ptrs(rtable.cast()).take(n).enumerate() {
        let i = idx + 1;
        let rw = fields::rte((rte).cast());
        let is_lat = ((native_ast::rte_flags(rte.cast())? >> 19) & 1) != 0;
        if is_lat && rw[0] == RTE_FUNCTION {
            lat_set = native::change_ptr(lat_set, 2, i as u64, 0)?;
            lat_rtes = list_append(lat_rtes, unsafe { PgRef::from_raw(rte.cast()) })?;
            lat_map[i] = 1 + (lat_rtes.len() as u32);
            out_from = list_append(out_from, unsafe { PgRef::from_raw(planner::range_ref(lat_map[i])?.cast()) })?;
        } else {
            if rw[0] == RTE_CTE {
                unsafe { (*rte.cast::<sys::RangeTblEntry>()).ctelevelsup += 1 };
            }
            sub_rtes = list_append(sub_rtes, unsafe { PgRef::from_raw(rte.cast()) })?;
            base_map[i] = sub_rtes.len() as u32;
            sub_from = list_append(sub_from, unsafe { PgRef::from_raw(planner::range_ref(base_map[i])?.cast()) })?;
        }
    }
    if sub_rtes.is_empty() || lat_rtes.is_empty() {
        return Ok(false);
    }
    let kperms = fields::query((keys).cast())[2];
    let sub = make_query_impl(sub_rtes, kperms, opt_abi(sub_from.node()), 0, sift_pg_base::pg::borrow::PgListRef::NIL)?;
    let kquals = node_ptr(native_ast::quals(keys.cast()));
    let conjs = u64_ptr::<PgNode>(native_ast::implicit(kquals.cast_const())?);
    let mut sub_quals = PgListRef::NIL;
    let mut out_quals = PgListRef::NIL;
    for qual in crate::plan::host::client::list_ptrs(conjs.cast()) {
        let expr = unsafe { PgRef::from_raw(qual.cast()) };
        let vnos = native::varnos_ptr(None, opt_abi(expr))?;
        if !native::bitmap_bool(vnos, 2, lat_set)? {
            let bq = tree_mutate(expr, false, 0, |cur| {
                let Some(mut var) = own_column(cur)? else {
                    return Ok(MutAction::Recurse);
                };
                if var.varlevelsup == 0 {
                    let mapped = base_map[var.varno as usize];
                    remap_var(&mut var, Some(mapped), None, None);
                }
                Ok(MutAction::put(var))
            })?;
            sub_quals = list_append(sub_quals, bq)?;
        } else {
            out_quals = list_append(out_quals, expr)?;
        }
        bms_free(vnos)?;
    }
    let sq_node = if sub_quals.is_empty() {
        ptr::null_mut()
    } else {
        u64_ptr::<PgNode>(native_ast::explicit(sub_quals.as_ptr().cast())?)
    };
    set_join_quals(sub, unsafe { PgRef::from_raw(sq_node.cast()) })?;
    let zero_c = native::constant_ptr(u64::from(INT8OID), -1i32 as i64 as u64, 0, 8, 0, 0, 1)?;
    set_fields!(sub.as_ptr().cast(), Query, limitOffset = zero_c.cast());
    let mut sub_tl = sift_pg_base::pg::borrow::PgListRef::NIL;
    let mut mutate_outer = |node: *mut PgList| -> Result<*mut PgNode, SiftError> {
        tree_mutate(unsafe { PgRef::from_raw(node.cast()) }, false, 0, |cur| {
            let expr = cur;
            let cur = expr.as_ptr().cast::<sift_abi::PgNode>();
            if node_tag(planner_node(&cur)) != TAG_VAR {
                return Ok(MutAction::Recurse);
            }
            let vv = pg_fields::var_info(planner_node(&cur.cast()));
            let vno = (vv & 0xffff) as usize;
            let vatt = ((vv >> 16) & 0xffff) as i16;
            if ((vv >> 32) & 0xffff) == 0 && vno >= 1 && vno <= n {
                if lat_map[vno] > 0 {
                    let nv = crate::plan::pb::pg_copy_ref(expr)?;
                    native::make(
                        0,
                        nv.as_ptr(),
                        1,
                        u64::from(lat_map[vno]),
                        0,
                        0,
                        ptr::null_mut(),
                        0,
                        ptr::null_mut(),
                    )?;
                    return Ok(MutAction::Replace(nv));
                }
                if base_map[vno] > 0 {
                    let sub_vno = base_map[vno];
                    let mut found_resno: i16 = 0;
                    for cand in crate::plan::host::client::list_ptrs(sub_tl.as_ptr().cast()) {
                        let cex = pg_fields::target_expr(planner_node(&cand.cast())).as_ptr().cast::<c_void>();
                        if node_tag(planner_node(&cex.cast())) == TAG_VAR {
                            let cvv = pg_fields::var_info(planner_node(&cex.cast()));
                            if (cvv & 0xffff) as u32 == sub_vno && ((cvv >> 16) & 0xffff) as i16 == vatt {
                                found_resno =
                                    ((pg_fields::target_info(planner_node(&cand.cast())) >> 33) & 0xffff) as i16;
                                break;
                            }
                        }
                    }
                    let vt = pg_fields::var_type(planner_node(&cur.cast()));
                    let vtm = native_ast::typmod(cur.cast())?;
                    let vc = pg_fields::var_collation(planner_node(&cur.cast()));
                    if found_resno == 0 {
                        let mv = native::var_ptr(u64::from(sub_vno), i64::from(vatt) as u64, vt, vtm, vc, 0)?;
                        let nm = format!("c{}", sub_tl.len() + 1);
                        let te = add_named_target(&mut sub_tl, unsafe { PgRef::from_raw(mv.cast()) }, &nm)?;
                        found_resno = te.resno();
                    }
                    return Ok(MutAction::Replace(unsafe {
                        PgRef::from_raw(native::var_ptr(1, i64::from(found_resno) as u64, vt, vtm, vc, 0)?.cast())
                    }));
                }
            }
            Ok(MutAction::Recurse)
        })
        .map(|n| n.as_ptr().cast())
    };
    for rte in crate::plan::host::client::list_ptrs(lat_rtes.as_ptr().cast()) {
        let fns = u64_ptr::<PgNode>(fields::rte((rte).cast())[4]);
        let nfns = mutate_outer(fns.cast())?;
        set_fields!(rte, RangeTblEntry, functions = nfns.cast());
        for item in crate::plan::host::client::list_ptrs(nfns.cast()) {
            let fe = fields::range_function((item).cast())[0] as *mut PgNode;
            if node_tag(planner_node(&fe)) == TAG_FUNCEXPR
                && (field!(&fe, FuncExpr, location) as i64) <= i64::from(SIFT_DEFERRED_LOC_BASE)
            {
                set_fields!(fe, FuncExpr, location = -1);
            }
        }
    }
    let out_quals = mutate_outer(out_quals.as_ptr().cast())?;
    let ktl = pg_fields::targets(planner_node(&keys.cast())).as_ptr();
    for te in crate::plan::host::client::list_ptrs(ktl.cast()) {
        let ex = pg_fields::target_expr(planner_node(&te.cast())).as_ptr().cast::<c_void>();
        let nex = mutate_outer(ex.cast())?;
        set_fields!(te, TargetEntry, expr = nex.cast());
    }
    set_fields!(sub.as_ptr().cast(), Query, targetList = sub_tl.as_ptr().cast());
    let sub_rte = subquery_rte_impl(sub, c"sift_keys_base", false)?;
    let new_rt = native::cons_ptr(sub_rte.as_ptr().cast(), lat_rtes.as_ptr().cast())?;
    set_fields!(keys, Query, rtable = new_rt.cast(), rteperminfos = core::ptr::null_mut());
    let outer_quals =
        if out_quals.is_null() { ptr::null_mut() } else { u64_ptr::<PgNode>(native_ast::explicit(out_quals.cast())?) };
    let ojt = native::operand_ptr(19, out_from.as_ptr(), outer_quals, 0, ptr::null_mut())?;
    set_fields!(keys, Query, jointree = ojt.cast());
    Ok(true)
}
fn lists_append_relations(root: Root<'_>) -> bool {
    !root.append_rel_list().is_empty()
        || (1..root.simple_rel_array_size())
            .filter_map(|id| root.rel(id as u32).and_then(|rel| rel.subroot()))
            .any(lists_append_relations)
}
#[derive(Debug)]
pub struct IleMemoBridge(pub PgAstBridge);
impl_pg_ast_host_forward!(IleMemoBridge);
impl LateralMemoHost for IleMemoBridge {
    fn root_glob_cxt(&mut self, root: PgPtr) -> Result<(PgPtr, PgPtr), SiftError> {
        let glob = fields::planner(crate::pg::u64_const::<PgNode>(root).cast())[2];
        // SAFETY: the planner allocated its global state.
        let cxt = guard(|| unsafe { sys::GetMemoryChunkContext(node_ptr(glob).cast()) })?.expose_provenance() as u64;
        Ok((glob, cxt))
    }
    fn register_glob_cb(&mut self, glob: PgPtr, cxt: PgPtr) -> Result<(), SiftError> {
        // SAFETY: the callback reads only the address, and the context holds the global state.
        unsafe { planner::call_at_reset(planner::live(node_ptr(cxt))?, sift_rs_lat_memo_gone, node_ptr(glob).cast()) }
    }
    fn fits_one_place(&mut self, planned: PgPtr) -> Result<bool, SiftError> {
        let planned = crate::pg::node_ptr(planned);
        Ok(lists_append_relations(crate::pg::required_node::<sys::PlannerInfo>(&planned)?))
    }
    fn call_superset(&mut self, build_sup: PgPtr, sup_arg: PgPtr, have: PgPtr) -> Result<PgPtr, SiftError> {
        if build_sup == 0 {
            return Ok(0);
        }
        leaf::build_superset(build_sup, node_ptr(have), node_ptr(sup_arg))
    }
    fn copy_in_cxt(&mut self, cxt: PgPtr, q: PgPtr, attrs: PgPtr) -> Result<(PgPtr, PgPtr), SiftError> {
        // SAFETY: `cxt` is the live planner memory context from `root_glob_cxt`.
        unsafe { McxtRef::from_raw(u64_ptr(cxt)) }.switch(|| {
            let cq = crate::plan::host::pg::ast_copy(u64_ptr(q))?;
            let ca = leaf::copy_bitmap(attrs)?;
            Ok((u64_p(cq), ca))
        })
    }
    fn rtf_has_deferred_loc(&mut self, functions: PgPtr) -> Result<bool, SiftError> {
        for item in crate::plan::host::client::list_ptrs(u64_ptr::<sift_pg_sys::List>(functions).cast()) {
            let fe = fields::range_function((item).cast())[0] as *mut PgNode;
            if node_tag(planner_node(&fe)) == crate::ile::pg::TAG_FUNCEXPR
                && (field!(&fe, FuncExpr, location) as i64) <= i64::from(SIFT_DEFERRED_LOC_BASE)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn plan_keyed_once(&mut self, root: PgPtr, kq: PgPtr, entry: PgPtr) -> Result<(bool, LatKeyedPlanSnap), SiftError> {
        // SAFETY: the planner state, the new query and the entry it is named after are live.
        let planned = unsafe {
            planner::plan_subquery(
                planner::live(node_ptr(root))?,
                planner::live(node_ptr(kq))?,
                planner::entry_name(planner::live(node_ptr(entry))?)?,
            )?
        };
        let fp: *mut PgNode = planner::final_path(planned, true)?.map_or(ptr::null_mut(), |path| path.as_ptr().cast());
        let planned = u64_p(planned.as_ptr());
        let loop_p = if node_tag(planner_node(&fp)) == TAG_PROJECTION_PATH {
            node_ptr(native::path_info_raw(fp)?[1])
        } else {
            fp
        };
        if node_tag(planner_node(&loop_p)) == TAG_NEST_PATH {
            let lw = native::path_info_raw(loop_p)?;
            // SAFETY: the facts of a nested loop name its live inner path.
            let run = probe_run_cost_rs(unsafe { PgRef::from_raw(crate::pg::u64_ptr(lw[5])) })?;
            if run >= 0.0 {
                return Ok((
                    true,
                    LatKeyedPlanSnap { planned, final_path: u64_p(fp), outerjoinpath: lw[4], run_cost: run },
                ));
            }
        }
        Ok((false, LatKeyedPlanSnap::default()))
    }
    fn fence_deferred_keys_on(&mut self, kq_fenced: PgPtr) -> Result<bool, SiftError> {
        let rt = pg_fields::rtable(planner_node(&node_ptr(kq_fenced))).as_ptr().cast::<c_void>();
        if rt.is_null() {
            return Ok(false);
        }
        let krte = list_first(crate::pg::planner_list(&rt.cast())).as_ptr().cast::<sift_abi::PgNode>();
        let rw = fields::rte((krte).cast());
        if rw[0] == u64::from(RTE_SUBQUERY) {
            let sub = pg_fields::subquery(planner_node(&krte.cast())).as_ptr();
            return fence_deferred_keys(required_node(&sub)?);
        }
        Ok(false)
    }
    fn root_parent(&mut self, root: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(fields::planner(crate::pg::u64_const::<PgNode>(root).cast())[0])
    }
    fn cte_plan_id(&mut self, owner: PgPtr, rte: PgPtr) -> Result<u64, SiftError> {
        let (rte, owner) = (crate::pg::node_ptr(rte), crate::pg::node_ptr(owner));
        let read = crate::pg::required_node::<sys::RangeTblEntry>(&rte)?;
        let owner = crate::pg::required_node::<sys::PlannerInfo>(&owner)?;
        let ctes = owner.parse().into_iter().flat_map(|query| query.cte_list().of::<sys::CommonTableExpr>());
        let mut plans = ctes.zip(owner.cte_plan_ids().iter());
        let found = plans.find(|(cte, _)| PgRef::<sys::CommonTableExpr>::ctename(*cte) == read.ctename());
        Ok(found.map_or(0, |(_, id)| id as u64))
    }
    fn bms_equal(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
        native::change_bool(a, 3, b, 0)
    }
    fn bms_is_subset(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
        native::expression_bool(node_ptr(a), 7, b)
    }
    fn path_has_func_scan(&mut self, path: PgPtr) -> Result<bool, SiftError> {
        Ok(planner_node(&node_ptr(path)).is_some_and(path_has_func_scan))
    }
    fn copy_obj(&mut self, node: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(u64_p(crate::plan::host::pg::ast_copy(u64_ptr(node))?))
    }
}
pub(super) struct DimPlan<'a> {
    pub sub: Root<'a>,
    pub subpath: Option<PgRef<'a, sys::Path>>,
}
pub(super) struct KeyedPlan<'a> {
    pub planned: Root<'a>,
    pub final_path: PgRef<'a, sys::Path>,
    pub outerjoinpath: PgRef<'a, sys::Path>,
    pub run_cost: f64,
}
pub(super) fn lateral_memo_find_dim_impl<'a>(
    root: Root<'a>,
    dq: PgRef<'_, sys::Query>,
    ix_oid: u32,
    attrs: PgSet<'_>,
    unread: bool,
    ranked: bool,
    sup: &mut DimSup<'_>,
) -> Result<Option<DimPlan<'a>>, SiftError> {
    let mut h = IleMemoBridge(PgAstBridge);
    let res = lat_memo_with_reg(|reg| {
        memo_find_dim(
            sift_agg_vexpr::lateral_memo::MemoFindDimArgs {
                reg,
                root: u64_p(root.as_ptr()),
                dq: u64_p(dq.as_ptr()),
                ix_oid,
                attrs: u64_p(attrs.as_ptr()),
                unread,
                ranked,
                build_sup: u64_p(dim_sup_cb as *const ()),
                sup_arg: u64_p(ptr::from_mut(sup)),
            },
            &mut h,
        )
    })?;
    let Some((ok, snap)) = res else { return Ok(None) };
    // SAFETY: this global's reset callback evicts its subplans before their context is freed.
    unsafe {
        Ok(Some(DimPlan {
            sub: planner::live(node_ptr(snap.sub))?,
            subpath: if ok { Some(planner::live(node_ptr(snap.subpath))?) } else { None },
        }))
    }
}
pub(super) fn lateral_memo_put_dim_impl<'a>(
    root: Root<'a>,
    dq: PgRef<'_, sys::Query>,
    ix_oid: u32,
    attrs: PgSet<'_>,
    unread: bool,
    ranked: bool,
    plan: &DimPlan<'a>,
) -> Result<(), SiftError> {
    let mut h = IleMemoBridge(PgAstBridge);
    let snap = sift_agg_vexpr::lateral_memo::LatDimPlanSnap {
        sub: u64_p(plan.sub.as_ptr()),
        subpath: plan.subpath.map_or(0, |p| u64_p(p.as_ptr())),
    };
    lat_memo_with_reg(|reg| {
        memo_put_dim(
            sift_agg_vexpr::lateral_memo::MemoPutDimArgs {
                reg,
                root: u64_p(root.as_ptr()),
                dq: u64_p(dq.as_ptr()),
                ix_oid,
                attrs: u64_p(attrs.as_ptr()),
                unread,
                ranked,
                ok: plan.subpath.is_some(),
                plan: snap,
            },
            &mut h,
        )
    })
}
pub(super) fn lateral_memo_plan_keyed_impl<'a>(
    root: Root<'a>,
    kq: PgRef<'_, sys::Query>,
    attrs: PgSet<'_>,
    entry: PgRef<'_, sys::RangeTblEntry>,
    sup: &mut KeyedSup<'_>,
) -> Result<Option<KeyedPlan<'a>>, SiftError> {
    let mut h = IleMemoBridge(PgAstBridge);
    let (ok, p) = lat_memo_with_reg(|reg| {
        memo_plan_keyed(
            sift_agg_vexpr::lateral_memo::MemoPlanKeyedArgs {
                reg,
                root: u64_p(root.as_ptr()),
                kq: u64_p(kq.as_ptr()),
                keys: u64_p(sup.keys.as_ptr()),
                attrs: u64_p(attrs.as_ptr()),
                entry: u64_p(entry.as_ptr()),
                build_sup: u64_p(keyed_sup_cb as *const ()),
                sup_arg: u64_p(ptr::from_mut(sup)),
            },
            &mut h,
        )
    })?;
    if !ok {
        return Ok(None);
    }
    // SAFETY: a successful entry holds the final path and its nested loop's outer path in this planner.
    unsafe {
        Ok(Some(KeyedPlan {
            planned: planner::live(node_ptr(p.planned))?,
            final_path: planner::live(node_ptr(p.final_path))?,
            outerjoinpath: planner::live(node_ptr(p.outerjoinpath))?,
            run_cost: p.run_cost,
        }))
    }
}
/* ---- 2. exists_rel (`sift_agg_exists_plain_rel_dim`) ---- */
use crate::pg::opt_abi;
use crate::pg::planner_node;
use crate::pg::required_node;
use crate::plan::fields::field;
use crate::plan::fields::set_fields;
