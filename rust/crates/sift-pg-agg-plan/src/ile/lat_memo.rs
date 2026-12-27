//! Rust implementation of `agg_exec_lat_memo.c` (`lateral_memo` + `exists_rel`
//! plain RTE_RELATION dimension builder), backed by `sift_agg_vexpr::lateral_memo_ops`
//! and `sift_planner::exists_rel_plan`.

use super::native;
use crate::abi::consts::RTE_SUBQUERY;
use crate::ile::leaf;
use crate::ile::pg::raise_cte_level;
use crate::ile::pg::remap_var;
use crate::ile::pg::set_join_quals;
use crate::plan::host::client::{fd_get, fd_set};
use crate::plan::host::fields::{
    FD_FUNCEXPR_LOCATION, FD_QUERY_JOINTREE, FD_QUERY_LIMITOFFSET, FD_QUERY_RTABLE,
    FD_QUERY_RTEPERMINFOS, FD_QUERY_TARGETLIST, FD_RANGETBLENTRY_FUNCTIONS, FD_TARGETENTRY_EXPR,
};
use crate::plan::host::pg::bms_free;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_agg_vexpr::lateral_memo::SIFT_DEFERRED_LOC_BASE;
use sift_pg_agg_exec::shared::fields;

use sift_abi::pg::INT8OID;
use sift_agg_vexpr::ast::PgPtr;
use sift_agg_vexpr::lateral_memo::LatKeyedPlanSnap;
use sift_agg_vexpr::lateral_memo::LateralMemoHost;
use sift_agg_vexpr::lateral_memo::memo_find_dim;
use sift_agg_vexpr::lateral_memo::memo_plan_keyed;
use sift_agg_vexpr::lateral_memo::memo_put_dim;
use sift_host::SiftError;

use crate::hooks::{pg_children_iter, pg_op};
use crate::ile_pg_entry;
use crate::plan::bridge::ast::{PgAstBridge, impl_pg_ast_host_forward};
use crate::plan::dim::lateral_memo::{
    CLatDimPlan, CLatKeyedPlan, lat_memo_with_reg, sift_rs_lat_memo_gone,
};

use super::lat_keys::subquery_rte_impl;
use crate::ile::pg::MutAction;
use crate::ile::pg::TAG_AGGREF;
use crate::ile::pg::TAG_CUSTOM_PATH;
use crate::ile::pg::TAG_FUNCEXPR;
use crate::ile::pg::TAG_NEST_PATH;
use crate::ile::pg::TAG_PLACEHOLDER_VAR;
use crate::ile::pg::TAG_PROJECTION_PATH;
use crate::ile::pg::TAG_SUBLINK;
use crate::ile::pg::TAG_VAR;
use crate::ile::pg::TAG_WINFUNC;
use crate::ile::pg::copy_object;
use crate::ile::pg::list_append;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::mcxt_switch;
use crate::ile::pg::node_tag;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::tree_mutate;
use crate::ile::pg::u64_ptr;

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

/// C-ABI mirror of `SiftAggLatLift` (`src/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggLatLift {
    pub map: *const u32,
    pub ok: bool,
}

pub fn lat_levels_walk(n: *mut c_void, r: &mut CSiftAggLatLevels) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n)? {
        TAG_VAR => {
            let up = ((pg_op(10, ptr_u64(n), 0, 0)? >> 32) & 0xffff) as u32;
            r.local |= up == 0;
            r.up1 |= up == 1;
            r.up2 |= up == 2;
            r.deeper |= up > 2;
            return Ok(());
        }
        TAG_PLACEHOLDER_VAR => {
            let pw = native::make_raw(1, ptr_u64(n), 0, 0, 0, 0, 0, 0, 0)?;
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
    for ch in pg_children_iter(ptr_u64(n), 0, 0, false)? {
        lat_levels_walk(u64_ptr(ch), r)?;
    }
    Ok(())
}

pub fn lat_levels_query(q: *mut c_void, r: &mut CSiftAggLatLevels) -> Result<(), SiftError> {
    for ch in pg_children_iter(ptr_u64(q), 1, 0, false)? {
        lat_levels_walk(u64_ptr(ch), r)?;
    }
    Ok(())
}

pub unsafe fn sift_agg_lat_levels_walker(n: *mut c_void, r: *mut CSiftAggLatLevels) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: caller passes valid `r`.
        lat_levels_walk(n, unsafe { &mut *r })?;
        Ok(false)
    })
}

