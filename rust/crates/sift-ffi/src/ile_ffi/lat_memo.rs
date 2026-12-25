//! Rust implementation of `agg_exec_lat_memo.c` (`lateral_memo` + `exists_rel`
//! plain RTE_RELATION dimension builder), backed by `sift_agg_vexpr::lateral_memo_ops`
//! and `sift_planner::exists_rel_plan`.

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::pg::INT8OID;
use sift_agg_vexpr::ast_host::PgPtr;
use sift_agg_vexpr::lateral_memo_ops::{
    LatKeyedPlanSnap, LateralMemoHost, memo_find_dim, memo_plan_keyed, memo_put_dim,
};
use sift_host::SiftError;

use crate::ile_pg_entry;
use crate::r3_apv_ffi::ast_bridge::{PgAstBridge, impl_pg_ast_host_forward};
use crate::r3_apv_ffi::lateral_memo_ffi::{
    CLatDimPlan, CLatKeyedPlan, lat_memo_with_reg, sift_rs_lat_memo_gone,
};
use crate::r3_core_ffi::host_cb::{pg_children, pg_op};

use super::lat_keys::subquery_rte_impl;
use super::pg_leaf::{
    MutAction, TAG_FUNCEXPR, TAG_PLACEHOLDER_VAR, TAG_VAR, copy_object, ile_op, ile_op_bool,
    ile_op_f64, ile_op_ptr, ile_op_raw, list_append, list_len, list_nth, mcxt_switch, node_tag,
    ptr_u64, tree_mutate, u64_ptr,
};

const SIFT_DEFERRED_LOC_BASE: i64 = -100_000;
const RTE_SUBQUERY: u64 = 1;
const RTE_FUNCTION: u64 = 3;
const RTE_CTE: u64 = 6;

const TAG_AGGREF: i32 = 12;
const TAG_WINFUNC: i32 = 13;
const TAG_SUBLINK: i32 = 14;
const TAG_PROJECTION_PATH: i32 = 64;
const TAG_NEST_PATH: i32 = 73;
const TAG_HASH_PATH: i32 = 74;
const TAG_MERGE_PATH: i32 = 75;
const TAG_CUSTOM_PATH: i32 = 76;

/// C-ABI mirror of `SiftAggLatLevels` (`src/agg/lateral_memo.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggLatLevels {
    pub local: bool,
    pub up1: bool,
    pub up2: bool,
    pub deeper: bool,
}

/// C-ABI mirror of `SiftAggLatLift` (`src/agg/lateral_memo.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggLatLift {
    pub map: *const u32,
    pub ok: bool,
}

pub(crate) fn lat_levels_walk(n: *mut c_void, r: &mut CSiftAggLatLevels) -> Result<(), SiftError> {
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
            let pw = ile_op_raw(45, &[1, ptr_u64(n)])?;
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
    for ch in pg_children(ptr_u64(n), 0, 0, false)? {
        lat_levels_walk(u64_ptr(ch), r)?;
    }
    Ok(())
}

pub(crate) fn lat_levels_query(q: *mut c_void, r: &mut CSiftAggLatLevels) -> Result<(), SiftError> {
    for ch in pg_children(ptr_u64(q), 1, 0, false)? {
        lat_levels_walk(u64_ptr(ch), r)?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_lat_levels_walker(
    n: *mut c_void,
    r: *mut CSiftAggLatLevels,
) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: caller passes valid `r`.
        lat_levels_walk(n, unsafe { &mut *r })?;
        Ok(false)
    })
}

