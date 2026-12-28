use crate::abi::consts::{RELOPT_BASEREL, SIFT_FORMAT_MAJOR};
use crate::abi::consts_shared::SIFT_FORMAT2_MAJOR;
use crate::abi::engine::CErrCtx;
use crate::abi::pg_req::F1A_ANYELEMENTOID as ANYELEMENTOID;
use crate::abi::pg_req::F1A_FIRST_LOW_INVALID_ATTNO as FIRST_LOW_INVALID_ATTNO;
use crate::abi::pg_req::F1A_TAG_BOOL_EXPR as TAG_BOOL_EXPR;
use crate::abi::pg_req::F1A_TAG_CONST as TAG_CONST;
use crate::abi::pg_req::F1A_TAG_INDEX_PATH as TAG_INDEX_PATH;
use crate::abi::pg_req::F1A_TAG_LIST as TAG_LIST;
use crate::abi::pg_req::F1A_TAG_OPER_EXPR as TAG_OPER_EXPR;
use crate::abi::pg_req::F1A_TAG_RELABEL as TAG_RELABEL;
use crate::abi::pg_req::F1A_TAG_SAO_EXPR as TAG_SAO_EXPR;
use crate::abi::pg_req::F1A_TAG_VAR as TAG_VAR;
use crate::abi::pg_req::{RootCatalog, RootFormat, RootOptions};
use crate::amscan::cost_ranges::{SiftRsColAmcostestimateArgs, sift_rs_col_amcostestimate};
use crate::amscan::ordered::sift_col_ordered_type;
use crate::amscan::pg::status_from_res;
use crate::amscan::pg_cost_paths::{
    CostEnv, bms_next, cost_env, is_scope_journal_rel, node_inspect, pull_varattnos,
    scope_journal_managed,
};
use crate::common::check_host_st;
use crate::consts::{BT_EQUAL, BT_GREATER, BT_LESS};
use crate::host::{sift_errctx_pop, sift_errctx_push};
use crate::keycols::sift_col_list_has;
use crate::leaf::pg;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, NO_LOCK, index_close, index_open, list_len, list_nth_ptr, opt_str, pstrdup,
};
use crate::root::rel_cache::leaf_cache_entry;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostPlannerInfo, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
fn column_not_null(relid: u32, attno: i32) -> Result<bool, SiftError> {
    let mut r = pg_leaf!(RootCatalog; i32s_0: attno, u32s_0: relid, b3: true);
    unsafe { r.try_call()? };
    Ok(r.b1 && r.b2)
}
fn ordered_pair_mode(indexoid: u32, tuples: f64) -> Result<bool, SiftError> {
    unsafe {
        let irel = index_open(indexoid, ACCESS_SHARE_LOCK)?;
        let res = (|| -> Result<bool, SiftError> {
            let (ls, _, _, _) = leaf_cache_entry(irel, ptr::null())?;
            let rcr = pg_leaf!(RootOptions; i32s_0: 2, p0: irel).try_run()?;
            let first = rcr.p7.cast::<c_int>();
            let (f1, f2) = (*first.add(1), *first.add(2));
            let ok = if !ls.is_null() && f1 >= 0 && f2 >= 0 {
                let s2 = &*ls.add(f2 as usize);
                s2.gord_gcol == f1
                    && s2.gord_grp_rows >= tuples.max(1.0) * 0.95
                    && s2.gord_compact_blocks <= 0.0
            } else {
                false
            };
            Ok(ok)
        })();
        let _ = index_close(irel, NO_LOCK);
        res
    }
}
unsafe fn group_equality(
    rel_r: &pg::RelationInfo,
    gvar: *mut c_void,
    gvtype: u32,
    gfam: u32,
) -> Result<*mut c_void, SiftError> {
    let eq_op = unsafe { pg::get_opfamily_member(gfam, gvtype, BT_EQUAL) }?;
    let nri = unsafe { list_len(rel_r.1.cast()) };
    for i in 0..nri {
        let ri = unsafe { list_nth_ptr(rel_r.1.cast(), i) };
        let rri = unsafe { pg::pseudoconstant(ri) };
        let ci = unsafe { node_inspect(rri.0.cast()) };
        if ci.0 != TAG_OPER_EXPR || rri.2 || !unsafe { pg::bms_equal(rri.1, rel_r.4) } {
            continue;
        }
        if unsafe { list_len(ci.3.cast()) } != 2 || ci.1 != eq_op {
            continue;
        }
        let (a0, a1) = unsafe { (list_nth_ptr(ci.3.cast(), 0), list_nth_ptr(ci.3.cast(), 1)) };
        if !unsafe { pg::scan_equal(a0, gvar) }? {
            continue;
        }
        if unsafe { pg::expr_type(a1.cast()) }? == gvtype
            && !unsafe { pg::contain_vars_of_level(a1.cast()) }?
            && !unsafe { pg::contain_volatile_functions(a1.cast()) }?
        {
            return Ok(ri);
        }
    }
    Ok(ptr::null_mut())
}
struct AddPairPathsArgs<'a0, 'a1, 'a2> {
    root: *mut HostPlannerInfo,
    rel: *mut HostRel,
    rel_r: &'a0 pg::RelationInfo,
    ii: *mut c_void,
    ii_r: &'a1 pg::IndexInfo,
    gvar: *mut c_void,
    gvtype: u32,
    used_in: *mut c_void,
    added: &'a2 mut *mut c_void,
}
unsafe fn add_pair_paths(
    AddPairPathsArgs {
        root,
        rel,
        rel_r,
        ii,
        ii_r,
        gvar,
        gvtype,
        used_in,
        added,
    }: AddPairPathsArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        if ii_r.9 < 2 {
            return Ok(());
        }
        let keys = ii_r.3;
        let canret = ii_r.5.cast::<bool>();
        let (k0, k1, cr1) = (*keys, *keys.add(1), *canret.add(1));
        if k1 <= 0 || !cr1 || k1 == k0 {
            return Ok(());
        }
        let te1 = list_nth_ptr(ii_r.1.cast(), 1);
        let rte1 = pg::resname(te1);
        let kvar = rte1.0;
        let kvi = node_inspect(kvar.cast());
        if kvi.0 != TAG_VAR || !sift_col_ordered_type(kvi.1) {
            return Ok(());
        }
        let kvtype = kvi.1;
        let mut used = pg::bms_copy(used_in.cast())?;
        used = pg::bms_del_member(used, k0 - FIRST_LOW_INVALID_ATTNO)?;
        used = pg::bms_del_member(used, k1 - FIRST_LOW_INVALID_ATTNO)?;
        if !pg::bms_is_empty(used.cast()) {
            return Ok(());
        }
        let gcls = pg::scan_default_btree_opclass(gvtype)?;
        let kcls = pg::scan_default_btree_opclass(kvtype)?;
        if gcls == 0 || kcls == 0 {
            return Ok(());
        }
        let gfam = pg::get_opclass_family(gcls)?;
        let kfam = pg::get_opclass_family(kcls)?;
        let eq = group_equality(rel_r, gvar, gvtype, gfam)?;
        let clauses = if !eq.is_null() {
            let ric = pg::create_path(eq.cast())?;
            ric
        } else {
            ptr::null_mut()
        };
        let mut oi: *mut c_void = ptr::null_mut();
        for d in 0..2 {
            let dir = if d == 0 { 1 } else { -1 };
            let strat = if d == 0 { BT_LESS } else { BT_GREATER };
            let gop = pg::get_opfamily_member(gfam, gvtype, strat)?;
            let kop = pg::get_opfamily_member(kfam, kvtype, strat)?;
            if gop == 0 || kop == 0 {
                continue;
            }
            let mut pk = if !eq.is_null() {
                let rpk = pg::build_expression_pathkey(root, kvar, kop, rel_r.4.cast())?;
                rpk
            } else {
                let rpk = pg::build_expression_pathkey(root, gvar.cast(), gop, rel_r.4.cast())?;
                let mut p1 = rpk;
                if !p1.is_null() {
                    let rpk2 = pg::build_expression_pathkey(root, kvar, kop, rel_r.4.cast())?;
                    p1 = pg::list_concat(p1, rpk2)?;
                }
                p1
            };
            let rtr = pg::truncate_pathkeys(root, rel, pk.cast())?;
            pk = rtr;
            if pk.is_null() {
                continue;
            }
            if oi.is_null() {
                let rrte = pg::planner_rt_fetch(rel_r.6, root);
                if !column_not_null(rrte.0, k0)? || !ordered_pair_mode(ii_r.7, rel_r.9)? {
                    return Ok(());
                }
                let rcl = pg::copy_index(
                    ii.cast(),
                    c"sift_ordered_pair_scan".as_ptr().cast_mut().cast(),
                )?;
                oi = rcl.cast();
            }
            let rcp = pg::index_path(
                root,
                oi.cast(),
                clauses.cast(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                pk.cast(),
                dir,
                true,
                core::ptr::null_mut(),
                1.0,
            )?;
            *added = pg::scan_lappend((*added).cast(), rcp.cast())?.cast();
        }
        Ok(())
    }
}
pub(crate) unsafe fn add_ordered_paths_pg_try(
    root: *mut HostPlannerInfo,
    rel: *mut HostRel,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let env = cost_env();
            let rrel = pg::scan_relation_info(rel.cast(), false, core::ptr::null_mut());
            let inherited = inherited_relation(root, rrel.6);
            if inherited || !pg::has_useful_pathkeys(root, rel.cast())? {
                return Ok(());
            }
            let mut added = ptr::null_mut();
            let nidx = list_len(rrel.2.cast());
            for i in 0..nidx {
                let ii = list_nth_ptr(rrel.2.cast(), i);
                let rii = pg::index_info(ii.cast(), false, false);
                let keys = rii.3;
                let canret = rii.5.cast::<bool>();
                let k0 = *keys;
                if rii.8 != env.col_am_oid
                    || rii.12
                    || rii.13
                    || k0 <= 0
                    || !*canret
                    || pg::col_index_oid_engine(rii.7)? != u32::from(SIFT_FORMAT_MAJOR)
                    || scope_journal_managed(rii.7)?
                {
                    continue;
                }
                let te0 = list_nth_ptr(rii.1.cast(), 0);
                let rte0 = pg::resname(te0);
                let var = rte0.0;
                let vi = node_inspect(var.cast());
                if vi.0 != TAG_VAR || !sift_col_ordered_type(vi.1) {
                    continue;
                }
                let vtype = vi.1;
                let mut used = pull_varattnos(ptr::null_mut(), rrel.0.cast(), rrel.6)?;
                let nri = list_len(rrel.1.cast());
                for j in 0..nri {
                    let ri = list_nth_ptr(rrel.1.cast(), j);
                    let rri = pg::pseudoconstant(ri);
                    used = pull_varattnos(used.cast(), rri.0.cast(), rrel.6)?;
                }
                let rem = {
                    let cp = pg::bms_copy(used.cast())?;
                    pg::bms_del_member(cp, k0 - FIRST_LOW_INVALID_ATTNO)?
                };
                if !pg::bms_is_empty(rem.cast()) {
                    add_pair_paths(AddPairPathsArgs {
                        root,
                        rel,
                        rel_r: &rrel,
                        ii,
                        ii_r: &rii,
                        gvar: var.cast(),
                        gvtype: vtype,
                        used_in: used,
                        added: &mut added,
                    })?;
                    continue;
                }
                let opclass = pg::scan_default_btree_opclass(vtype)?;
                if opclass == 0 {
                    continue;
                }
                let opfamily = pg::get_opclass_family(opclass)?;
                let rcl =
                    pg::copy_index(ii.cast(), c"sift_ordered_scan".as_ptr().cast_mut().cast())?;
                let oi = rcl;
                for d in 0..2 {
                    let dir = if d == 0 { 1 } else { -1 };
                    let strat = if d == 0 { BT_LESS } else { BT_GREATER };
                    let opno = pg::get_opfamily_member(opfamily, vtype, strat)?;
                    if opno == 0 {
                        continue;
                    }
                    let rpk = pg::build_expression_pathkey(root, var, opno, rrel.4.cast())?;
                    let rtr = pg::truncate_pathkeys(root, rel, rpk.cast())?;
                    if !rtr.is_null() {
                        let rcp = pg::index_path(
                            root,
                            oi,
                            core::ptr::null_mut(),
                            core::ptr::null_mut(),
                            core::ptr::null_mut(),
                            rtr.cast(),
                            dir,
                            true,
                            core::ptr::null_mut(),
                            1.0,
                        )?;
                        added = pg::scan_lappend(added.cast(), rcp.cast())?.cast();
                    }
                }
            }
            let nadd = list_len(added.cast());
            for i in 0..nadd {
                let p = list_nth_ptr(added.cast(), i);
                pg::add_path(rel, p.cast())?;
            }
            Ok(())
        })();
        status_from_res(res, err)
    }
}
unsafe fn probe_loops(root_r: &pg::PlannerInfo, outer: *mut c_void) -> f64 {
    let mut loops = 0.0f64;
    let sra = root_r.1.cast::<*mut c_void>();
    let mut x = -1;
    loop {
        x = unsafe { bms_next(outer.cast(), x) };
        if x < 0 {
            break;
        }
        let o = unsafe { *sra.add(x as usize) };
        if !o.is_null() {
            let ro = unsafe { pg::scan_relation_info(o.cast(), false, core::ptr::null_mut()) };
            if ro.7 == RELOPT_BASEREL as i32 {
                loops = if loops == 0.0 {
                    ro.10
                } else {
                    loops.min(ro.10)
                };
            }
        }
    }
    loops.max(1.0)
}
unsafe fn add_address_paths(
    root: *mut HostPlannerInfo,
    rel: *mut HostRel,
) -> Result<(), SiftError> {
    let env = cost_env();
    let rroot = unsafe { pg::query_info(root) };
    let rrel = unsafe { pg::scan_relation_info(rel.cast(), false, core::ptr::null_mut()) };
    let mut added = ptr::null_mut();
    let np = unsafe { list_len(rrel.3.cast()) };
    for i in 0..np {
        let p = unsafe { list_nth_ptr(rrel.3.cast(), i) };
        let ni = unsafe { node_inspect(p.cast()) };
        if ni.0 != TAG_INDEX_PATH {
            continue;
        }
        let rip = unsafe { pg::path_info(p.cast()) };
        if !rip.7 || rip.1.is_null() || !rip.2.is_null() {
            continue;
        }
        let rii = unsafe { pg::index_info(rip.0, false, false) };
        if rii.8 != env.col_am_oid {
            continue;
        }
        let loops = unsafe { probe_loops(&rroot, rip.5.cast()) };
        let rbp = unsafe {
            pg::index_path(
                root,
                rip.0,
                rip.1.cast(),
                rip.2,
                rip.3,
                rip.4.cast(),
                rip.8,
                false,
                rip.5,
                loops,
            )
        }?;
        let bp = rbp;
        let rbp_i = unsafe { pg::path_info(bp) };
        if rbp_i.9 >= rip.9 {
            continue;
        }
        added = unsafe { pg::scan_lappend(added, bp.cast()) }?;
        let req_outer = unsafe { pg::bms_union(rrel.5, rbp_i.5) }?;
        let rbh = unsafe { pg::bitmap_heap_path(root, rel, bp.cast(), req_outer) }?;
        added = unsafe { pg::scan_lappend(added, rbh.cast()) }?;
    }
    let nadd = unsafe { list_len(added.cast()) };
    for i in 0..nadd {
        let p = unsafe { list_nth_ptr(added.cast(), i) };
        unsafe { pg::add_path(rel, p.cast()) }?;
    }
    Ok(())
}
fn index_holds_columns_read(
    root_r: &pg::PlannerInfo,
    ii_r: &pg::IndexInfo,
    relid: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let mut used = pull_varattnos(ptr::null_mut(), root_r.2.cast(), relid)?;
        used = pull_varattnos(used.cast(), root_r.3.cast(), relid)?;
        used = pull_varattnos(used.cast(), root_r.4.cast(), relid)?;
        let (ncols, keys, mut x) = (ii_r.10 as usize, ii_r.3, -1);
        loop {
            x = bms_next(used.cast(), x);
            if x < 0 {
                break;
            }
            let (attno, mut held) = (x + FIRST_LOW_INVALID_ATTNO, false);
            for i in 0..ncols {
                if *keys.add(i) == attno {
                    held = true;
                    break;
                }
            }
            if !held {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
unsafe fn point_lookup_qual(
    qual: *mut sift_abi::PgNode,
    ii_r: &pg::IndexInfo,
    rel_r: &pg::RelationInfo,
    heapid: u32,
    tid_cols: *const c_char,
    ord_cols: *const c_char,
) -> Result<bool, SiftError> {
    let qi = unsafe { node_inspect(qual.cast()) };
    let tag = qi.0;
    let (opno, args) = if tag == TAG_OPER_EXPR && unsafe { list_len(qi.3.cast()) } == 2 {
        (qi.1, qi.3)
    } else if tag == TAG_SAO_EXPR && qi.4 {
        (qi.1, qi.3)
    } else {
        return Ok(false);
    };
    let rnm = unsafe { pg::operator_name(opno) }?;
    if rnm.is_null() || unsafe { CStr::from_ptr(rnm.cast()) }.to_bytes() != b"=" {
        return Ok(false);
    }
    let mut l = unsafe { list_nth_ptr(args.cast(), 0) };
    let mut r = unsafe { list_nth_ptr(args.cast(), 1) };
    if tag == TAG_OPER_EXPR
        && unsafe { node_inspect(r.cast()).0 } == TAG_VAR
        && unsafe { node_inspect(l.cast()).0 } == TAG_CONST
    {
        core::mem::swap(&mut l, &mut r);
    }
    loop {
        let li = unsafe { node_inspect(l.cast()) };
        if li.0 == TAG_RELABEL {
            l = li.3;
        } else {
            break;
        }
    }
    let li = unsafe { node_inspect(l.cast()) };
    let ri = unsafe { node_inspect(r.cast()) };
    if li.0 != TAG_VAR || ri.0 != TAG_CONST {
        return Ok(false);
    }
    let (varno, varattno, varlevelsup) = (li.7 as u32, li.8 as i16, li.9);
    if varno != rel_r.6 || varlevelsup != 0 || ri.4 {
        return Ok(false);
    }
    let mut keys = 1.0f64;
    if tag == TAG_SAO_EXPR {
        let ra = unsafe { pg::datum_get_array_type_p(ri.6, false) }?;
        keys = f64::from(ra.3);
        if keys > 512.0 {
            return Ok(false);
        }
    }
    let mut ran =
        pg_leaf!(RootFormat; i32s_0: 1, u32s_0: heapid, i32s_2: i32::from(varattno), b0: true);
    unsafe { ran.try_call()? };
    let colname = ran.p1.cast::<c_char>();
    if colname.is_null() {
        return Ok(false);
    }
    let nk = ii_r.9 as usize;
    let ikeys = ii_r.3;
    for i in 0..nk {
        if unsafe { *ikeys.add(i) } == i32::from(varattno) {
            if !unsafe { sift_col_list_has(tid_cols, colname) }
                && !unsafe { sift_col_list_has(ord_cols, colname) }
            {
                return Ok(false);
            }
            let rst = unsafe {
                pg_leaf!(RootCatalog; i32s_0: i32::from(varattno), u32s_0: heapid).try_run()?
            };
            if !rst.b1 {
                return Ok(false);
            }
            let distinct = rst.f64s_0;
            let per_key = if distinct < 0.0 {
                1.0 / -distinct
            } else {
                rel_r.9 / distinct.max(1.0)
            };
            return Ok(per_key <= 16.0 && keys * per_key <= 1024.0);
        }
    }
    Ok(false)
}
unsafe fn point_lookup_only(
    root: *mut HostPlannerInfo,
    root_r: &pg::PlannerInfo,
    ii_r: &pg::IndexInfo,
    rel_r: &pg::RelationInfo,
) -> Result<bool, SiftError> {
    unsafe {
        if root_r.3.is_null() || root_r.5.is_null() || list_len(root_r.6.cast()) != 1 || !root_r.9 {
            return Ok(false);
        }
        let idx = index_open(ii_r.7, ACCESS_SHARE_LOCK)?;
        let res = (|| -> Result<bool, SiftError> {
            let tid_cols = pstrdup(opt_str(idx, 1))?;
            let ord_raw = opt_str(idx, 11);
            let ord_cols = pstrdup(if ord_raw.is_null() {
                c"".as_ptr()
            } else {
                ord_raw
            })?;
            let _ = pg::invalidate(idx.cast());
            let qn = root_r.5;
            let qni = node_inspect(qn.cast());
            let quals = if qni.0 == TAG_BOOL_EXPR && qni.4 {
                qni.3
            } else if qni.0 == TAG_LIST {
                qn.cast()
            } else {
                pg::list_make1(qn.cast())?.cast()
            };
            let rrte = pg::planner_rt_fetch(rel_r.6, root);
            let heapid = rrte.0;
            let nq = list_len(quals.cast());
            for i in 0..nq {
                let qual = list_nth_ptr(quals.cast(), i);
                if !point_lookup_qual(qual.cast(), ii_r, rel_r, heapid, tid_cols, ord_cols)? {
                    return Ok(false);
                }
            }
            Ok(true)
        })();
        let _ = index_close(idx, NO_LOCK);
        res
    }
}
unsafe fn plain_index_for_rows_only(
    root: *mut HostPlannerInfo,
    root_r: &pg::PlannerInfo,
    ii: *mut c_void,
    ii_r: &pg::IndexInfo,
    rel_r: &pg::RelationInfo,
    env: &CostEnv,
) -> Result<(), SiftError> {
    if ii_r.8 != env.col_am_oid {
        return Ok(());
    }
    let engine = unsafe { pg::col_index_oid_engine(ii_r.7) }?;
    let agg_query = root_r.8;
    if engine == u32::from(SIFT_FORMAT_MAJOR) {
        if !agg_query && !root_r.10 {
            return Ok(());
        }
        let opc = ii_r.6.cast::<u32>();
        for i in 0..ii_r.9 as usize {
            if unsafe { *opc.add(i) } != ANYELEMENTOID {
                return Ok(());
            }
        }
        if !index_holds_columns_read(root_r, ii_r, rel_r.6)?
            || unsafe { point_lookup_only(root, root_r, ii_r, rel_r)? }
        {
            return Ok(());
        }
        let _ = unsafe { pg::index_info(ii.cast(), true, true) };
    } else if engine == SIFT_FORMAT2_MAJOR as u32
        && env.enable_agg
        && agg_query
        && !root_r.11
        && unsafe { pg::agg_rel_security_ok(root, ii_r.0) }?
        && !unsafe { pg::contain_volatile_functions(root_r.5) }?
        && !unsafe { pg::agg_unplanned_node_may_raise(root_r.3.cast()) }?
        && !unsafe { pg::agg_unplanned_node_may_raise(root_r.2.cast()) }?
        && index_holds_columns_read(root_r, ii_r, rel_r.6)?
    {
        let _ = unsafe { pg::index_info(ii.cast(), true, false) };
    }
    Ok(())
}
pub(crate) unsafe fn adjust_indexes_impl(
    root: *mut HostPlannerInfo,
    rel: *mut HostRel,
) -> Result<(), SiftError> {
    let env = cost_env();
    let rroot = unsafe { pg::query_info(root) };
    let rrel = unsafe { pg::scan_relation_info(rel.cast(), false, core::ptr::null_mut()) };
    let mut list = rrel.2;
    let mut i = 0i32;
    while i < unsafe { list_len(list.cast()) } {
        let ii = unsafe { list_nth_ptr(list.cast(), i) };
        let rii = unsafe { pg::index_info(ii.cast(), false, false) };
        if rii.8 == env.col_am_oid {
            if !rii.12 {
                let idx = unsafe { index_open(rii.7, NO_LOCK)? };
                let jres = unsafe { is_scope_journal_rel(idx) };
                let _ = unsafe { index_close(idx, NO_LOCK) };
                if jres? {
                    list = unsafe { pg::list_delete_nth_cell(list, i) }?;
                    let _ = unsafe { pg::scan_relation_info(rel.cast(), true, list.cast()) };
                    continue;
                }
            }
            unsafe { plain_index_for_rows_only(root, &rroot, ii, &rii, &rrel, &env)? };
            if !env.enable_col_scan {
                let _ = unsafe { pg::index_info(ii.cast(), true, true) };
            }
        }
        i += 1;
    }
    Ok(())
}
pub(crate) unsafe fn set_rel_pathlist_impl(
    root: *mut HostPlannerInfo,
    rel: *mut HostRel,
) -> Result<(), SiftError> {
    unsafe {
        add_address_paths(root, rel)?;
        let mut eb = SiftErrBuf::default();
        let st = add_ordered_paths_pg_try(root, rel, &mut eb);
        check_host_st(st, &eb)
    }
}
pub(crate) fn scan_init_pg() {
    unsafe {
        {
            let _ = pg::col_scan_install();
        }
    };
}
pub unsafe extern "C" fn sift_col_amcostestimate(
    root: *mut HostPlannerInfo,
    path: *mut sift_abi::handles::IndexPath,
    loop_count: f64,
    startup: *mut f64,
    total: *mut f64,
    sel: *mut f64,
    corr: *mut f64,
    pages: *mut f64,
) {
    unsafe {
        let rp = pg::path_info(path.cast());
        let rii = pg::index_info(rp.0, false, false);
        let mut ctx: CErrCtx = core::mem::zeroed();
        sift_errctx_push(&mut ctx, rii.7);
        pg_global::result(|| {
            sift_rs_col_amcostestimate(SiftRsColAmcostestimateArgs {
                root,
                path: path.cast(),
                loop_count,
                startup,
                total,
                sel,
                corr,
                pages,
            })
        });
        sift_errctx_pop(&mut ctx);
    }
}
unsafe fn inherited_relation(root: *mut HostPlannerInfo, relid: u32) -> bool {
    let rrte = unsafe { pg::planner_rt_fetch(relid, root) };
    rrte.1
}
