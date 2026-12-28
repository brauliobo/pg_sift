use super::lat_keys::subquery_rte_impl;
use super::native;
use crate::abi::consts::RTE_SUBQUERY;
use crate::hooks::pg_children_iter;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    MutAction, TAG_AGGREF, TAG_CUSTOM_PATH, TAG_FUNCEXPR, TAG_NEST_PATH, TAG_PLACEHOLDER_VAR,
    TAG_PROJECTION_PATH, TAG_SUBLINK, TAG_VAR, TAG_WINFUNC, copy_object, list_append, list_len,
    list_nth, mcxt_switch, node_tag, tree_mutate, u64_ptr,
};
use crate::ile::pg::{raise_cte_level, remap_var, set_join_quals};
use crate::plan::bridge::ast::{PgAstBridge, impl_pg_ast_host_forward};
use crate::plan::dim::lateral_memo::{
    CLatDimPlan, CLatKeyedPlan, lat_memo_with_reg, sift_rs_lat_memo_gone,
};
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::{fd_get, fd_set};
use crate::plan::host::fields::{
    FD_FUNCEXPR_LOCATION, FD_QUERY_JOINTREE, FD_QUERY_LIMITOFFSET, FD_QUERY_RTABLE,
    FD_QUERY_RTEPERMINFOS, FD_QUERY_TARGETLIST, FD_RANGETBLENTRY_FUNCTIONS, FD_TARGETENTRY_EXPR,
};
use crate::plan::host::pg::bms_free;
use crate::plan::join::pg::u64_p;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::INT8OID;
use sift_agg_vexpr::ast::PgPtr;
use sift_agg_vexpr::lateral_memo::{
    LatKeyedPlanSnap, LateralMemoHost, SIFT_DEFERRED_LOC_BASE, memo_find_dim, memo_plan_keyed,
    memo_put_dim,
};
use sift_host::SiftError;
use sift_pg_agg_exec::shared::fields;
use sift_pg_core::sys::crt::host_cb as native_ast;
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
pub fn lat_levels_walk(
    n: *mut sift_abi::PgNode,
    r: &mut CSiftAggLatLevels,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n)? {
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
            if pw[0] != 0 && pw[1] == 1 && node_tag(u64_ptr(pw[2]))? == TAG_VAR {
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
pub fn lat_levels_query(
    q: *mut sift_abi::PgNode,
    r: &mut CSiftAggLatLevels,
) -> Result<(), SiftError> {
    for ch in pg_children_iter(u64_p(q), 1, 0, false)? {
        lat_levels_walk(u64_ptr(ch), r)?;
    }
    Ok(())
}
pub fn lat_levels_of_impl(n: *mut sift_abi::PgNode) -> Result<CSiftAggLatLevels, SiftError> {
    let mut r = CSiftAggLatLevels::default();
    lat_levels_walk(n, &mut r)?;
    Ok(r)
}
pub fn lat_lift_columns_impl(
    n: *mut sift_abi::PgNode,
    map: *const u32,
) -> Result<(*mut sift_abi::PgNode, bool), SiftError> {
    if n.is_null() {
        return Ok((ptr::null_mut(), true));
    }
    let mut ok = true;
    let res = tree_mutate(n, false, 0, |cur| {
        if node_tag(cur)? == TAG_PLACEHOLDER_VAR {
            let pw = native::make_raw(1, cur, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
            if pw[0] != 0 && pw[1] == 1 && node_tag(u64_ptr(pw[2]))? == TAG_VAR {
                let (lifted, lok) = lat_lift_columns_impl(u64_ptr(pw[2]), map)?;
                ok &= lok;
                return Ok(MutAction::Replace(lifted));
            }
        }
        if node_tag(cur)? != TAG_VAR {
            return Ok(MutAction::Recurse);
        }
        let v = copy_object(cur)?;
        let vv = pg_fields::var_info(v.cast());
        let vno = (vv & 0xffff) as usize;
        let lup = ((vv >> 32) & 0xffff) as u32;
        if !map.is_null() && lup == 1 {
            let mapped = unsafe { *map.add(vno) };
            ok &= mapped != 0;
            remap_var(v, Some(u64::from(mapped)), None, Some(0));
        } else {
            remap_var(v, None, None, Some(0));
        }
        Ok(MutAction::Replace(v))
    })?;
    Ok((res, ok))
}
/* ---- MemoBridge replacing `sift_lat_memo_pg_cb` ---- */
fn path_has_func_scan(p: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if p.is_null() {
        return Ok(false);
    }
    let pw = native::path_info_raw(p as *mut _)?;
    if (pw[0] & 1) != 0 {
        return Ok(true);
    }
    match node_tag(p)? {
        TAG_NEST_PATH | LAT_MEMO_TAG_HASH_PATH | LAT_MEMO_TAG_MERGE_PATH => {
            Ok(path_has_func_scan(u64_ptr(pw[4]))? || path_has_func_scan(u64_ptr(pw[5]))?)
        }
        TAG_CUSTOM_PATH => {
            let cps = u64_ptr::<c_void>(pw[4]);
            for i in 0..list_len(cps.cast_const().cast())? {
                if path_has_func_scan(list_nth(cps.cast_const().cast(), i)?)? {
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
fn fence_deferred_keys(keys: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let rtable = pg_fields::rtable(keys.cast()).cast::<c_void>();
    let n = list_len(rtable.cast_const().cast())? as usize;
    if n > 18 {
        return Ok(false);
    }
    let mut base_map = [0u32; 19];
    let mut lat_map = [0u32; 19];
    let mut lat_set: *mut sift_abi::PgNode = ptr::null_mut();
    let mut sub_rtes: *mut PgList = ptr::null_mut();
    let mut sub_from: *mut PgList = ptr::null_mut();
    let mut lat_rtes: *mut PgList = ptr::null_mut();
    let mut out_from = list_append(ptr::null_mut(), native::upper_ptr(16, 1, 0, 0, 0, 0, 0, 0)?)?;
    for idx in 0..n {
        let i = idx + 1;
        let rte = list_nth(rtable.cast_const().cast(), idx as i32)?;
        let rw = fields::rte((rte).cast());
        let is_lat = ((native_ast::rte_flags(rte.cast())? >> 19) & 1) != 0;
        if is_lat && rw[0] == RTE_FUNCTION {
            lat_set = native::change_ptr(lat_set, 2, i as u64, 0)?;
            lat_rtes = list_append(lat_rtes, rte)?;
            lat_map[i] = 1 + (list_len(lat_rtes.cast())? as u32);
            out_from = list_append(
                out_from,
                native::upper_ptr(16, u64::from(lat_map[i]), 0, 0, 0, 0, 0, 0)?,
            )?;
        } else {
            if rw[0] == RTE_CTE {
                raise_cte_level(rte, 1);
            }
            sub_rtes = list_append(sub_rtes, rte)?;
            base_map[i] = list_len(sub_rtes.cast())? as u32;
            sub_from = list_append(
                sub_from,
                native::upper_ptr(16, u64::from(base_map[i]), 0, 0, 0, 0, 0, 0)?,
            )?;
        }
    }
    if sub_rtes.is_null() || lat_rtes.is_null() {
        return Ok(false);
    }
    let kperms = fields::query((keys).cast())[2];
    let sub = native::upper_ptr(14, sub_rtes, kperms, sub_from, 0, 0, 0, 0)?;
    let kquals = native_ast::quals(keys.cast()) as usize as *mut sift_abi::PgNode;
    let conjs = u64_ptr::<c_void>(native_ast::implicit(kquals.cast_const())?);
    let mut sub_quals: *mut PgList = ptr::null_mut();
    let mut out_quals: *mut PgList = ptr::null_mut();
    for i in 0..list_len(conjs.cast_const().cast())? {
        let qual = list_nth(conjs.cast_const().cast(), i)?;
        let vnos = native::varnos_ptr(ptr::null_mut(), qual as *mut _)?;
        if !native::bitmap_bool(vnos, 2, lat_set)? {
            let bq = tree_mutate(qual, false, 0, |cur| {
                if node_tag(cur)? == TAG_VAR {
                    let v = copy_object(cur)?;
                    let vv = pg_fields::var_info(v.cast());
                    if ((vv >> 32) & 0xffff) == 0 {
                        let mapped = base_map[(vv & 0xffff) as usize];
                        remap_var(v, Some(u64::from(mapped)), None, None);
                    }
                    return Ok(MutAction::Replace(v));
                }
                Ok(MutAction::Recurse)
            })?;
            sub_quals = list_append(sub_quals, bq)?;
        } else {
            out_quals = list_append(out_quals, qual)?;
        }
        bms_free(vnos)?;
    }
    let sq_node = if sub_quals.is_null() {
        ptr::null_mut()
    } else {
        u64_ptr::<c_void>(native_ast::explicit(sub_quals.cast())?)
    };
    set_join_quals(sub, sq_node.cast());
    let zero_c = native::constant_ptr(u64::from(INT8OID), -1i32 as i64 as u64, 0, 8, 0, 0, 1)?;
    fd_set_ptr(sub, FD_QUERY_LIMITOFFSET, zero_c);
    let mut sub_tl: *mut PgList = ptr::null_mut();
    let mut mutate_outer = |node: *mut PgList| -> Result<*mut sift_abi::PgNode, SiftError> {
        tree_mutate(node.cast(), false, 0, |cur| {
            if node_tag(cur)? != TAG_VAR {
                return Ok(MutAction::Recurse);
            }
            let vv = pg_fields::var_info(cur.cast());
            let vno = (vv & 0xffff) as usize;
            let vatt = ((vv >> 16) & 0xffff) as i16;
            if ((vv >> 32) & 0xffff) == 0 && vno >= 1 && vno <= n {
                if lat_map[vno] > 0 {
                    let nv = copy_object(cur)?;
                    native::make(
                        0,
                        nv,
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
                    for j in 0..list_len(sub_tl.cast())? {
                        let cand = list_nth(sub_tl.cast(), j)?;
                        let cex = pg_fields::target_expr(cand.cast()).cast::<c_void>();
                        if node_tag(cex.cast_const().cast())? == TAG_VAR {
                            let cvv = pg_fields::var_info(cex.cast());
                            if (cvv & 0xffff) as u32 == sub_vno
                                && ((cvv >> 16) & 0xffff) as i16 == vatt
                            {
                                found_resno =
                                    ((pg_fields::target_info(cand.cast()) >> 33) & 0xffff) as i16;
                                break;
                            }
                        }
                    }
                    let vt = pg_fields::var_type(cur.cast());
                    let vtm = native_ast::typmod(cur.cast())?;
                    let vc = pg_fields::var_collation(cur.cast());
                    if found_resno == 0 {
                        let mv = native::var_ptr(
                            u64::from(sub_vno),
                            i64::from(vatt) as u64,
                            vt,
                            vtm,
                            vc,
                            0,
                        )?;
                        let nm = format!("c{}\0", list_len(sub_tl.cast())? + 1);
                        let te = leaf::append_named_target(
                            (&raw mut sub_tl).cast::<c_void>().cast(),
                            mv,
                            &nm,
                        )?;
                        found_resno = ((pg_fields::target_info(te.cast()) >> 33) & 0xffff) as i16;
                    }
                    return Ok(MutAction::Replace(native::var_ptr(
                        1,
                        i64::from(found_resno) as u64,
                        vt,
                        vtm,
                        vc,
                        0,
                    )?));
                }
            }
            Ok(MutAction::Recurse)
        })
    };
    for i in 0..list_len(lat_rtes.cast())? {
        let rte = list_nth(lat_rtes.cast(), i)?;
        let fns = u64_ptr::<c_void>(fields::rte((rte).cast())[4]);
        let nfns = mutate_outer(fns.cast())?;
        fd_set_ptr(rte, FD_RANGETBLENTRY_FUNCTIONS, nfns);
        for j in 0..list_len(nfns)? {
            let fe =
                fields::range_function((list_nth(nfns, j)?).cast())[0] as *mut sift_abi::PgNode;
            if node_tag(fe)? == TAG_FUNCEXPR
                && (fd_get(fe, FD_FUNCEXPR_LOCATION) as i64) <= i64::from(SIFT_DEFERRED_LOC_BASE)
            {
                fd_set(fe, FD_FUNCEXPR_LOCATION, u64::MAX);
            }
        }
    }
    out_quals = mutate_outer(out_quals)?.cast();
    let ktl = pg_fields::targets(keys.cast());
    for i in 0..list_len(ktl)? {
        let te = list_nth(ktl, i)?;
        let ex = pg_fields::target_expr(te.cast()).cast::<c_void>();
        let nex = mutate_outer(ex.cast())?;
        fd_set_ptr(te, FD_TARGETENTRY_EXPR, nex);
    }
    fd_set_ptr(sub, FD_QUERY_TARGETLIST, sub_tl.cast::<c_void>());
    let sub_rte = subquery_rte_impl(sub, c"sift_keys_base".as_ptr(), false)?;
    let new_rt = native::cons_ptr(sub_rte as *mut _, lat_rtes as *mut _)?;
    fd_set_ptr(keys, FD_QUERY_RTABLE, new_rt);
    fd_set_ptr(
        keys,
        FD_QUERY_RTEPERMINFOS,
        ptr::null_mut::<sift_abi::PgNode>(),
    );
    let ojt = outer_join_tree(out_from, out_quals)?;
    fd_set_ptr(keys, FD_QUERY_JOINTREE, ojt);
    Ok(true)
}
#[derive(Debug)]
pub struct IleMemoBridge(pub PgAstBridge);
impl_pg_ast_host_forward!(IleMemoBridge);
impl LateralMemoHost for IleMemoBridge {
    fn root_glob_cxt(&mut self, root: PgPtr) -> Result<(PgPtr, PgPtr), SiftError> {
        let glob = fields::planner((root as usize as *const sift_abi::PgNode).cast())[2];
        let cxt = leaf::chunk_context(glob)?;
        Ok((glob, cxt))
    }
    fn register_glob_cb(&mut self, glob: PgPtr, cxt: PgPtr) -> Result<(), SiftError> {
        native::upper(
            3,
            cxt,
            (sift_rs_lat_memo_gone as *const ())
                .cast_mut()
                .cast::<c_void>(),
            glob,
            0,
            0,
            0,
            0,
        )?;
        Ok(())
    }
    fn root_parent(&mut self, root: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(fields::planner((root as usize as *const sift_abi::PgNode).cast())[0])
    }
    fn bms_equal(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
        native::change_bool(a, 3, b, 0)
    }
    fn bms_is_subset(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
        native::expression_bool(a as usize as *mut sift_abi::PgNode, 7, b)
    }
    fn call_superset(
        &mut self,
        build_sup: PgPtr,
        sup_arg: PgPtr,
        have: PgPtr,
    ) -> Result<PgPtr, SiftError> {
        if build_sup == 0 {
            return Ok(0);
        }
        leaf::build_superset(
            build_sup,
            have as usize as *mut sift_abi::PgNode,
            sup_arg as usize as *mut sift_abi::PgNode,
        )
    }
    fn copy_in_cxt(
        &mut self,
        cxt: PgPtr,
        q: PgPtr,
        attrs: PgPtr,
    ) -> Result<(PgPtr, PgPtr), SiftError> {
        let old = mcxt_switch(u64_ptr(cxt))?;
        let res = (|| -> Result<(PgPtr, PgPtr), SiftError> {
            let cq = copy_object(u64_ptr(q))?;
            let ca = leaf::copy_bitmap(attrs)?;
            Ok((u64_p(cq), ca))
        })();
        let _ = mcxt_switch(old);
        res
    }
    fn rtf_has_deferred_loc(&mut self, functions: PgPtr) -> Result<bool, SiftError> {
        for i in 0..list_len(u64_ptr(functions))? {
            let fe = fields::range_function((list_nth(u64_ptr(functions), i)?).cast())[0]
                as *mut sift_abi::PgNode;
            if node_tag(fe)? == crate::ile::pg::TAG_FUNCEXPR
                && (fd_get(fe, FD_FUNCEXPR_LOCATION) as i64) <= i64::from(SIFT_DEFERRED_LOC_BASE)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn plan_keyed_once(
        &mut self,
        root: PgPtr,
        kq: PgPtr,
        aliasname: PgPtr,
    ) -> Result<(bool, LatKeyedPlanSnap), SiftError> {
        let planned = leaf::plan_subquery(root, kq, aliasname)?;
        let fw = native::upper_raw(4, planned, 1, 0, 0, 0, 0, 0)?;
        let fp = fw[2] as usize as *mut sift_abi::PgNode;
        let loop_p = if node_tag(fp)? == TAG_PROJECTION_PATH {
            native::path_info_raw(fp)?[1] as usize as *mut sift_abi::PgNode
        } else {
            fp
        };
        if node_tag(loop_p)? == TAG_NEST_PATH {
            let lw = native::path_info_raw(loop_p)?;
            let run = native::upper_f64(23, lw[5], 0, 0, 0, 0, 0, 0)?;
            if run >= 0.0 {
                return Ok((
                    true,
                    LatKeyedPlanSnap {
                        planned,
                        final_path: u64_p(fp),
                        outerjoinpath: lw[4],
                        run_cost: run,
                    },
                ));
            }
        }
        Ok((false, LatKeyedPlanSnap::default()))
    }
    fn path_has_func_scan(&mut self, path: PgPtr) -> Result<bool, SiftError> {
        path_has_func_scan(u64_ptr(path))
    }
    fn copy_obj(&mut self, node: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(u64_p(copy_object(u64_ptr(node))?))
    }
    fn fence_deferred_keys_on(&mut self, kq_fenced: PgPtr) -> Result<bool, SiftError> {
        let rt = pg_fields::rtable(kq_fenced as *const _).cast::<c_void>();
        if rt.is_null() {
            return Ok(false);
        }
        let krte = list_nth(rt.cast_const().cast(), 0)?;
        let rw = fields::rte((krte).cast());
        if rw[0] == u64::from(RTE_SUBQUERY) {
            let sub = pg_fields::subquery(krte.cast());
            return fence_deferred_keys(sub);
        }
        Ok(false)
    }
}
#[derive(Debug)]
pub struct LateralMemoFindDimImplArgs<'a0> {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub dq: *const sift_abi::PgNode,
    pub ix_oid: u32,
    pub attrs: *const sift_abi::PgNode,
    pub unread: bool,
    pub ranked: bool,
    pub build_sup: *const sift_abi::PgNode,
    pub sup_arg: *mut sift_abi::PgNode,
    pub out: *mut CLatDimPlan,
    pub ok_out: &'a0 mut bool,
}
pub fn lateral_memo_find_dim_impl(
    LateralMemoFindDimImplArgs {
        root,
        dq,
        ix_oid,
        attrs,
        unread,
        ranked,
        build_sup,
        sup_arg,
        out,
        ok_out,
    }: LateralMemoFindDimImplArgs<'_>,
) -> Result<bool, SiftError> {
    let mut h = IleMemoBridge(PgAstBridge);
    let res = lat_memo_with_reg(|reg| {
        memo_find_dim(
            sift_agg_vexpr::lateral_memo::MemoFindDimArgs {
                reg,
                root: u64_p(root),
                dq: u64_p(dq.cast_mut()),
                ix_oid,
                attrs: u64_p(attrs.cast_mut()),
                unread,
                ranked,
                build_sup: u64_p(build_sup.cast_mut()),
                sup_arg: u64_p(sup_arg),
            },
            &mut h,
        )
    })?;
    match res {
        Some((ok, plan)) => {
            unsafe {
                if ok && !out.is_null() {
                    *out = CLatDimPlan {
                        sub: u64_ptr(plan.sub),
                        subpath: u64_ptr(plan.subpath),
                    };
                }
                *ok_out = ok;
            }
            Ok(true)
        }
        None => Ok(false),
    }
}
#[derive(Debug)]
pub struct LateralMemoPutDimImplArgs<'a0> {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub dq: *const sift_abi::PgNode,
    pub ix_oid: u32,
    pub attrs: *const sift_abi::PgNode,
    pub unread: bool,
    pub ranked: bool,
    pub ok: bool,
    pub plan: &'a0 CLatDimPlan,
}
pub fn lateral_memo_put_dim_impl(
    LateralMemoPutDimImplArgs {
        root,
        dq,
        ix_oid,
        attrs,
        unread,
        ranked,
        ok,
        plan,
    }: LateralMemoPutDimImplArgs<'_>,
) -> Result<(), SiftError> {
    let mut h = IleMemoBridge(PgAstBridge);
    let snap = {
        let p = plan;
        sift_agg_vexpr::lateral_memo::LatDimPlanSnap {
            sub: u64_p(p.sub),
            subpath: u64_p(p.subpath),
        }
    };
    lat_memo_with_reg(|reg| {
        memo_put_dim(
            sift_agg_vexpr::lateral_memo::MemoPutDimArgs {
                reg,
                root: u64_p(root),
                dq: u64_p(dq.cast_mut()),
                ix_oid,
                attrs: u64_p(attrs.cast_mut()),
                unread,
                ranked,
                ok,
                plan: snap,
            },
            &mut h,
        )
    })
}
#[derive(Debug)]
pub struct LateralMemoPlanKeyedImplArgs {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub kq: *mut sift_abi::PgNode,
    pub keys: *const sift_abi::PgNode,
    pub attrs: *const sift_abi::PgNode,
    pub aliasname: *const c_char,
    pub build_sup: *const sift_abi::PgNode,
    pub sup_arg: *mut sift_abi::PgNode,
    pub out: *mut CLatKeyedPlan,
}
pub fn lateral_memo_plan_keyed_impl(
    LateralMemoPlanKeyedImplArgs {
        root,
        kq,
        keys,
        attrs,
        aliasname,
        build_sup,
        sup_arg,
        out,
    }: LateralMemoPlanKeyedImplArgs,
) -> Result<bool, SiftError> {
    let mut h = IleMemoBridge(PgAstBridge);
    let res = lat_memo_with_reg(|reg| {
        memo_plan_keyed(
            sift_agg_vexpr::lateral_memo::MemoPlanKeyedArgs {
                reg,
                root: u64_p(root),
                kq: u64_p(kq),
                keys: u64_p(keys.cast_mut()),
                attrs: u64_p(attrs.cast_mut()),
                aliasname: u64_p(aliasname.cast_mut().cast::<c_void>()),
                build_sup: u64_p(build_sup.cast_mut()),
                sup_arg: u64_p(sup_arg),
            },
            &mut h,
        )
    })?;
    let (ok, p) = res;
    if !ok {
        return Ok(false);
    }
    if !out.is_null() {
        unsafe {
            *out = CLatKeyedPlan {
                planned: u64_ptr(p.planned),
                final_path: u64_ptr(p.final_path),
                outerjoinpath: u64_ptr(p.outerjoinpath),
                run_cost: p.run_cost,
            };
        }
    }
    Ok(true)
}
/* ---- 2. exists_rel (`sift_agg_exists_plain_rel_dim`) ---- */
pub use super::exists_rel::exists_plain_rel_dim_impl;
use crate::abi::consts::{RTE_CTE, RTE_FUNCTION};
fn outer_join_tree(
    out_from: *mut PgList,
    out_quals: *mut PgList,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let oq_node = if out_quals.is_null() {
        ptr::null_mut()
    } else {
        u64_ptr::<c_void>(native_ast::explicit(out_quals.cast())?)
    };
    native::operand_ptr(19, out_from, oq_node, 0, ptr::null_mut())
}
