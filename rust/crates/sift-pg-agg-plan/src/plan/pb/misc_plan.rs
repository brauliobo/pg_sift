use super::backend::query;
use super::misc::{slice_cuts_rs, text_qual_of_rs};
use super::{
    PB_TAG_AGG as TAG_AGG, PB_TAG_APPEND as TAG_APPEND, PB_TAG_CUSTOM_SCAN as TAG_CUSTOM_SCAN,
    PB_TAG_LIMIT as TAG_LIMIT, PB_TAG_MATERIAL as TAG_MATERIAL, PB_TAG_MERGE_APPEND as TAG_MERGE_APPEND,
    PB_TAG_SORT as TAG_SORT, PB_TAG_SUBQUERY_SCAN as TAG_SUBQUERY_SCAN, PB_TAG_UNIQUE as TAG_UNIQUE, TAG_BITMAP_AND,
    TAG_BITMAP_OR, TAG_GATHER, TAG_GATHER_MERGE, TAG_GROUP, TAG_INCSORT, TAG_PROJECTSET, TAG_RESULT, TAG_WINDOWAGG,
    backend, list_nth, node_tag, pg_mcxt_delete, pg_mcxt_reset,
};
use crate::pg::NodeOpt;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::consts::{TAG_CONST, TAG_VAR};
use crate::plan::host::client::{list_oids, list_ptrs};
use crate::plan::host::pg;
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_cost::plan_tail::date_shift;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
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
    is_agg_family_scan_rs(unsafe { PgRef::from_raw(cs.cast()) })
}
pub extern "C" fn sift_is_agg_scan(cs: *const c_void) -> bool {
    is_agg_scan_rs(cs.cast())
}
pub fn plan_top_arm_used_rs(p: *const PgNode, arm: u32) -> bool {
    if p.is_null() {
        return false;
    }
    let tag = node_tag(p);
    let pi = query::tail::plan_info(p);
    let lefttree = pi.left;
    let kids: *mut PgNode = if tag == TAG_CUSTOM_SCAN {
        if plan_arm_rs(p) == arm {
            return true;
        }
        if id_check(7, p) != 0 {
            return plan_top_arm_used_rs(lefttree, arm);
        }
        if !is_scope_scan_rs(p) {
            return false;
        }
        let pe = query::tail::plan_extra(p);
        pe.children
    } else {
        match tag {
            TAG_AGG | TAG_GROUP | TAG_SORT | TAG_INCSORT | TAG_LIMIT | TAG_RESULT | TAG_WINDOWAGG | TAG_PROJECTSET
            | TAG_UNIQUE | TAG_MATERIAL | TAG_GATHER | TAG_GATHER_MERGE => return plan_top_arm_used_rs(lefttree, arm),
            TAG_APPEND | TAG_MERGE_APPEND => {
                let pe = query::tail::plan_extra(p);
                pe.children
            }
            _ => return false,
        }
    };
    for item in list_ptrs(kids) {
        if plan_top_arm_used_rs(item, arm) {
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
fn collect_derived_scan(scan: NodeOpt<'_>, oids: &mut Vec<u32>, ams: &mut Vec<u32>) -> Result<(), SiftError> {
    let cat = query::catalog_oids();
    let (scope_am, preagg_am) = (cat.scope_am as u32, cat.preagg_am as u32);
    let proj_am = cat.proj_am as u32;
    let da = backend::sift_range::derived_sources(scan)?;
    let (proj_oid, der_preagg) = (da.projection as u32, da.preagg as u32);
    let (der_list, spec_scope) = (da.list_preagg as u32, da.summary as u32);
    let scope_oids_list = da.summaries;
    if proj_oid != 0 {
        push_unique_u32(oids, proj_oid);
        push_unique_u32(ams, proj_am);
    }
    for oid in list_oids(scope_oids_list) {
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
    plan: *const PgNode,
    subplans: *const PgList,
    scratch: McxtRef<'_>,
    oids: &mut Vec<u32>,
    ams: &mut Vec<u32>,
) -> Result<(), SiftError> {
    if plan.is_null() {
        return Ok(());
    }
    let tag = node_tag(plan);
    let pi = query::tail::plan_info(plan);
    let (lefttree, righttree, init_plan) = (pi.left, pi.right, pi.init_plan);
    let mut kids: *mut PgNode = ptr::null_mut();
    if tag == TAG_CUSTOM_SCAN {
        let result = scratch.switch(|| collect_derived_scan(unsafe { PgRef::from_raw(plan) }, oids, ams));
        let _ = pg_mcxt_reset(scratch.as_ptr());
        result?;
        let pe = query::tail::plan_extra(plan);
        kids = pe.children;
    } else if tag == TAG_SUBQUERY_SCAN {
        let pe = query::tail::plan_extra(plan);
        collect_derived_node(pe.children, subplans, scratch, oids, ams)?;
    } else if tag == TAG_APPEND || tag == TAG_MERGE_APPEND || tag == TAG_BITMAP_AND || tag == TAG_BITMAP_OR {
        let pe = query::tail::plan_extra(plan);
        kids = pe.children;
    }
    for item in list_ptrs(kids) {
        collect_derived_node(item, subplans, scratch, oids, ams)?;
    }
    for sp in list_ptrs(init_plan) {
        let plan_id = query::node_fields::subplan_id(sp) as i32;
        if plan_id > 0 {
            collect_derived_node(list_nth(subplans.cast(), plan_id - 1), subplans, scratch, oids, ams)?;
        }
    }
    collect_derived_node(lefttree, subplans, scratch, oids, ams)?;
    collect_derived_node(righttree, subplans, scratch, oids, ams)
}
pub fn stmt_collect_derived_rs(ps: *const PgNode) -> Result<(Vec<u32>, Vec<u32>), SiftError> {
    let raw = pg::create_context(ptr::null_mut(), c"sift explain derived".as_ptr().cast())?;
    let scratch = unsafe { McxtRef::from_raw(raw.cast()) };
    let info = query::tail::pstmt_info(ps);
    let result = (|| {
        let (mut oids, mut ams) = (Vec::new(), Vec::new());
        collect_derived_node(info.plan, info.subplans, scratch, &mut oids, &mut ams)?;
        for item in list_ptrs(info.subplans.cast()) {
            collect_derived_node(item, info.subplans, scratch, &mut oids, &mut ams)?;
        }
        Ok((oids, ams))
    })();
    let _ = pg_mcxt_delete(scratch.as_ptr());
    result
}
pub(super) fn make_date_pli_rs(base: NodeOpt<'_>, shift: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    backend::run::path_properties::shift_date(base, shift)
}
pub(super) fn union_day_shifts_rs(
    exprs: *mut *mut PgList,
    narms: i32,
    shifts: *mut *mut PgNode,
    base_out: *mut *mut PgNode,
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
        *base_out = base as *mut PgNode;
        for (i, value) in values.into_iter().enumerate() {
            *shifts.add(i) = value as *mut PgNode;
        }
    }
    Ok(true)
}
pub(super) fn place_date_shift_key_rs(
    p: *mut PgNode,
    out_e: *mut PgNode,
    group_exprs: *const PgList,
    has_var: *mut PgNode,
    add_var: *mut PgNode,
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
        let context = context.as_ptr() as *mut PgNode;
        match op {
            1 => backend::run::path_properties::shift_plan(context),
            2 => Ok([
                backend::run::path_properties::in_date_range(
                    crate::pg::node_ptr(a),
                    ints,
                    crate::pg::node_ptr(b),
                    crate::pg::node_ptr(c),
                )?,
                0,
                0,
                0,
            ]),
            3 => Ok([
                u64_p(backend::run::path_properties::append_quals(crate::pg::node_ptr(a), crate::pg::node_ptr(b))?),
                0,
                0,
                0,
            ]),
            4 => Ok([
                u64::from(backend::run::path_properties::place_keys(context, a as *mut PgNode, b as *mut PgNode)?),
                0,
                0,
                0,
            ]),
            _ => Err(SiftError::invariant("invalid PtRestHost op")),
        }
    });
    let host = PtRestHost::new(&_ext);
    date_shift::run_place_date_shift_key(&host, u64_p(out_e), u64_p(group_exprs))
}
fn id_check(kind: u64, ptr: *const PgNode) -> u64 {
    query::node_fields::sift_id_check(unsafe { PgRef::from_raw(ptr.cast_mut()) }, kind)
}
pub fn is_agg_path_rs(cp: *const PgNode) -> bool {
    id_check(0, cp) != 0
}
pub fn is_scope_scan_rs(cs: *const PgNode) -> bool {
    id_check(1, cs) != 0
}
pub fn has_agg_spec_rs(cs: *const PgNode) -> bool {
    id_check(2, cs) != 0
}
pub fn is_agg_scan_excl_join_filter_rs(cs: *const PgNode) -> bool {
    id_check(3, cs) != 0
}
pub fn is_agg_family_scan_rs(cs: NodeOpt<'_>) -> bool {
    id_check(4, cs.as_ptr()) != 0
}
pub fn is_agg_scan_rs(cs: *const PgNode) -> bool {
    id_check(5, cs) != 0
}
pub fn plan_arm_rs(cs: *const PgNode) -> u32 {
    id_check(6, cs) as u32
}
pub(crate) fn export_slice_cuts(e: NodeOpt<'_>, h: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    Ok(slice_cuts_rs(e.as_ptr().cast(), h)?)
}
pub(crate) fn export_text_qual_of(cl: *mut PgNode, q: *mut PgNode, co: *mut PgNode, ri: u32) -> Result<u64, SiftError> {
    Ok(u64::from(text_qual_of_rs(cl.cast_const().cast(), ri, unsafe { PgRef::from_raw(q) }, co.cast())?))
}
