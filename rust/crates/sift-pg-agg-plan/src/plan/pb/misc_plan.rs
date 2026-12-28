use super::backend;
use super::backend::query;
use super::misc::{
    HybridParCanParallelRsArgs, hybrid_par_can_parallel_rs, hybrid_par_shape_ok_rs,
    scope_memo_evict_oldest_rs, scope_memo_oldest_rs, scope_memo_publish_rs, slice_cuts_rs,
    text_qual_of_rs,
};
use super::{
    PB_TAG_AGG as TAG_AGG, PB_TAG_APPEND as TAG_APPEND, PB_TAG_CUSTOM_SCAN as TAG_CUSTOM_SCAN,
    PB_TAG_LIMIT as TAG_LIMIT, PB_TAG_MATERIAL as TAG_MATERIAL,
    PB_TAG_MERGE_APPEND as TAG_MERGE_APPEND, PB_TAG_SORT as TAG_SORT,
    PB_TAG_SUBQUERY_SCAN as TAG_SUBQUERY_SCAN, PB_TAG_UNIQUE as TAG_UNIQUE, TAG_BITMAP_AND,
    TAG_BITMAP_OR, TAG_GATHER, TAG_GATHER_MERGE, TAG_GROUP, TAG_INCSORT, TAG_PROJECTSET,
    TAG_RESULT, TAG_WINDOWAGG, list_len, list_nth, list_nth_oid, node_tag, pg_mcxt_delete,
    pg_mcxt_reset, pg_mcxt_switch,
};
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::consts::{TAG_CONST, TAG_VAR};
use crate::plan::host::pg;
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgList;
use sift_cost::plan_tail::date_shift;
use sift_host::SiftError;
#[inline]
fn id_check(kind: u64, ptr: *const sift_abi::PgNode) -> u64 {
    query::node_fields::sift_id_check(ptr.cast_mut(), kind)
}
pub fn is_agg_path_rs(cp: *const sift_abi::PgNode) -> bool {
    id_check(0, cp) != 0
}
pub fn is_scope_scan_rs(cs: *const sift_abi::PgNode) -> bool {
    id_check(1, cs) != 0
}
pub fn has_agg_spec_rs(cs: *const sift_abi::PgNode) -> bool {
    id_check(2, cs) != 0
}
pub fn is_agg_scan_excl_join_filter_rs(cs: *const sift_abi::PgNode) -> bool {
    id_check(3, cs) != 0
}
pub fn is_agg_family_scan_rs(cs: *const sift_abi::PgNode) -> bool {
    id_check(4, cs) != 0
}
pub fn is_agg_scan_rs(cs: *const sift_abi::PgNode) -> bool {
    id_check(5, cs) != 0
}
pub fn plan_arm_rs(cs: *const sift_abi::PgNode) -> u32 {
    id_check(6, cs) as u32
}
pub extern "C" fn sift_is_agg_path(cp: *const c_void) -> bool {
    is_agg_path_rs(cp.cast())
}
pub extern "C" fn sift_is_scope_scan(cs: *const c_void) -> bool {
    is_scope_scan_rs(cs.cast())
}
pub extern "C" fn sift_has_agg_spec(cs: *const c_void) -> bool {
    has_agg_spec_rs(cs.cast())
}
pub extern "C" fn sift_is_agg_scan_excl_join_filter(cs: *const c_void) -> bool {
    is_agg_scan_excl_join_filter_rs(cs.cast())
}
pub extern "C" fn sift_is_agg_family_scan(cs: *const c_void) -> bool {
    is_agg_family_scan_rs(cs.cast())
}
pub extern "C" fn sift_is_agg_scan(cs: *const c_void) -> bool {
    is_agg_scan_rs(cs.cast())
}
pub fn plan_top_arm_used_rs(p: *const sift_abi::PgNode, arm: u32) -> bool {
    if p.is_null() {
        return false;
    }
    let tag = node_tag(p);
    let pi = query::tail::plan_info(p.cast_mut());
    let lefttree = pi.left;
    let kids: *mut sift_abi::PgNode = if tag == TAG_CUSTOM_SCAN {
        if plan_arm_rs(p) == arm {
            return true;
        }
        if id_check(7, p) != 0 {
            return plan_top_arm_used_rs(lefttree, arm);
        }
        if !is_scope_scan_rs(p) {
            return false;
        }
        let pe = query::tail::plan_extra(p.cast_mut());
        pe.children
    } else {
        match tag {
            TAG_AGG | TAG_GROUP | TAG_SORT | TAG_INCSORT | TAG_LIMIT | TAG_RESULT
            | TAG_WINDOWAGG | TAG_PROJECTSET | TAG_UNIQUE | TAG_MATERIAL | TAG_GATHER
            | TAG_GATHER_MERGE => return plan_top_arm_used_rs(lefttree, arm),
            TAG_APPEND | TAG_MERGE_APPEND => {
                let pe = query::tail::plan_extra(p.cast_mut());
                pe.children
            }
            _ => return false,
        }
    };
    for i in 0..list_len(kids) {
        if plan_top_arm_used_rs(list_nth(kids, i), arm) {
            return true;
        }
    }
    false
}
fn push_unique_u32(v: &mut Vec<u32>, x: u32) {
    if x != 0 && !v.contains(&x) {
        v.push(x);
    }
}
fn collect_derived_scan(
    scan: *const sift_abi::PgNode,
    oids: &mut Vec<u32>,
    ams: &mut Vec<u32>,
) -> Result<(), SiftError> {
    let cat = query::catalog_oids();
    let (scope_am, preagg_am) = (cat.scope_am as u32, cat.preagg_am as u32);
    let proj_am = cat.proj_am as u32;
    let da = backend::sift_range::derived_sources(scan.cast_mut())?;
    let (proj_oid, der_preagg) = (da.projection as u32, da.preagg as u32);
    let (der_list, spec_scope) = (da.list_preagg as u32, da.summary as u32);
    let scope_oids_list = da.summaries;
    if proj_oid != 0 {
        push_unique_u32(oids, proj_oid);
        push_unique_u32(ams, proj_am);
    }
    for i in 0..list_len(scope_oids_list) {
        let oid = list_nth_oid(scope_oids_list.cast(), i);
        if oid != 0 {
            push_unique_u32(oids, oid);
            push_unique_u32(ams, scope_am);
        }
    }
    if der_preagg != 0 {
        push_unique_u32(oids, der_preagg);
        push_unique_u32(ams, preagg_am);
    }
    if der_list != 0 {
        push_unique_u32(oids, der_list);
        push_unique_u32(ams, preagg_am);
    }
    if spec_scope != 0 {
        push_unique_u32(oids, spec_scope);
        push_unique_u32(ams, scope_am);
    }
    Ok(())
}
fn collect_derived_node(
    plan: *const sift_abi::PgNode,
    subplans: *const PgList,
    scratch: *mut sift_abi::HostMemCtx,
    oids: &mut Vec<u32>,
    ams: &mut Vec<u32>,
) -> Result<(), SiftError> {
    if plan.is_null() {
        return Ok(());
    }
    let tag = node_tag(plan);
    let pi = query::tail::plan_info(plan.cast_mut());
    let (lefttree, righttree, init_plan) = (pi.left, pi.right, pi.init_plan);
    let mut kids: *mut sift_abi::PgNode = ptr::null_mut();
    if tag == TAG_CUSTOM_SCAN {
        let old = pg_mcxt_switch(scratch)?;
        let res = collect_derived_scan(plan, oids, ams);
        let _ = pg_mcxt_switch(old);
        let _ = pg_mcxt_reset(scratch);
        res?;
        let pe = query::tail::plan_extra(plan.cast_mut());
        kids = pe.children;
    } else if tag == TAG_SUBQUERY_SCAN {
        let pe = query::tail::plan_extra(plan.cast_mut());
        collect_derived_node(pe.children, subplans, scratch, oids, ams)?;
    } else if tag == TAG_APPEND
        || tag == TAG_MERGE_APPEND
        || tag == TAG_BITMAP_AND
        || tag == TAG_BITMAP_OR
    {
        let pe = query::tail::plan_extra(plan.cast_mut());
        kids = pe.children;
    }
    for i in 0..list_len(kids) {
        collect_derived_node(list_nth(kids, i), subplans, scratch, oids, ams)?;
    }
    for i in 0..list_len(init_plan) {
        let sp = list_nth(init_plan, i);
        let plan_id = query::node_fields::subplan_id(sp) as i32;
        if plan_id > 0 {
            collect_derived_node(
                list_nth(subplans.cast(), plan_id - 1),
                subplans,
                scratch,
                oids,
                ams,
            )?;
        }
    }
    collect_derived_node(lefttree, subplans, scratch, oids, ams)?;
    collect_derived_node(righttree, subplans, scratch, oids, ams)
}
pub fn stmt_collect_derived_rs(
    ps: *const sift_abi::PgNode,
) -> Result<(Vec<u32>, Vec<u32>), SiftError> {
    let scratch = pg::create_context(
        core::ptr::null_mut(),
        c"sift explain derived".as_ptr().cast_mut().cast(),
    )?;
    let mut oids = Vec::new();
    let mut ams = Vec::new();
    let psi = query::tail::pstmt_info(ps.cast_mut());
    let plan_tree = psi.plan;
    let subplans = psi.subplans;
    let res = (|| -> Result<(), SiftError> {
        collect_derived_node(plan_tree, subplans, scratch.cast(), &mut oids, &mut ams)?;
        for i in 0..list_len(subplans.cast()) {
            collect_derived_node(
                list_nth(subplans.cast(), i),
                subplans,
                scratch.cast(),
                &mut oids,
                &mut ams,
            )?;
        }
        Ok(())
    })();
    let _ = pg_mcxt_delete(scratch.cast());
    res?;
    Ok((oids, ams))
}
pub(super) fn make_date_pli_rs(
    base: *mut sift_abi::PgNode,
    shift: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let shifted = backend::run::path_properties::shift_date(base, shift)?;
    Ok(shifted)
}
pub(super) fn union_day_shifts_rs(
    exprs: *mut *mut PgList,
    narms: i32,
    shifts: *mut *mut sift_abi::PgNode,
    base_out: *mut *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let n = narms.max(0) as usize;
    let mut args = vec![0u64; n.max(1)];
    for i in 0..n {
        args[i] = (unsafe { *exprs.add(i) }) as usize as u64;
    }
    let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
    let Some((base, values)) = date_shift::union_day_shifts(&host, &args[..n])? else {
        return Ok(false);
    };
    unsafe {
        *base_out = base as *mut sift_abi::PgNode;
        for (i, value) in values.into_iter().enumerate() {
            *shifts.add(i) = value as *mut sift_abi::PgNode;
        }
    }
    Ok(true)
}
pub(super) fn place_date_shift_key_rs(
    p: *mut sift_abi::PgNode,
    out_e: *mut sift_abi::PgNode,
    group_exprs: *const PgList,
    has_var: *mut sift_abi::PgNode,
    add_var: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if out_e.is_null() {
        return Ok(false);
    }
    let tag = node_tag(out_e);
    if tag == TAG_VAR || tag == TAG_CONST {
        return Ok(false);
    }
    let context = [p, has_var, add_var];
    let _ext = PtRestHost::bind(|op, a, b, c, _, _, ints| {
        let context = context.as_ptr().cast_mut().cast();
        match op {
            1 => backend::run::path_properties::shift_plan(context),
            2 => Ok([
                backend::run::path_properties::in_date_range(
                    a as usize as *mut sift_abi::PgNode,
                    ints,
                    b as usize as *mut sift_abi::PgNode,
                    c as usize as *mut sift_abi::PgNode,
                )?,
                0,
                0,
                0,
            ]),
            3 => Ok([
                u64_p(backend::run::path_properties::append_quals(
                    a as usize as *mut sift_abi::PgNode,
                    b as usize as *mut sift_abi::PgNode,
                )?),
                0,
                0,
                0,
            ]),
            4 => Ok([
                u64::from(backend::run::path_properties::place_keys(
                    context,
                    a as *mut sift_abi::PgNode,
                    b as *mut sift_abi::PgNode,
                )?),
                0,
                0,
                0,
            ]),
            _ => unreachable!(),
        }
    });
    let host = PtRestHost::new(&_ext);
    date_shift::run_place_date_shift_key(&host, u64_p(out_e), u64_p(group_exprs.cast_mut()))
}
pub(crate) fn export_slice_cuts(
    e: *mut sift_abi::PgNode,
    h: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(slice_cuts_rs(e.cast(), h)?)
}
pub(super) fn export_hybrid_par_shape_ok(
    r: *mut sift_abi::PgNode,
    l: *mut sift_abi::HostRelOptInfo,
    t: *mut sift_abi::PgNode,
    fa: bool,
) -> Result<u64, SiftError> {
    hybrid_par_shape_ok_rs(r.cast(), l, t.cast(), fa).map(u64::from)
}
pub(crate) struct ExportHybridParCanParArgs {
    pub(crate) r: *mut sift_abi::PgNode,
    pub(crate) l: *mut sift_abi::HostRelOptInfo,
    pub(crate) ks: *mut sift_abi::PgNode,
    pub(crate) qs: *mut sift_abi::PgNode,
    pub(crate) ql: *mut sift_abi::PgNode,
    pub(crate) cl: *mut sift_abi::PgNode,
    pub(crate) dj: bool,
    pub(crate) rk: bool,
    pub(crate) k: i64,
}
pub(super) fn export_hybrid_par_can_par(
    ExportHybridParCanParArgs {
        r,
        l,
        ks,
        qs,
        ql,
        cl,
        dj,
        rk,
        k,
    }: ExportHybridParCanParArgs,
) -> Result<u64, SiftError> {
    hybrid_par_can_parallel_rs(HybridParCanParallelRsArgs {
        root: r.cast(),
        rel: l,
        disjunct: dj,
        ranked: rk,
        k,
        keyset: ks,
        queries: qs.cast(),
        quals: ql.cast(),
        clauses: cl.cast(),
    })
    .map(u64::from)
}
pub(super) fn export_text_qual_of(
    cl: *mut sift_abi::PgNode,
    q: *mut sift_abi::PgNode,
    co: *mut sift_abi::PgNode,
    ri: u32,
) -> Result<u64, SiftError> {
    Ok(u64::from(text_qual_of_rs(
        cl.cast_const().cast(),
        ri,
        q,
        co.cast(),
    )?))
}
pub(super) fn export_scope_memo_publish(
    s: *mut sift_abi::PgNode,
    cx: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(u64::from(scope_memo_publish_rs(s.cast(), cx.cast())?))
}
pub(super) fn export_scope_memo_oldest(ctx: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(scope_memo_oldest_rs(ctx)?)
}
pub(super) fn export_scope_memo_evict(ctx: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(scope_memo_evict_oldest_rs(ctx)?))
}
