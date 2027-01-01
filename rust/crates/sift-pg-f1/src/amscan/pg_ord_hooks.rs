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
use crate::abi::pg_req::F1A_TAG_SAO_EXPR as TAG_SAO_EXPR;
use crate::abi::pg_req::F1A_TAG_VAR as TAG_VAR;
use crate::abi::pg_req::{RootCatalog, RootFormat, RootOptions};
use crate::amscan::cost_ranges::sift_rs_col_amcostestimate;
use crate::amscan::ordered::sift_col_ordered_type;
use crate::amscan::pg_cost_paths::{
    CostEnv, cost_env, is_scope_journal_rel, node_inspect, pull_varattnos, scope_journal_managed,
};
use crate::consts::{BT_EQUAL, BT_GREATER, BT_LESS};
use crate::host::{sift_errctx_pop, sift_errctx_push};
use crate::keycols::list_has_str;
use crate::leaf::pg;
use crate::root::pg_callbacks::{list_pair, opt_str, pstrdup};
use crate::root::rel_cache::leaf_cache_entry;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostPlannerInfo, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel};
use sift_pg_base::pg_leaf;
fn column_not_null(relid: u32, attno: i32) -> Result<bool, SiftError> {
    let r = unsafe { pg_leaf!(RootCatalog; i32s_0: attno, u32s_0: relid, b3: true).try_run()? };
    Ok(r.b1 && r.b2)
}
fn ordered_pair_mode(indexoid: u32, tuples: f64) -> Result<bool, SiftError> {
    unsafe {
        let irel = OpenRel::<IndexRel>::open(indexoid, LockMode::ACCESS_SHARE)?.locked_to_commit();
        let (ls, _, _, _) = leaf_cache_entry(&irel, None)?;
        let rcr = pg_leaf!(RootOptions; i32s_0: 2, p0: irel.as_ptr()).try_run()?;
        let first = rcr.p7.cast::<c_int>();
        let (f1, f2) = (*first.add(1), *first.add(2));
        let ok = if !ls.is_null() && f1 >= 0 && f2 >= 0 {
            let s2 = &*ls.add(f2 as usize);
            s2.gord_gcol == f1 && s2.gord_grp_rows >= tuples.max(1.0) * 0.95 && s2.gord_compact_blocks <= 0.0
        } else {
            false
        };
        Ok(ok)
    }
}
unsafe fn group_equality(
    rel_r: &pg::RelationInfo,
    gvar: *mut c_void,
    gvtype: u32,
    gfam: u32,
) -> Result<*mut c_void, SiftError> {
    let eq_op = unsafe { pg::get_opfamily_member(gfam, gvtype, BT_EQUAL) }?;
    for ri in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(rel_r.1.cast()) } {
        let rri = unsafe { pg::pseudoconstant(&*ri.cast()) };
        let ci = unsafe {
            node_inspect(sift_pg_base::pg::borrow::PgRef::from_raw(
                rri.0.map_or(core::ptr::null_mut(), |n| n.as_ptr()).cast(),
            ))
        };
        if ci.0 != TAG_OPER_EXPR || rri.2 || !unsafe { pg::bms_equal(rri.1.as_ptr().cast(), rel_r.4) } {
            continue;
        }
        if ci.args().len() != 2 || ci.1 != eq_op {
            continue;
        }
        let (a0, a1) = list_pair(ci.args());
        if !unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::equal(a0.cast(), gvar.cast())) }? {
            continue;
        }
        if unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::exprType(a1.cast())) }? == gvtype
            && !unsafe {
                sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::externs::contain_vars_of_level(a1.cast(), 0))
            }?
            && !unsafe {
                sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::contain_volatile_functions(a1.cast()))
            }?
        {
            return Ok(ri);
        }
    }
    Ok(ptr::null_mut())
}
#[allow(clippy::too_many_arguments)]
unsafe fn add_pair_paths(
    root: *mut HostPlannerInfo,
    rel: &HostRel,
    rel_r: &pg::RelationInfo,
    ii: *mut c_void,
    ii_r: &pg::IndexInfo,
    gvar: *mut c_void,
    gvtype: u32,
    used_in: *mut c_void,
    added: &mut *mut c_void,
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
        let te1 = crate::pg::list_nth::<sift_abi::PgNode>(ii_r.1.cast(), 1).unwrap_or(core::ptr::null_mut());
        let rte1 = pg::resname(&*te1.cast());
        let kvar = rte1.0.map_or(core::ptr::null_mut(), |n| n.as_ptr());
        let kvi = node_inspect(sift_pg_base::pg::borrow::PgRef::from_raw(kvar.cast()));
        if kvi.0 != TAG_VAR || !sift_col_ordered_type(kvi.1) {
            return Ok(());
        }
        let kvtype = kvi.1;
        let mut used = sift_pg_base::pg::pg_try_call(|| sift_pg_agg_exec::shared::externs::bms_copy(used_in.cast()))?;
        used = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_exec::shared::externs::bms_del_member(used, k0 - FIRST_LOW_INVALID_ATTNO)
        })?;
        used = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_exec::shared::externs::bms_del_member(used, k1 - FIRST_LOW_INVALID_ATTNO)
        })?;
        if !sift_pg_base::pg::ast::bms_is_empty(used.cast()) {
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
        let clauses = if !eq.is_null() { pg::create_path(eq.cast())? } else { ptr::null_mut() };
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
                pg::build_expression_pathkey(root, kvar, kop, rel_r.4.cast())?
            } else {
                let rpk = pg::build_expression_pathkey(root, gvar.cast(), gop, rel_r.4.cast())?;
                let mut p1 = rpk;
                if !p1.is_null() {
                    let rpk2 = pg::build_expression_pathkey(root, kvar, kop, rel_r.4.cast())?;
                    p1 = sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::list_concat(p1, rpk2))?;
                }
                p1
            };
            let rtr = pg::truncate_pathkeys(root, rel.as_ptr(), pk.cast())?;
            pk = rtr;
            if pk.is_null() {
                continue;
            }
            if oi.is_null() {
                let rrte = pg::planner_rt_fetch(rel_r.6, root);
                if !column_not_null(rrte.0, k0)? || !ordered_pair_mode(ii_r.7, rel_r.9)? {
                    return Ok(());
                }
                let rcl = pg::copy_index(ii.cast(), c"sift_ordered_pair_scan".as_ptr().cast())?;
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
            *added = sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::lappend((*added).cast(), rcp.cast()))?
                .cast();
        }
        Ok(())
    }
}
pub(crate) unsafe fn add_ordered_paths_pg_try(root: *mut HostPlannerInfo, rel: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let env = cost_env();
        let rrel = pg::scan_relation_info(rel.as_ptr().cast(), false, core::ptr::null_mut());
        let inherited = inherited_relation(root, rrel.6);
        if inherited || !pg::has_useful_pathkeys(root, rel.as_ptr().cast())? {
            return Ok(());
        }
        let mut added = ptr::null_mut();
        for ii in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(rrel.2.cast()) {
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
            let te0 = crate::pg::list_nth::<sift_abi::PgNode>(rii.1.cast(), 0).unwrap_or(core::ptr::null_mut());
            let rte0 = pg::resname(&*te0.cast());
            let var = rte0.0.map_or(core::ptr::null_mut(), |n| n.as_ptr());
            let vi = node_inspect(sift_pg_base::pg::borrow::PgRef::from_raw(var.cast()));
            if vi.0 != TAG_VAR || !sift_col_ordered_type(vi.1) {
                continue;
            }
            let vtype = vi.1;
            let mut used = pull_varattnos(ptr::null_mut(), rrel.0.cast(), rrel.6)?;
            for ri in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(rrel.1.cast()) {
                let rri = pg::pseudoconstant(&*ri.cast());
                used = pull_varattnos(used.cast(), rri.0.map_or(core::ptr::null_mut(), |n| n.as_ptr()).cast(), rrel.6)?;
            }
            let rem = {
                let cp = sift_pg_base::pg::pg_try_call(|| sift_pg_agg_exec::shared::externs::bms_copy(used.cast()))?;
                sift_pg_base::pg::pg_try_call(|| {
                    sift_pg_agg_exec::shared::externs::bms_del_member(cp, k0 - FIRST_LOW_INVALID_ATTNO)
                })?
            };
            if !sift_pg_base::pg::ast::bms_is_empty(rem.cast()) {
                add_pair_paths(root, rel, &rrel, ii, &rii, var.cast(), vtype, used, &mut added)?;
                continue;
            }
            let opclass = pg::scan_default_btree_opclass(vtype)?;
            if opclass == 0 {
                continue;
            }
            let opfamily = pg::get_opclass_family(opclass)?;
            let rcl = pg::copy_index(ii.cast(), c"sift_ordered_scan".as_ptr().cast())?;
            let oi = rcl;
            for d in 0..2 {
                let dir = if d == 0 { 1 } else { -1 };
                let strat = if d == 0 { BT_LESS } else { BT_GREATER };
                let opno = pg::get_opfamily_member(opfamily, vtype, strat)?;
                if opno == 0 {
                    continue;
                }
                let rpk = pg::build_expression_pathkey(root, var, opno, rrel.4.cast())?;
                let rtr = pg::truncate_pathkeys(root, rel.as_ptr(), rpk.cast())?;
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
                    added =
                        sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::lappend(added.cast(), rcp.cast()))?
                            .cast();
                }
            }
        }
        for p in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(added.cast()) {
            sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::add_path(rel.as_ptr().cast(), p.cast()))?;
        }
        Ok(())
    }
}
unsafe fn probe_loops(root_r: &pg::F1PlannerInfo<'_>, outer: sift_pg_base::pg::borrow::PgSet<'_>) -> f64 {
    let mut loops = 0.0f64;
    let sra =
        unsafe { sift_pg_base::sys::pg_planner_rels(core::ptr::from_ref(root_r.root).cast()).cast::<*mut c_void>() };
    for x in outer {
        let o = unsafe { *sra.add(x as usize) };
        if !o.is_null() {
            let ro = unsafe { pg::scan_relation_info(o.cast(), false, core::ptr::null_mut()) };
            if ro.7 == RELOPT_BASEREL as i32 {
                loops = if loops == 0.0 { ro.10 } else { loops.min(ro.10) };
            }
        }
    }
    loops.max(1.0)
}
unsafe fn add_address_paths(root: *mut HostPlannerInfo, rel: &HostRel) -> Result<(), SiftError> {
    let env = cost_env();
    let rroot = unsafe { pg::query_info(&*root) };
    let rrel = unsafe { pg::scan_relation_info(rel.as_ptr().cast(), false, core::ptr::null_mut()) };
    let mut added = ptr::null_mut();
    for p in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(rrel.3.cast()) } {
        let ni = unsafe { node_inspect(sift_pg_base::pg::borrow::PgRef::from_raw(p.cast())) };
        if ni.0 != TAG_INDEX_PATH {
            continue;
        }
        let rip = unsafe { pg::path_info(&*p.cast()) };
        if !rip.only || rip.clauses.is_empty() || !rip.order.is_empty() {
            continue;
        }
        let rii = unsafe { pg::index_info(rip.index.as_ptr(), false, false) };
        if rii.8 != env.col_am_oid {
            continue;
        }
        let loops = unsafe { probe_loops(&rroot, rip.outer) };
        let rbp = unsafe {
            pg::index_path(
                root,
                rip.index.as_ptr(),
                rip.clauses.as_ptr().cast(),
                rip.order.as_ptr().cast(),
                rip.columns.as_ptr().cast(),
                rip.keys.as_ptr().cast(),
                rip.direction,
                false,
                rip.outer.as_ptr().cast(),
                loops,
            )
        }?;
        let bp = rbp;
        let rbp_i = unsafe { pg::path_info(&*bp) };
        if rbp_i.total >= rip.total {
            continue;
        }
        added = unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::lappend(added, bp.cast())) }?;
        let req_outer = unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                sift_pg_base::pg::externs::bms_union(rrel.5.cast(), rbp_i.outer.as_ptr().cast()).cast()
            })
        }?;
        let rbh = unsafe { pg::bitmap_heap_path(root, rel.as_ptr(), bp.cast(), req_outer) }?;
        added = unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::lappend(added, rbh.cast())) }?;
    }
    for p in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(added.cast()) } {
        unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::add_path(rel.as_ptr().cast(), p.cast())) }?;
    }
    Ok(())
}
fn index_holds_columns_read(
    root_r: &pg::F1PlannerInfo<'_>,
    ii_r: &pg::IndexInfo,
    relid: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let mut used = pull_varattnos(ptr::null_mut(), root_r.targets.as_ptr().cast(), relid)?;
        used = pull_varattnos(
            used.cast(),
            root_r.join.map_or(core::ptr::null_mut(), |n| n.as_ptr()).cast::<sift_abi::PgNode>().cast(),
            relid,
        )?;
        used = pull_varattnos(
            used.cast(),
            root_r.having.map_or(core::ptr::null_mut(), |n| n.as_ptr()).cast::<sift_abi::PgNode>().cast(),
            relid,
        )?;
        let (ncols, keys) = (ii_r.10 as usize, ii_r.3);
        for x in sift_pg_base::pg::ast::bms_iter(used.cast()) {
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
    let qi = unsafe { node_inspect(sift_pg_base::pg::borrow::PgRef::from_raw(qual.cast())) };
    let tag = qi.0;
    if !(tag == TAG_OPER_EXPR && qi.args().len() == 2 || tag == TAG_SAO_EXPR && qi.4) {
        return Ok(false);
    }
    let (opno, args) = (qi.1, qi.args().as_ptr());
    let rnm = unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_agg_exec::abi::pg_sys::get_opname(opno)) }?;
    if rnm.is_null() || unsafe { CStr::from_ptr(rnm.cast()) }.to_bytes() != b"=" {
        return Ok(false);
    }
    let (mut l, mut r) = unsafe { list_pair(sift_pg_base::pg::borrow::PgListRef::from_raw(args.cast())) };
    if tag == TAG_OPER_EXPR
        && unsafe { node_inspect(sift_pg_base::pg::borrow::PgRef::from_raw(r.cast())).0 } == TAG_VAR
        && unsafe { node_inspect(sift_pg_base::pg::borrow::PgRef::from_raw(l.cast())).0 } == TAG_CONST
    {
        core::mem::swap(&mut l, &mut r);
    }
    l = unsafe { sift_pg_base::pg::ast::strip_relabel(l.cast()).cast() };
    let li = unsafe { node_inspect(sift_pg_base::pg::borrow::PgRef::from_raw(l.cast())) };
    let ri = unsafe { node_inspect(sift_pg_base::pg::borrow::PgRef::from_raw(r.cast())) };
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
    let mut ran = pg_leaf!(RootFormat; i32s_0: 1, u32s_0: heapid, i32s_2: i32::from(varattno), b0: true);
    unsafe { ran.try_call()? };
    let colname = ran.p1.cast::<c_char>();
    if colname.is_null() {
        return Ok(false);
    }
    let nk = ii_r.9 as usize;
    let ikeys = ii_r.3;
    for i in 0..nk {
        if unsafe { *ikeys.add(i) } == i32::from(varattno) {
            let name = unsafe { sift_pg_base::guard::cstr_or_empty(colname) };
            if ![tid_cols, ord_cols]
                .into_iter()
                .any(|p| !p.is_null() && unsafe { list_has_str(sift_pg_base::guard::cstr_or_empty(p), name) })
            {
                return Ok(false);
            }
            let rst = unsafe { pg_leaf!(RootCatalog; i32s_0: i32::from(varattno), u32s_0: heapid).try_run()? };
            if !rst.b1 {
                return Ok(false);
            }
            let distinct = rst.f64s_0;
            let per_key = if distinct < 0.0 { 1.0 / -distinct } else { rel_r.9 / distinct.max(1.0) };
            return Ok(per_key <= 16.0 && keys * per_key <= 1024.0);
        }
    }
    Ok(false)
}
unsafe fn point_lookup_only(
    root: *mut HostPlannerInfo,
    root_r: &pg::F1PlannerInfo<'_>,
    ii_r: &pg::IndexInfo,
    rel_r: &pg::RelationInfo,
) -> Result<bool, SiftError> {
    unsafe {
        if root_r.join.is_none() || root_r.quals.is_none() || root_r.from.len() != 1 || !root_r.simple_order {
            return Ok(false);
        }
        let idx = OpenRel::<IndexRel>::open(ii_r.7, LockMode::ACCESS_SHARE)?.locked_to_commit();
        let tid_cols = pstrdup(core::ffi::CStr::from_ptr(opt_str(&idx, 1)))?;
        let ord_raw = opt_str(&idx, 11);
        let ord_cols = pstrdup(if ord_raw.is_null() { c"" } else { core::ffi::CStr::from_ptr(ord_raw) })?;
        let _ = pg::invalidate(idx.as_ptr().cast());
        let qn = root_r.quals.map_or(core::ptr::null_mut(), |n| n.as_ptr()).cast::<sift_abi::PgNode>();
        let qni = node_inspect(root_r.quals);
        let quals = if qni.0 == TAG_BOOL_EXPR && qni.4 {
            qni.args().as_ptr()
        } else if qni.0 == TAG_LIST {
            qn.cast()
        } else {
            sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::lappend(core::ptr::null_mut(), qn.cast()))?
                .cast()
        };
        let rrte = pg::planner_rt_fetch(rel_r.6, root);
        let heapid = rrte.0;
        for qual in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(quals.cast()) {
            if !point_lookup_qual(qual.cast(), ii_r, rel_r, heapid, tid_cols, ord_cols)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
unsafe fn plain_index_for_rows_only(
    root: *mut HostPlannerInfo,
    root_r: &pg::F1PlannerInfo<'_>,
    ii: *mut c_void,
    ii_r: &pg::IndexInfo,
    rel_r: &pg::RelationInfo,
    env: &CostEnv,
) -> Result<(), SiftError> {
    if ii_r.8 != env.col_am_oid {
        return Ok(());
    }
    let engine = unsafe { pg::col_index_oid_engine(ii_r.7) }?;
    let agg_query = root_r.aggregates;
    if engine == u32::from(SIFT_FORMAT_MAJOR) {
        if !agg_query && !root_r.topn {
            return Ok(());
        }
        let opc = ii_r.6.cast::<u32>();
        for i in 0..ii_r.9 as usize {
            if unsafe { *opc.add(i) } != ANYELEMENTOID {
                return Ok(());
            }
        }
        if !index_holds_columns_read(root_r, ii_r, rel_r.6)? || unsafe { point_lookup_only(root, root_r, ii_r, rel_r)? }
        {
            return Ok(());
        }
        let _ = unsafe { pg::index_info(ii.cast(), true, true) };
    } else if engine == SIFT_FORMAT2_MAJOR as u32
        && env.enable_agg
        && agg_query
        && !root_r.subquery_or_rls
        && unsafe { pg::agg_rel_security_ok(root, ii_r.0) }?
        && !unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                sift_pg_base::pg::server::contain_volatile_functions(
                    root_r.quals.map_or(core::ptr::null_mut(), |n| n.as_ptr()).cast::<sift_abi::PgNode>(),
                )
            })
        }?
        && !unsafe {
            pg::agg_unplanned_node_may_raise(
                root_r.join.map_or(core::ptr::null_mut(), |n| n.as_ptr()).cast::<sift_abi::PgNode>().cast(),
            )
        }?
        && !unsafe { pg::agg_unplanned_node_may_raise(root_r.targets.as_ptr().cast()) }?
        && index_holds_columns_read(root_r, ii_r, rel_r.6)?
    {
        let _ = unsafe { pg::index_info(ii.cast(), true, false) };
    }
    Ok(())
}
pub(crate) unsafe fn adjust_indexes_impl(root: *mut HostPlannerInfo, rel: &HostRel) -> Result<(), SiftError> {
    let env = cost_env();
    let rroot = unsafe { pg::query_info(&*root) };
    let rrel = unsafe { pg::scan_relation_info(rel.as_ptr().cast(), false, core::ptr::null_mut()) };
    let mut list = rrel.2;
    let mut i = 0i32;
    loop {
        let Some(ii) = (unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(list.cast()).nth(i as usize) }) else {
            break;
        };
        let rii = unsafe { pg::index_info(ii.cast(), false, false) };
        if rii.8 == env.col_am_oid {
            if !rii.12 {
                let idx = OpenRel::<IndexRel>::open(rii.7, LockMode::NO_LOCK)?;
                let jres = unsafe { is_scope_journal_rel(&idx) };
                drop(idx);
                if jres? {
                    list = unsafe {
                        sift_pg_base::pg::pg_try_call(|| {
                            sift_pg_base::pg::externs::list_delete_nth_cell(list.cast(), i).cast()
                        })
                    }?;
                    let _ = unsafe { pg::scan_relation_info(rel.as_ptr().cast(), true, list.cast()) };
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
pub(crate) unsafe fn set_rel_pathlist_impl(root: *mut HostPlannerInfo, rel: &HostRel) -> Result<(), SiftError> {
    unsafe {
        add_address_paths(root, rel)?;
        add_ordered_paths_pg_try(root, rel)
    }
}
pub(crate) fn scan_init_pg() {
    unsafe {
        let _ = pg::col_scan_install();
    };
}
pub unsafe extern "C" fn sift_col_amcostestimate(
    root: *mut HostPlannerInfo,
    path: *mut sift_pg_base::sys::pg::IndexPath,
    loop_count: f64,
    startup: *mut f64,
    total: *mut f64,
    sel: *mut f64,
    corr: *mut f64,
    pages: *mut f64,
) {
    unsafe {
        let rp = pg::path_info(&*path.cast());
        let rii = pg::index_info(rp.index.as_ptr(), false, false);
        let mut ctx: CErrCtx = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_errctx_push(&mut ctx, rii.7);
        pg_global::result(|| {
            sift_rs_col_amcostestimate(root, path.cast(), loop_count, startup, total, sel, corr, pages)
        });
        sift_errctx_pop(&mut ctx);
    }
}
unsafe fn inherited_relation(root: *mut HostPlannerInfo, relid: u32) -> bool {
    let rrte = unsafe { pg::planner_rt_fetch(relid, root) };
    rrte.1
}