pub(crate) fn lat_levels_of_impl(n: *mut c_void) -> Result<CSiftAggLatLevels, SiftError> {
    let mut r = CSiftAggLatLevels::default();
    lat_levels_walk(n, &mut r)?;
    Ok(r)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_lat_levels_of(n: *mut c_void) -> CSiftAggLatLevels {
    ile_pg_entry!(CSiftAggLatLevels::default(), { lat_levels_of_impl(n) })
}

pub(crate) fn lat_lift_columns_impl(
    n: *mut c_void,
    map: *const u32,
) -> Result<(*mut c_void, bool), SiftError> {
    if n.is_null() {
        return Ok((ptr::null_mut(), true));
    }
    let mut ok = true;
    let res = tree_mutate(n, false, 0, |cur| {
        if node_tag(cur)? == TAG_PLACEHOLDER_VAR {
            let pw = ile_op_raw(45, &[1, ptr_u64(cur)])?;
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
            ile_op(45, &[0, ptr_u64(v), 1, u64::from(mapped), 0, 0, 1, 0])?;
        } else {
            ile_op(45, &[0, ptr_u64(v), 0, 0, 0, 0, 1, 0])?;
        }
        Ok(MutAction::Replace(v))
    })?;
    Ok((res, ok))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_lat_lift_columns(
    n: *mut c_void,
    l: *mut CSiftAggLatLift,
) -> *mut c_void {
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
    let pw = ile_op_raw(45, &[2, ptr_u64(p)])?;
    if (pw[0] & 1) != 0 {
        return Ok(true);
    }
    match node_tag(p)? {
        TAG_NEST_PATH | TAG_HASH_PATH | TAG_MERGE_PATH => {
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
    let mut sub_rtes: *mut c_void = ptr::null_mut();
    let mut sub_from: *mut c_void = ptr::null_mut();
    let mut lat_rtes: *mut c_void = ptr::null_mut();
    let mut out_from = list_append(ptr::null_mut(), ile_op_ptr(227, &[16, 1])?)?;
    for idx in 0..n {
        let i = idx + 1;
        let rte = list_nth(rtable, idx as i32)?;
        let rw = ile_op_raw(37, &[ptr_u64(rte), 16])?;
        let is_lat = ((pg_op(22, ptr_u64(rte), 0, 1)? >> 19) & 1) != 0;
        if is_lat && rw[0] == RTE_FUNCTION {
            lat_set = ile_op_ptr(40, &[ptr_u64(lat_set), 2, i as u64])?;
            lat_rtes = list_append(lat_rtes, rte)?;
            lat_map[i] = 1 + (list_len(lat_rtes)? as u32);
            out_from = list_append(out_from, ile_op_ptr(227, &[16, u64::from(lat_map[i])])?)?;
        } else {
            if rw[0] == RTE_CTE {
                ile_op(45, &[4, ptr_u64(rte), 0, 1])?;
            }
            sub_rtes = list_append(sub_rtes, rte)?;
            base_map[i] = list_len(sub_rtes)? as u32;
            sub_from = list_append(sub_from, ile_op_ptr(227, &[16, u64::from(base_map[i])])?)?;
        }
    }
    if sub_rtes.is_null() || lat_rtes.is_null() {
        return Ok(false);
    }
    let kperms = ile_op_raw(37, &[ptr_u64(keys), 17])?[2];
    let sub = ile_op_ptr(
        227,
        &[14, ptr_u64(sub_rtes), kperms, ptr_u64(sub_from), 0, 0],
    )?;
    let kquals = pg_op(21, ptr_u64(keys), 0, 3)?;
    let conjs = u64_ptr::<c_void>(pg_op(7, kquals, 0, 0)?);
    let mut sub_quals: *mut c_void = ptr::null_mut();
    let mut out_quals: *mut c_void = ptr::null_mut();
    for i in 0..list_len(conjs)? {
        let qual = list_nth(conjs, i)?;
        let vnos = ile_op_ptr(26, &[0, ptr_u64(qual)])?;
        if !ile_op_bool(23, &[ptr_u64(vnos), 2, ptr_u64(lat_set)])? {
            let bq = tree_mutate(qual, false, 0, |cur| {
                if node_tag(cur)? == TAG_VAR {
                    let v = copy_object(cur)?;
                    let vv = pg_op(10, ptr_u64(v), 0, 0)?;
                    if ((vv >> 32) & 0xffff) == 0 {
                        let mapped = base_map[(vv & 0xffff) as usize];
                        ile_op(45, &[0, ptr_u64(v), 1, u64::from(mapped), 0, 0, 0, 0])?;
                    }
                    return Ok(MutAction::Replace(v));
                }
                Ok(MutAction::Recurse)
            })?;
            sub_quals = list_append(sub_quals, bq)?;
        } else {
            out_quals = list_append(out_quals, qual)?;
        }
        ile_op(23, &[ptr_u64(vnos), 5])?;
    }
    let sq_node = if sub_quals.is_null() {
        ptr::null_mut()
    } else {
        u64_ptr::<c_void>(pg_op(7, ptr_u64(sub_quals), 0, 1)?)
    };
    ile_op(45, &[6, ptr_u64(sub), 10, ptr_u64(sq_node)])?;
    let zero_c = ile_op_ptr(
        12,
        &[u64::from(INT8OID), -1i32 as i64 as u64, 0, 8, 0, 0, 1],
    )?;
    ile_op(45, &[6, ptr_u64(sub), 9, ptr_u64(zero_c)])?;

    let mut sub_tl: *mut c_void = ptr::null_mut();
    let mut mutate_outer = |node: *mut c_void| -> Result<*mut c_void, SiftError> {
        tree_mutate(node, false, 0, |cur| {
            if node_tag(cur)? != TAG_VAR {
                return Ok(MutAction::Recurse);
            }
            let vv = pg_op(10, ptr_u64(cur), 0, 0)?;
            let vno = (vv & 0xffff) as usize;
            let vatt = ((vv >> 16) & 0xffff) as i16;
            if ((vv >> 32) & 0xffff) == 0 && vno >= 1 && vno <= n {
                if lat_map[vno] > 0 {
                    let nv = copy_object(cur)?;
                    ile_op(
                        45,
                        &[0, ptr_u64(nv), 1, u64::from(lat_map[vno]), 0, 0, 0, 0],
                    )?;
                    return Ok(MutAction::Replace(nv));
                }
                if base_map[vno] > 0 {
                    let sub_vno = base_map[vno];
                    let mut found_resno: i16 = 0;
                    for j in 0..list_len(sub_tl)? {
                        let cand = list_nth(sub_tl, j)?;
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
                        let mv = ile_op_ptr(
                            11,
                            &[u64::from(sub_vno), i64::from(vatt) as u64, vt, vtm, vc, 0],
                        )?;
                        let nm = format!("c{}\0", list_len(sub_tl)? + 1);
                        let te = ile_op_ptr(
                            227,
                            &[
                                17,
                                ptr_u64(&mut sub_tl),
                                ptr_u64(mv),
                                ptr_u64(nm.as_ptr()),
                                0,
                            ],
                        )?;
                        found_resno = ((pg_op(18, ptr_u64(te), 0, 1)? >> 33) & 0xffff) as i16;
                    }
                    return Ok(MutAction::Replace(ile_op_ptr(
                        11,
                        &[1, i64::from(found_resno) as u64, vt, vtm, vc, 0],
                    )?));
                }
            }
            Ok(MutAction::Recurse)
        })
    };
    for i in 0..list_len(lat_rtes)? {
        let rte = list_nth(lat_rtes, i)?;
        let fns = u64_ptr::<c_void>(ile_op_raw(37, &[ptr_u64(rte), 16])?[4]);
        let nfns = mutate_outer(fns)?;
        ile_op(45, &[4, ptr_u64(rte), 2, ptr_u64(nfns)])?;
        for j in 0..list_len(nfns)? {
            let fe = ile_op_ptr(37, &[ptr_u64(list_nth(nfns, j)?), 15])?;
            if node_tag(fe)? == TAG_FUNCEXPR
                && (ile_op(45, &[5, ptr_u64(fe), 0])? as i64) <= SIFT_DEFERRED_LOC_BASE
            {
                ile_op(45, &[5, ptr_u64(fe), 1])?;
            }
        }
    }
    out_quals = mutate_outer(out_quals)?;
    let ktl = u64_ptr::<c_void>(pg_op(21, ptr_u64(keys), 0, 1)?);
    for i in 0..list_len(ktl)? {
        let te = list_nth(ktl, i)?;
        let ex = u64_ptr::<c_void>(pg_op(18, ptr_u64(te), 0, 0)?);
        let nex = mutate_outer(ex)?;
        ile_op(45, &[7, ptr_u64(te), 0, ptr_u64(nex)])?;
    }
    ile_op(45, &[6, ptr_u64(sub), 3, ptr_u64(sub_tl)])?;
    let sub_rte = subquery_rte_impl(sub, c"sift_keys_base".as_ptr(), false)?;
    let new_rt = ile_op_ptr(42, &[ptr_u64(sub_rte), ptr_u64(lat_rtes)])?;
    ile_op(45, &[6, ptr_u64(keys), 0, ptr_u64(new_rt)])?;
    ile_op(45, &[6, ptr_u64(keys), 1, 0])?;
    let oq_node = if out_quals.is_null() {
        ptr::null_mut()
    } else {
        u64_ptr::<c_void>(pg_op(7, ptr_u64(out_quals), 0, 1)?)
    };
    let ojt = ile_op_ptr(44, &[19, ptr_u64(out_from), ptr_u64(oq_node)])?;
    ile_op(45, &[6, ptr_u64(keys), 2, ptr_u64(ojt)])?;
    Ok(true)
}

pub(crate) struct IleMemoBridge(pub PgAstBridge);
impl_pg_ast_host_forward!(IleMemoBridge);

impl LateralMemoHost for IleMemoBridge {
    fn root_glob_cxt(&mut self, root: PgPtr) -> Result<(PgPtr, PgPtr), SiftError> {
        let glob = ile_op_raw(37, &[root, 18])?[2];
        let cxt = ile_op(227, &[31, glob])?;
        Ok((glob, cxt))
    }
    fn register_glob_cb(&mut self, glob: PgPtr, cxt: PgPtr) -> Result<(), SiftError> {
        ile_op(
            227,
            &[
                3,
                cxt,
                sift_rs_lat_memo_gone as *const () as usize as u64,
                glob,
            ],
        )?;
        Ok(())
    }
    fn root_parent(&mut self, root: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(ile_op_raw(37, &[root, 18])?[0])
    }
    fn bms_equal(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
        ile_op_bool(40, &[a, 3, b])
    }
    fn bms_is_subset(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
        ile_op_bool(38, &[a, 7, b])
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
        ile_op(46, &[build_sup, have, sup_arg])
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
            let ca = ile_op(44, &[12, attrs])?;
            Ok((cq, ca))
        })();
        let _ = mcxt_switch(old);
        res
    }
    fn rtf_has_deferred_loc(&mut self, functions: PgPtr) -> Result<bool, SiftError> {
        for i in 0..list_len(u64_ptr(functions))? {
            let fe = ile_op_ptr(37, &[ptr_u64(list_nth(u64_ptr(functions), i)?), 15])?;
            if node_tag(fe)? == super::pg_leaf::TAG_FUNCEXPR
                && (ile_op(45, &[5, ptr_u64(fe), 0])? as i64) <= SIFT_DEFERRED_LOC_BASE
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
        let planned = ile_op(225, &[9, root, kq, aliasname])?;
        let fw = ile_op_raw(227, &[4, planned, 1])?;
        let fp = fw[2];
        let loop_p = if node_tag(u64_ptr(fp))? == TAG_PROJECTION_PATH {
            ile_op_raw(45, &[2, fp])?[1]
        } else {
            fp
        };
        if node_tag(u64_ptr(loop_p))? == TAG_NEST_PATH {
            let lw = ile_op_raw(45, &[2, loop_p])?;
            let run = ile_op_f64(227, &[23, lw[5]])?;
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
        let rw = ile_op_raw(37, &[ptr_u64(krte), 16])?;
        if rw[0] == RTE_SUBQUERY {
            let sub = u64_ptr::<c_void>(pg_op(22, ptr_u64(krte), 0, 3)?);
            return fence_deferred_keys(sub);
        }
        Ok(false)
    }
}

pub(crate) fn lateral_memo_find_dim_impl(
    root: *mut c_void,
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
                if !ok_out.is_null() {
                    *ok_out = ok;
                }
            }
            Ok(true)
        }
        None => Ok(false),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_lateral_memo_find_dim(
    root: *mut c_void,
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

pub(crate) fn lateral_memo_put_dim_impl(
    root: *mut c_void,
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
        sift_agg_vexpr::lateral_memo_ops::LatDimPlanSnap::default()
    } else {
        let p = unsafe { &*plan };
        sift_agg_vexpr::lateral_memo_ops::LatDimPlanSnap {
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_lateral_memo_put_dim(
    root: *mut c_void,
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

pub(crate) fn lateral_memo_plan_keyed_impl(
    root: *mut c_void,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_lateral_memo_plan_keyed(
    root: *mut c_void,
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

pub(crate) use super::exists_rel::exists_plain_rel_dim_impl;