pub fn lat_levels_of_impl(n: *mut c_void) -> Result<CSiftAggLatLevels, SiftError> {
    let mut r = CSiftAggLatLevels::default();
    lat_levels_walk(n, &mut r)?;
    Ok(r)
}

pub unsafe fn sift_agg_lat_levels_of(n: *mut c_void) -> CSiftAggLatLevels {
    ile_pg_entry!(CSiftAggLatLevels::default(), { lat_levels_of_impl(n) })
}

pub fn lat_lift_columns_impl(
    n: *mut c_void,
    map: *const u32,
) -> Result<(*mut c_void, bool), SiftError> {
    if n.is_null() {
        return Ok((ptr::null_mut(), true));
    }
    let mut ok = true;
    let res = tree_mutate(n, false, 0, |cur| {
        if node_tag(cur)? == TAG_PLACEHOLDER_VAR {
            let pw = native::make_raw(1, ptr_u64(cur), 0, 0, 0, 0, 0, 0, 0)?;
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
        let vv = pg_op(10, ptr_u64(v), 0, 0)?;
        let vno = (vv & 0xffff) as usize;
        let lup = ((vv >> 32) & 0xffff) as u32;
        if !map.is_null() && lup == 1 {
            // SAFETY: `map` covers `vno`.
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

pub unsafe fn sift_agg_lat_lift_columns(n: *mut c_void, l: *mut CSiftAggLatLift) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        // SAFETY: caller provides valid `l`.
        let lr = unsafe { &mut *l };
        let (res, ok) = lat_lift_columns_impl(n, lr.map)?;
        lr.ok &= ok;
        Ok(res)
    })
}

/* ---- MemoBridge replacing `sift_lat_memo_pg_cb` ---- */

fn path_has_func_scan(p: *const c_void) -> Result<bool, SiftError> {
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
            for i in 0..list_len(cps)? {
                if path_has_func_scan(list_nth(cps, i)?)? {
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

fn fence_deferred_keys(keys: *mut c_void) -> Result<bool, SiftError> {
    let rtable = u64_ptr::<c_void>(pg_op(21, ptr_u64(keys), 0, 0)?);
    let n = list_len(rtable)? as usize;
    if n > 18 {
        return Ok(false);
    }
    let mut base_map = [0u32; 19];
    let mut lat_map = [0u32; 19];
    let mut lat_set: *mut c_void = ptr::null_mut();
    let mut sub_rtes: *mut sift_abi::PgList = ptr::null_mut();
    let mut sub_from: *mut sift_abi::PgList = ptr::null_mut();
    let mut lat_rtes: *mut sift_abi::PgList = ptr::null_mut();
    let mut out_from = list_append(ptr::null_mut(), native::upper_ptr(16, 1, 0, 0, 0, 0, 0, 0)?)?;
    for idx in 0..n {
        let i = idx + 1;
        let rte = list_nth(rtable, idx as i32)?;
        let rw = fields::rte(ptr_u64(rte));
        let is_lat = ((pg_op(22, ptr_u64(rte), 0, 1)? >> 19) & 1) != 0;
        if is_lat && rw[0] == RTE_FUNCTION {
            lat_set = native::change_ptr(ptr_u64(lat_set), 2, i as u64, 0)?;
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
    let kperms = fields::query(ptr_u64(keys))[2];
    let sub = native::upper_ptr(14, ptr_u64(sub_rtes), kperms, ptr_u64(sub_from), 0, 0, 0, 0)?;
    let kquals = pg_op(21, ptr_u64(keys), 0, 3)?;
    let conjs = u64_ptr::<c_void>(pg_op(7, kquals, 0, 0)?);
    let mut sub_quals: *mut sift_abi::PgList = ptr::null_mut();
    let mut out_quals: *mut sift_abi::PgList = ptr::null_mut();
    for i in 0..list_len(conjs)? {
        let qual = list_nth(conjs, i)?;
        let vnos = native::varnos_ptr(core::ptr::null_mut(), qual as *mut _)?;
        if !native::bitmap_bool(ptr_u64(vnos), 2, ptr_u64(lat_set))? {
            let bq = tree_mutate(qual, false, 0, |cur| {
                if node_tag(cur)? == TAG_VAR {
                    let v = copy_object(cur)?;
                    let vv = pg_op(10, ptr_u64(v), 0, 0)?;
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
        u64_ptr::<c_void>(pg_op(7, ptr_u64(sub_quals), 0, 1)?)
    };
    set_join_quals(sub, ptr_u64(sq_node));
    let zero_c = native::constant_ptr(u64::from(INT8OID), -1i32 as i64 as u64, 0, 8, 0, 0, 1)?;
    fd_set(sub, FD_QUERY_LIMITOFFSET, ptr_u64(zero_c));

    let mut sub_tl: *mut sift_abi::PgList = ptr::null_mut();
    let mut mutate_outer = |node: *mut sift_abi::PgList| -> Result<*mut c_void, SiftError> {
        tree_mutate(node.cast(), false, 0, |cur| {
            if node_tag(cur)? != TAG_VAR {
                return Ok(MutAction::Recurse);
            }
            let vv = pg_op(10, ptr_u64(cur), 0, 0)?;
            let vno = (vv & 0xffff) as usize;
            let vatt = ((vv >> 16) & 0xffff) as i16;
            if ((vv >> 32) & 0xffff) == 0 && vno >= 1 && vno <= n {
                if lat_map[vno] > 0 {
                    let nv = copy_object(cur)?;
                    native::make(0, ptr_u64(nv), 1, u64::from(lat_map[vno]), 0, 0, 0, 0, 0)?;
                    return Ok(MutAction::Replace(nv));
                }
                if base_map[vno] > 0 {
                    let sub_vno = base_map[vno];
                    let mut found_resno: i16 = 0;
                    for j in 0..list_len(sub_tl.cast())? {
                        let cand = list_nth(sub_tl.cast(), j)?;
                        let cex = u64_ptr::<c_void>(pg_op(18, ptr_u64(cand), 0, 0)?);
                        if node_tag(cex)? == TAG_VAR {
                            let cvv = pg_op(10, ptr_u64(cex), 0, 0)?;
                            if (cvv & 0xffff) as u32 == sub_vno
                                && ((cvv >> 16) & 0xffff) as i16 == vatt
                            {
                                found_resno =
                                    ((pg_op(18, ptr_u64(cand), 0, 1)? >> 33) & 0xffff) as i16;
                                break;
                            }
                        }
                    }
                    let vt = pg_op(10, ptr_u64(cur), 0, 1)?;
                    let vtm = pg_op(6, ptr_u64(cur), 0, 1)?;
                    let vc = pg_op(10, ptr_u64(cur), 0, 2)?;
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
                        let te = native::upper_ptr(
                            17,
                            ptr_u64(&mut sub_tl),
                            ptr_u64(mv),
                            ptr_u64(nm.as_ptr()),
                            0,
                            0,
                            0,
                            0,
                        )?;
                        found_resno = ((pg_op(18, ptr_u64(te), 0, 1)? >> 33) & 0xffff) as i16;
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
        let fns = u64_ptr::<c_void>(fields::rte(ptr_u64(rte))[4]);
        let nfns = mutate_outer(fns.cast())?;
        fd_set(rte, FD_RANGETBLENTRY_FUNCTIONS, ptr_u64(nfns));
        for j in 0..list_len(nfns)? {
            let fe =
                fields::range_function(ptr_u64(list_nth(nfns, j)?))[0] as *mut core::ffi::c_void;
            if node_tag(fe)? == TAG_FUNCEXPR
                && (fd_get(fe, FD_FUNCEXPR_LOCATION) as i64) <= i64::from(SIFT_DEFERRED_LOC_BASE)
            {
                fd_set(fe, FD_FUNCEXPR_LOCATION, u64::MAX);
            }
        }
    }
    out_quals = mutate_outer(out_quals)?.cast();
    let ktl = u64_ptr::<c_void>(pg_op(21, ptr_u64(keys), 0, 1)?);
    for i in 0..list_len(ktl)? {
        let te = list_nth(ktl, i)?;
        let ex = u64_ptr::<c_void>(pg_op(18, ptr_u64(te), 0, 0)?);
        let nex = mutate_outer(ex.cast())?;
        fd_set(te, FD_TARGETENTRY_EXPR, ptr_u64(nex));
    }
    fd_set(sub, FD_QUERY_TARGETLIST, ptr_u64(sub_tl));
    let sub_rte = subquery_rte_impl(sub, c"sift_keys_base".as_ptr(), false)?;
    let new_rt = native::cons_ptr(sub_rte as *mut _, lat_rtes as *mut _)?;
    fd_set(keys, FD_QUERY_RTABLE, ptr_u64(new_rt));
    fd_set(keys, FD_QUERY_RTEPERMINFOS, 0);
    let ojt = outer_join_tree(out_from, out_quals)?;
    fd_set(keys, FD_QUERY_JOINTREE, ptr_u64(ojt));
    Ok(true)
}

#[derive(Debug)]
pub struct IleMemoBridge(pub PgAstBridge);
impl_pg_ast_host_forward!(IleMemoBridge);

impl LateralMemoHost for IleMemoBridge {
    fn root_glob_cxt(&mut self, root: PgPtr) -> Result<(PgPtr, PgPtr), SiftError> {
        let glob = fields::planner(root)[2];
        let cxt = leaf::chunk_context(glob)?;
        Ok((glob, cxt))
    }
    fn register_glob_cb(&mut self, glob: PgPtr, cxt: PgPtr) -> Result<(), SiftError> {
        native::upper(
            3,
            cxt,
            sift_rs_lat_memo_gone as *const () as usize as u64,
            glob,
            0,
            0,
            0,
            0,
        )?;
        Ok(())
    }
    fn root_parent(&mut self, root: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(fields::planner(root)[0])
    }
    fn bms_equal(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
        native::change_bool(a, 3, b, 0)
    }
    fn bms_is_subset(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
        native::expression_bool(a, 7, b)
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
        leaf::build_superset(build_sup, have, sup_arg)
    }
    fn copy_in_cxt(
        &mut self,
        cxt: PgPtr,
        q: PgPtr,
        attrs: PgPtr,
    ) -> Result<(PgPtr, PgPtr), SiftError> {
        let old = mcxt_switch(u64_ptr(cxt))?;
        let res = (|| -> Result<(PgPtr, PgPtr), SiftError> {
            let cq = ptr_u64(copy_object(u64_ptr(q))?);
            let ca = leaf::copy_bitmap(attrs)?;
            Ok((cq, ca))
        })();
        let _ = mcxt_switch(old);
        res
    }
    fn rtf_has_deferred_loc(&mut self, functions: PgPtr) -> Result<bool, SiftError> {
        for i in 0..list_len(u64_ptr(functions))? {
            let fe = fields::range_function(ptr_u64(list_nth(u64_ptr(functions), i)?))[0]
                as *mut core::ffi::c_void;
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
        let fp = fw[2];
        let loop_p = if node_tag(u64_ptr(fp))? == TAG_PROJECTION_PATH {
            native::path_info_raw(fp as *mut _)?[1]
        } else {
            fp
        };
        if node_tag(u64_ptr(loop_p))? == TAG_NEST_PATH {
            let lw = native::path_info_raw(loop_p as *mut _)?;
            let run = native::upper_f64(23, lw[5], 0, 0, 0, 0, 0, 0)?;
            if run >= 0.0 {
                return Ok((
                    true,
                    LatKeyedPlanSnap {
                        planned,
                        final_path: fp,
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
        Ok(ptr_u64(copy_object(u64_ptr(node))?))
    }
    fn fence_deferred_keys_on(&mut self, kq_fenced: PgPtr) -> Result<bool, SiftError> {
        let rt = u64_ptr::<c_void>(pg_op(21, kq_fenced, 0, 0)?);
        if rt.is_null() {
            return Ok(false);
        }
        let krte = list_nth(rt, 0)?;
        let rw = fields::rte(ptr_u64(krte));
        if rw[0] == u64::from(RTE_SUBQUERY) {
            let sub = u64_ptr::<c_void>(pg_op(22, ptr_u64(krte), 0, 3)?);
            return fence_deferred_keys(sub);
        }
        Ok(false)
    }
}

pub fn lateral_memo_find_dim_impl(
    root: *mut sift_abi::HostPlannerInfo,
    dq: *const c_void,
    ix_oid: u32,
    attrs: *const c_void,
    unread: bool,
    ranked: bool,
    build_sup: *const c_void,
    sup_arg: *mut c_void,
    out: *mut CLatDimPlan,
    ok_out: *mut bool,
) -> Result<bool, SiftError> {
    let mut h = IleMemoBridge(PgAstBridge);
    let res = lat_memo_with_reg(|reg| {
        memo_find_dim(
            reg,
            &mut h,
            ptr_u64(root),
            ptr_u64(dq),
            ix_oid,
            ptr_u64(attrs),
            unread,
            ranked,
            ptr_u64(build_sup),
            ptr_u64(sup_arg),
        )
    })?;
    match res {
        Some((ok, plan)) => {
            // SAFETY: caller provides writable `out` and `ok_out`.
            unsafe {
                if ok && !out.is_null() {
                    *out = CLatDimPlan {
                        sub: u64_ptr(plan.sub),
                        subpath: u64_ptr(plan.subpath),
                    };
                }
                sift_pg_base::guard::write_opt(ok_out, ok);
            }
            Ok(true)
        }
        None => Ok(false),
    }
}

pub unsafe fn sift_agg_lateral_memo_find_dim(
    root: *mut sift_abi::HostPlannerInfo,
    dq: *const c_void,
    ix_oid: u32,
    attrs: *const c_void,
    unread: bool,
    ranked: bool,
    build_sup: *const c_void,
    sup_arg: *mut c_void,
    out: *mut CLatDimPlan,
    ok_out: *mut bool,
) -> bool {
    ile_pg_entry!(false, {
        lateral_memo_find_dim_impl(
            root, dq, ix_oid, attrs, unread, ranked, build_sup, sup_arg, out, ok_out,
        )
    })
}

pub fn lateral_memo_put_dim_impl(
    root: *mut sift_abi::HostPlannerInfo,
    dq: *const c_void,
    ix_oid: u32,
    attrs: *const c_void,
    unread: bool,
    ranked: bool,
    ok: bool,
    plan: *const CLatDimPlan,
) -> Result<(), SiftError> {
    let mut h = IleMemoBridge(PgAstBridge);
    // SAFETY: `plan` is valid when non-null.
    let snap = if plan.is_null() {
        sift_agg_vexpr::lateral_memo::LatDimPlanSnap::default()
    } else {
        let p = unsafe { &*plan };
        sift_agg_vexpr::lateral_memo::LatDimPlanSnap {
            sub: ptr_u64(p.sub),
            subpath: ptr_u64(p.subpath),
        }
    };
    lat_memo_with_reg(|reg| {
        memo_put_dim(
            reg,
            &mut h,
            ptr_u64(root),
            ptr_u64(dq),
            ix_oid,
            ptr_u64(attrs),
            unread,
            ranked,
            ok,
            snap,
        )
    })
}

pub unsafe fn sift_agg_lateral_memo_put_dim(
    root: *mut sift_abi::HostPlannerInfo,
    dq: *const c_void,
    ix_oid: u32,
    attrs: *const c_void,
    unread: bool,
    ranked: bool,
    ok: bool,
    plan: *const CLatDimPlan,
) {
    ile_pg_entry!((), {
        lateral_memo_put_dim_impl(root, dq, ix_oid, attrs, unread, ranked, ok, plan)
    })
}

pub fn lateral_memo_plan_keyed_impl(
    root: *mut sift_abi::HostPlannerInfo,
    kq: *mut c_void,
    keys: *const c_void,
    attrs: *const c_void,
    aliasname: *const c_char,
    build_sup: *const c_void,
    sup_arg: *mut c_void,
    out: *mut CLatKeyedPlan,
) -> Result<bool, SiftError> {
    let mut h = IleMemoBridge(PgAstBridge);
    let res = lat_memo_with_reg(|reg| {
        memo_plan_keyed(
            reg,
            &mut h,
            ptr_u64(root),
            ptr_u64(kq),
            ptr_u64(keys),
            ptr_u64(attrs),
            ptr_u64(aliasname),
            ptr_u64(build_sup),
            ptr_u64(sup_arg),
        )
    })?;
    let (ok, p) = res;
    if !ok {
        return Ok(false);
    }
    if !out.is_null() {
        // SAFETY: `out` is writable.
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

pub unsafe fn sift_agg_lateral_memo_plan_keyed(
    root: *mut sift_abi::HostPlannerInfo,
    kq: *mut c_void,
    keys: *const c_void,
    attrs: *const c_void,
    aliasname: *const c_char,
    build_sup: *const c_void,
    sup_arg: *mut c_void,
    out: *mut CLatKeyedPlan,
) -> bool {
    ile_pg_entry!(false, {
        lateral_memo_plan_keyed_impl(root, kq, keys, attrs, aliasname, build_sup, sup_arg, out)
    })
}

/* ---- 2. exists_rel (`sift_agg_exists_plain_rel_dim`) ---- */

pub use super::exists_rel::exists_plain_rel_dim_impl;
use crate::abi::consts::{RTE_CTE, RTE_FUNCTION};

fn outer_join_tree(
    out_from: *mut sift_abi::PgList,
    out_quals: *mut sift_abi::PgList,
) -> Result<*mut c_void, SiftError> {
    let oq_node = if out_quals.is_null() {
        ptr::null_mut()
    } else {
        u64_ptr::<c_void>(pg_op(7, ptr_u64(out_quals), 0, 1)?)
    };
    native::operand_ptr(
        19,
        ptr_u64(out_from),
        ptr_u64(oq_node),
        0,
        core::ptr::null_mut(),
    )
}
