use super::key_rels::Root;
use super::lat_keys::subquery_rte_impl;
use super::lat_plan::{DimSup, KeyedSup, dim_sup_cb, keyed_sup_cb};
use super::native;
use crate::abi::consts::{RTE_CTE, RTE_FUNCTION, RTE_SUBQUERY};
use crate::hooks::{pg_children_iter, pg_fields};
use crate::ile::leaf;
use crate::ile::pg::{
    MutAction, TAG_AGGREF, TAG_CUSTOM_PATH, TAG_FUNCEXPR, TAG_NEST_PATH, TAG_PLACEHOLDER_VAR, TAG_PROJECTION_PATH,
    TAG_SUBLINK, TAG_VAR, TAG_WINFUNC, add_named_target, copy_object, list_append, list_first, list_len, node_tag,
    raise_cte_level, remap_var, set_join_quals, tree_mutate, u64_ptr,
};
use crate::plan::bridge::ast::{PgAstBridge, impl_pg_ast_host_forward};
use crate::plan::bridge::ast_helpers::make_query_impl;
use crate::plan::dim::lateral_memo::{lat_memo_with_reg, sift_rs_lat_memo_gone};
use crate::plan::host::client::{fd_get, fd_set, fd_set_ptr};
use crate::plan::host::fields::{
    FD_FUNCEXPR_LOCATION, FD_QUERY_JOINTREE, FD_QUERY_LIMITOFFSET, FD_QUERY_RTABLE, FD_QUERY_RTEPERMINFOS,
    FD_QUERY_TARGETLIST, FD_RANGETBLENTRY_FUNCTIONS, FD_TARGETENTRY_EXPR,
};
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
use sift_pg_base::pg::borrow::{PgRef, PgSet};
use sift_pg_base::pg::{McxtOps, McxtRef, guard, planner};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg as sys;
const LAT_MEMO_TAG_HASH_PATH: i32 = 74;
const LAT_MEMO_TAG_MERGE_PATH: i32 = 75;
/// C-ABI mirror of `SiftAggLatLevels` (`src/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggLatLevels {
    pub local: bool,
    pub up1: bool,
    pub up2: bool,
    pub deeper: bool,
}
pub fn lat_levels_walk(n: *mut PgNode, r: &mut CSiftAggLatLevels) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n) {
        TAG_VAR => {
            let up = ((pg_fields::var_info(n.cast()) >> 32) & 0xffff) as u32;
            r.local |= up == 0;
            r.up1 |= up == 1;
            r.up2 |= up == 2;
            r.deeper |= up > 2;
            return Ok(());
        }
        TAG_PLACEHOLDER_VAR => {
            let pw = native::make_raw(1, n, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
            if pw[0] != 0 && pw[1] == 1 && node_tag(u64_ptr(pw[2])) == TAG_VAR {
                return lat_levels_walk(u64_ptr(pw[2]), r);
            }
            r.deeper = true;
            return Ok(());
        }
        TAG_SUBLINK | TAG_AGGREF | TAG_WINFUNC => {
            r.deeper = true;
            return Ok(());
        }
        _ => {}
    }
    for ch in pg_children_iter(n as usize as u64, 0, 0, false)? {
        lat_levels_walk(u64_ptr(ch), r)?;
    }
    Ok(())
}
pub fn lat_levels_query(q: *mut PgNode, r: &mut CSiftAggLatLevels) -> Result<(), SiftError> {
    for ch in pg_children_iter(u64_p(q), 1, 0, false)? {
        lat_levels_walk(u64_ptr(ch), r)?;
    }
    Ok(())
}
pub fn lat_levels_of_impl(n: *mut PgNode) -> Result<CSiftAggLatLevels, SiftError> {
    let mut r = CSiftAggLatLevels::default();
    lat_levels_walk(n, &mut r)?;
    Ok(r)
}
pub fn lat_lift_columns_impl(n: *mut PgNode, map: Option<&[u32]>) -> Result<(*mut PgNode, bool), SiftError> {
    if n.is_null() {
        return Ok((ptr::null_mut(), true));
    }
    let mut ok = true;
    let res = tree_mutate(n, false, 0, |cur| {
        if node_tag(cur) == TAG_PLACEHOLDER_VAR {
            let pw = native::make_raw(1, cur, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
            if pw[0] != 0 && pw[1] == 1 && node_tag(u64_ptr(pw[2])) == TAG_VAR {
                let (lifted, lok) = lat_lift_columns_impl(u64_ptr(pw[2]), map)?;
                ok &= lok;
                return Ok(MutAction::replace(lifted));
            }
        }
        if node_tag(cur) != TAG_VAR {
            return Ok(MutAction::Recurse);
        }
        let v = copy_object(cur)?;
        let vv = pg_fields::var_info(v.cast());
        let vno = (vv & 0xffff) as usize;
        let lup = ((vv >> 32) & 0xffff) as u32;
        if let Some(map) = map.filter(|_| lup == 1) {
            let mapped = map.get(vno).copied().unwrap_or(0);
            ok &= mapped != 0;
            remap_var(v, Some(u64::from(mapped)), None, Some(0));
        } else {
            remap_var(v, None, None, Some(0));
        }
        Ok(MutAction::replace(v))
    })?;
    Ok((res, ok))
}
/* ---- MemoBridge replacing `sift_lat_memo_pg_cb` ---- */
fn path_has_func_scan(p: *const PgNode) -> Result<bool, SiftError> {
    if p.is_null() {
        return Ok(false);
    }
    let pw = native::path_info_raw(p as *mut _)?;
    if (pw[0] & 1) != 0 {
        return Ok(true);
    }
    match node_tag(p) {
        TAG_NEST_PATH | LAT_MEMO_TAG_HASH_PATH | LAT_MEMO_TAG_MERGE_PATH => {
            Ok(path_has_func_scan(u64_ptr(pw[4]))? || path_has_func_scan(u64_ptr(pw[5]))?)
        }
        TAG_CUSTOM_PATH => {
            let cps = u64_ptr::<c_void>(pw[4]);
            for item in crate::plan::host::client::list_ptrs(cps.cast()) {
                if path_has_func_scan(item)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => {
            if pw[1] != 0 {
                path_has_func_scan(u64_ptr(pw[1]))
            } else {
                Ok(false)
            }
        }
    }
}
fn fence_deferred_keys(keys: *mut PgNode) -> Result<bool, SiftError> {
    let rtable = pg_fields::rtable(keys.cast()).cast::<c_void>();
    let n = list_len(rtable.cast_const().cast()) as usize;
    if n > 18 {
        return Ok(false);
    }
    let mut base_map = [0u32; 19];
    let mut lat_map = [0u32; 19];
    let mut lat_set: *mut PgNode = ptr::null_mut();
    let mut sub_rtes: *mut PgList = ptr::null_mut();
    let mut sub_from: *mut PgList = ptr::null_mut();
    let mut lat_rtes: *mut PgList = ptr::null_mut();
    let mut out_from = list_append(ptr::null_mut(), planner::range_ref(1)?.cast())?;
    for (idx, rte) in crate::plan::host::client::list_ptrs(rtable.cast()).take(n).enumerate() {
        let i = idx + 1;
        let rw = fields::rte((rte).cast());
        let is_lat = ((native_ast::rte_flags(rte.cast())? >> 19) & 1) != 0;
        if is_lat && rw[0] == RTE_FUNCTION {
            lat_set = native::change_ptr(lat_set, 2, i as u64, 0)?;
            lat_rtes = list_append(lat_rtes, rte)?;
            lat_map[i] = 1 + (list_len(lat_rtes.cast()) as u32);
            out_from = list_append(out_from, planner::range_ref(lat_map[i])?.cast())?;
        } else {
            if rw[0] == RTE_CTE {
                raise_cte_level(rte, 1);
            }
            sub_rtes = list_append(sub_rtes, rte)?;
            base_map[i] = list_len(sub_rtes.cast()) as u32;
            sub_from = list_append(sub_from, planner::range_ref(base_map[i])?.cast())?;
        }
    }
    if sub_rtes.is_null() || lat_rtes.is_null() {
        return Ok(false);
    }
    let kperms = fields::query((keys).cast())[2];
    let sub = make_query_impl(sub_rtes.cast(), kperms, sub_from.cast(), 0, ptr::null_mut())?;
    let kquals = crate::pg::node_ptr(native_ast::quals(keys.cast()));
    let conjs = u64_ptr::<PgNode>(native_ast::implicit(kquals.cast_const())?);
    let mut sub_quals: *mut PgList = ptr::null_mut();
    let mut out_quals: *mut PgList = ptr::null_mut();
    for qual in crate::plan::host::client::list_ptrs(conjs.cast()) {
        let vnos = native::varnos_ptr(None, unsafe { PgRef::from_raw(qual as *mut _) })?;
        if !native::bitmap_bool(vnos, 2, lat_set)? {
            let bq = tree_mutate(qual, false, 0, |cur| {
                if node_tag(cur) == TAG_VAR {
                    let v = copy_object(cur)?;
                    let vv = pg_fields::var_info(v.cast());
                    if ((vv >> 32) & 0xffff) == 0 {
                        let mapped = base_map[(vv & 0xffff) as usize];
                        remap_var(v, Some(u64::from(mapped)), None, None);
                    }
                    return Ok(MutAction::replace(v));
                }
                Ok(MutAction::Recurse)
            })?;
            sub_quals = list_append(sub_quals, bq)?;
        } else {
            out_quals = list_append(out_quals, qual)?;
        }
        bms_free(vnos)?;
    }
    let sq_node =
        if sub_quals.is_null() { ptr::null_mut() } else { u64_ptr::<PgNode>(native_ast::explicit(sub_quals.cast())?) };
    set_join_quals(sub, sq_node.cast());
    let zero_c = native::constant_ptr(u64::from(INT8OID), -1i32 as i64 as u64, 0, 8, 0, 0, 1)?;
    fd_set_ptr(sub, FD_QUERY_LIMITOFFSET, zero_c);
    let mut sub_tl: *mut PgNode = ptr::null_mut();
    let mut mutate_outer = |node: *mut PgList| -> Result<*mut PgNode, SiftError> {
        tree_mutate(node.cast(), false, 0, |cur| {
            if node_tag(cur) != TAG_VAR {
                return Ok(MutAction::Recurse);
            }
            let vv = pg_fields::var_info(cur.cast());
            let vno = (vv & 0xffff) as usize;
            let vatt = ((vv >> 16) & 0xffff) as i16;
            if ((vv >> 32) & 0xffff) == 0 && vno >= 1 && vno <= n {
                if lat_map[vno] > 0 {
                    let nv = copy_object(cur)?;
                    native::make(0, nv, 1, u64::from(lat_map[vno]), 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
                    return Ok(MutAction::replace(nv));
                }
                if base_map[vno] > 0 {
                    let sub_vno = base_map[vno];
                    let mut found_resno: i16 = 0;
                    for cand in crate::plan::host::client::list_ptrs(sub_tl.cast()) {
                        let cex = pg_fields::target_expr(cand.cast()).cast::<c_void>();
                        if node_tag(cex.cast_const().cast()) == TAG_VAR {
                            let cvv = pg_fields::var_info(cex.cast());
                            if (cvv & 0xffff) as u32 == sub_vno && ((cvv >> 16) & 0xffff) as i16 == vatt {
                                found_resno = ((pg_fields::target_info(cand.cast()) >> 33) & 0xffff) as i16;
                                break;
                            }
                        }
                    }
                    let vt = pg_fields::var_type(cur.cast());
                    let vtm = native_ast::typmod(cur.cast())?;
                    let vc = pg_fields::var_collation(cur.cast());
                    if found_resno == 0 {
                        let mv = native::var_ptr(u64::from(sub_vno), i64::from(vatt) as u64, vt, vtm, vc, 0)?;
                        let nm = format!("c{}", list_len(sub_tl.cast()) + 1);
                        let te = add_named_target(&mut sub_tl, mv, &nm)?;
                        found_resno = ((pg_fields::target_info(te.cast()) >> 33) & 0xffff) as i16;
                    }
                    return Ok(MutAction::replace(native::var_ptr(1, i64::from(found_resno) as u64, vt, vtm, vc, 0)?));
                }
            }
            Ok(MutAction::Recurse)
        })
    };
    for rte in crate::plan::host::client::list_ptrs(lat_rtes.cast()) {
        let fns = u64_ptr::<PgNode>(fields::rte((rte).cast())[4]);
        let nfns = mutate_outer(fns.cast())?;
        fd_set_ptr(rte, FD_RANGETBLENTRY_FUNCTIONS, nfns);
        for item in crate::plan::host::client::list_ptrs(nfns.cast()) {
            let fe = fields::range_function((item).cast())[0] as *mut PgNode;
            if node_tag(fe) == TAG_FUNCEXPR
                && (fd_get(fe, FD_FUNCEXPR_LOCATION) as i64) <= i64::from(SIFT_DEFERRED_LOC_BASE)
            {
                fd_set(fe, FD_FUNCEXPR_LOCATION, u64::MAX);
            }
        }
    }
    out_quals = mutate_outer(out_quals)?.cast();
    let ktl = pg_fields::targets(keys.cast());
    for te in crate::plan::host::client::list_ptrs(ktl.cast()) {
        let ex = pg_fields::target_expr(te.cast()).cast::<c_void>();
        let nex = mutate_outer(ex.cast())?;
        fd_set_ptr(te, FD_TARGETENTRY_EXPR, nex);
    }
    fd_set_ptr(sub, FD_QUERY_TARGETLIST, sub_tl.cast::<c_void>());
    let sub_rte = subquery_rte_impl(unsafe { planner::live(sub)? }, c"sift_keys_base", false)?;
    let new_rt = native::cons_ptr(sub_rte as *mut _, lat_rtes as *mut _)?;
    fd_set_ptr(keys, FD_QUERY_RTABLE, new_rt);
    fd_set_ptr(keys, FD_QUERY_RTEPERMINFOS, ptr::null_mut::<PgNode>());
    let ojt = outer_join_tree(out_from, out_quals)?;
    fd_set_ptr(keys, FD_QUERY_JOINTREE, ojt);
    Ok(true)
}
#[derive(Debug)]
pub struct IleMemoBridge(pub PgAstBridge);
impl_pg_ast_host_forward!(IleMemoBridge);
impl LateralMemoHost for IleMemoBridge {
    fn root_glob_cxt(&mut self, root: PgPtr) -> Result<(PgPtr, PgPtr), SiftError> {
        let glob = fields::planner(crate::pg::u64_const::<PgNode>(root).cast())[2];
        // SAFETY: the planner allocated its global state.
        let cxt = guard(|| unsafe { sys::GetMemoryChunkContext(crate::pg::node_ptr(glob).cast()) })?.expose_provenance()
            as u64;
        Ok((glob, cxt))
    }
    fn register_glob_cb(&mut self, glob: PgPtr, cxt: PgPtr) -> Result<(), SiftError> {
        // SAFETY: the callback reads only the address, and the context holds the global state.
        unsafe {
            planner::call_at_reset(
                planner::live(crate::pg::node_ptr(cxt))?,
                sift_rs_lat_memo_gone,
                crate::pg::node_ptr(glob).cast(),
            )
        }
    }
    fn call_superset(&mut self, build_sup: PgPtr, sup_arg: PgPtr, have: PgPtr) -> Result<PgPtr, SiftError> {
        if build_sup == 0 {
            return Ok(0);
        }
        leaf::build_superset(build_sup, crate::pg::node_ptr(have), crate::pg::node_ptr(sup_arg))
    }
    fn copy_in_cxt(&mut self, cxt: PgPtr, q: PgPtr, attrs: PgPtr) -> Result<(PgPtr, PgPtr), SiftError> {
        // SAFETY: `cxt` is the live planner memory context from `root_glob_cxt`.
        unsafe { McxtRef::from_raw(u64_ptr(cxt)) }.switch(|| {
            let cq = copy_object(u64_ptr(q))?;
            let ca = leaf::copy_bitmap(attrs)?;
            Ok((u64_p(cq), ca))
        })
    }
    fn rtf_has_deferred_loc(&mut self, functions: PgPtr) -> Result<bool, SiftError> {
        for item in crate::plan::host::client::list_ptrs(u64_ptr::<sift_pg_sys::List>(functions).cast()) {
            let fe = fields::range_function((item).cast())[0] as *mut PgNode;
            if node_tag(fe) == crate::ile::pg::TAG_FUNCEXPR
                && (fd_get(fe, FD_FUNCEXPR_LOCATION) as i64) <= i64::from(SIFT_DEFERRED_LOC_BASE)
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
                planner::live(crate::pg::node_ptr(root))?,
                planner::live(crate::pg::node_ptr(kq))?,
                planner::entry_name(planner::live(crate::pg::node_ptr(entry))?)?,
            )?
        };
        let fp: *mut PgNode = planner::final_path(planned, true)?.map_or(ptr::null_mut(), |path| path.as_ptr().cast());
        let planned = u64_p(planned.as_ptr());
        let loop_p =
            if node_tag(fp) == TAG_PROJECTION_PATH { crate::pg::node_ptr(native::path_info_raw(fp)?[1]) } else { fp };
        if node_tag(loop_p) == TAG_NEST_PATH {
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
        let rt = pg_fields::rtable(kq_fenced as *const _).cast::<c_void>();
        if rt.is_null() {
            return Ok(false);
        }
        let krte = list_first(rt.cast_const().cast());
        let rw = fields::rte((krte).cast());
        if rw[0] == u64::from(RTE_SUBQUERY) {
            let sub = pg_fields::subquery(krte.cast());
            return fence_deferred_keys(sub);
        }
        Ok(false)
    }
    fn root_parent(&mut self, root: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(fields::planner(crate::pg::u64_const::<PgNode>(root).cast())[0])
    }
    fn bms_equal(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
        native::change_bool(a, 3, b, 0)
    }
    fn bms_is_subset(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
        native::expression_bool(crate::pg::node_ptr(a), 7, b)
    }
    fn path_has_func_scan(&mut self, path: PgPtr) -> Result<bool, SiftError> {
        path_has_func_scan(u64_ptr(path))
    }
    fn copy_obj(&mut self, node: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(u64_p(copy_object(u64_ptr(node))?))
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
            sub: planner::live(crate::pg::node_ptr(snap.sub))?,
            subpath: if ok { Some(planner::live(crate::pg::node_ptr(snap.subpath))?) } else { None },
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
            planned: planner::live(crate::pg::node_ptr(p.planned))?,
            final_path: planner::live(crate::pg::node_ptr(p.final_path))?,
            outerjoinpath: planner::live(crate::pg::node_ptr(p.outerjoinpath))?,
            run_cost: p.run_cost,
        }))
    }
}
/* ---- 2. exists_rel (`sift_agg_exists_plain_rel_dim`) ---- */
fn outer_join_tree(out_from: *mut PgList, out_quals: *mut PgList) -> Result<*mut PgNode, SiftError> {
    let oq_node =
        if out_quals.is_null() { ptr::null_mut() } else { u64_ptr::<PgNode>(native_ast::explicit(out_quals.cast())?) };
    native::operand_ptr(19, out_from, oq_node, 0, ptr::null_mut())
}
