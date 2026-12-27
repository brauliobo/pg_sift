//! Split from `pb/misc.rs`: plan & arm identity helpers, derived OID collection,
//! date-shift helpers, window-subquery primitives, and misc dispatcher.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use crate::plan::bridge::pt_bridge::PtRestHost;
use crate::plan::cte::window::sift_rs_cte_window_subquery_props;

use sift_cost::plan_tail::date_shift;

use super::misc::{
    cut_desc_rs, cut_find_rs, hybrid_par_add_partial_rs, hybrid_par_can_parallel_rs,
    hybrid_par_shape_ok_rs, scope_memo_evict_oldest_rs, scope_memo_oldest_rs,
    scope_memo_publish_rs, scope_memo_register_rs, slice_cuts_rs, text_qual_of_rs,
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
use crate::plan::consts::{TAG_CONST, TAG_VAR};

// ============================================================================
// 5. Plan & Arm Identity Helpers (`agg/plan_id.h`, non-throwing direct exports)
// ============================================================================

#[inline]
fn id_check(kind: u64, ptr: *const c_void) -> u64 {
    query::node_fields::sift_id_check(ptr.cast_mut(), kind)
}

pub fn is_agg_path_rs(cp: *const c_void) -> bool {
    id_check(0, cp) != 0
}

pub fn is_scope_scan_rs(cs: *const c_void) -> bool {
    id_check(1, cs) != 0
}

pub fn has_agg_spec_rs(cs: *const c_void) -> bool {
    id_check(2, cs) != 0
}

pub fn is_agg_scan_excl_join_filter_rs(cs: *const c_void) -> bool {
    id_check(3, cs) != 0
}

pub fn is_agg_family_scan_rs(cs: *const c_void) -> bool {
    id_check(4, cs) != 0
}

pub fn is_agg_scan_rs(cs: *const c_void) -> bool {
    id_check(5, cs) != 0
}

pub fn plan_arm_rs(cs: *const c_void) -> u32 {
    id_check(6, cs) as u32
}

/// Direct C-ABI replacements for `agg/plan_id.h` non-throwing predicates.
#[unsafe(no_mangle)]
pub extern "C" fn sift_is_agg_path(cp: *const c_void) -> bool {
    is_agg_path_rs(cp)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_is_scope_scan(cs: *const c_void) -> bool {
    is_scope_scan_rs(cs)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_has_agg_spec(cs: *const c_void) -> bool {
    has_agg_spec_rs(cs)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_is_agg_scan_excl_join_filter(cs: *const c_void) -> bool {
    is_agg_scan_excl_join_filter_rs(cs)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_is_agg_family_scan(cs: *const c_void) -> bool {
    is_agg_family_scan_rs(cs)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_is_agg_scan(cs: *const c_void) -> bool {
    is_agg_scan_rs(cs)
}

pub fn plan_top_arm_used_rs(p: *const c_void, arm: u32) -> bool {
    if p.is_null() {
        return false;
    }
    let tag = node_tag(p);
    let pi = query::tail::plan_info(p.cast_mut());
    let lefttree = pi.left;
    let kids: *mut c_void = if tag == TAG_CUSTOM_SCAN {
        if plan_arm_rs(p) == arm {
            return true;
        }
        if id_check(7, p) != 0 {
            // rank_plan_methods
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
    scan: *const c_void,
    oids: &mut Vec<u32>,
    ams: &mut Vec<u32>,
) -> Result<(), SiftError> {
    let cat = query::catalog_oids();
    let scope_am = cat.scope_am as u32;
    let preagg_am = cat.preagg_am as u32;
    let proj_am = cat.proj_am as u32;

    let da = backend::sift_range::derived_sources(scan.cast_mut())?;
    let proj_oid = da.projection as u32;
    let der_preagg = da.preagg as u32;
    let der_list = da.list_preagg as u32;
    let spec_scope = da.summary as u32;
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
    plan: *const c_void,
    subplans: *const sift_abi::PgList,
    scratch: *mut sift_abi::HostMemCtx,
    oids: &mut Vec<u32>,
    ams: &mut Vec<u32>,
) -> Result<(), SiftError> {
    if plan.is_null() {
        return Ok(());
    }
    let tag = node_tag(plan);
    let pi = query::tail::plan_info(plan.cast_mut());
    let lefttree = pi.left;
    let righttree = pi.right;
    let init_plan = pi.init_plan;

    let mut kids: *mut c_void = ptr::null_mut();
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

pub fn stmt_collect_derived_rs(ps: *const c_void) -> Result<(Vec<u32>, Vec<u32>), SiftError> {
    let scratch = pg_leaf::create_context(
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

// ============================================================================
// 6. Date-Shift & Window-Subquery CTE Primitives
// ============================================================================

pub(super) fn make_date_pli_rs(
    base: *mut c_void,
    shift: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let shifted = backend::core_ops::path_properties::shift_date(base, shift)?;
    Ok(shifted)
}

pub(super) fn union_day_shifts_rs(
    exprs: *mut *mut sift_abi::PgList,
    narms: i32,
    shifts: *mut *mut c_void,
    base_out: *mut *mut c_void,
) -> Result<bool, SiftError> {
    let n = narms.max(0) as usize;
    let mut args = vec![0u64; n.max(1)];
    for i in 0..n {
        // SAFETY: caller provides `narms` readable pointers.
        args[i] = unsafe { *exprs.add(i) } as usize as u64;
    }
    let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
    let Some((base, values)) = date_shift::union_day_shifts(&host, &args[..n])? else {
        return Ok(false);
    };
    // SAFETY: caller provides writable base and shift outputs for each arm.
    unsafe {
        *base_out = base as *mut c_void;
        for (i, value) in values.into_iter().enumerate() {
            *shifts.add(i) = value as *mut c_void;
        }
    }
    Ok(true)
}

pub(super) fn place_date_shift_key_rs(
    p: *mut c_void,
    out_e: *mut c_void,
    group_exprs: *const sift_abi::PgList,
    has_var: *mut c_void,
    add_var: *mut c_void,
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
            1 => backend::core_ops::path_properties::shift_plan(context),
            2 => Ok([
                backend::core_ops::path_properties::in_date_range(a, ints, b, c)?,
                0,
                0,
                0,
            ]),
            3 => Ok([
                backend::core_ops::path_properties::append_quals(a, b)?,
                0,
                0,
                0,
            ]),
            4 => Ok([
                u64::from(backend::core_ops::path_properties::place_keys(
                    context,
                    a as *mut c_void,
                    b as *mut c_void,
                )?),
                0,
                0,
                0,
            ]),
            _ => unreachable!(),
        }
    });
    let host = PtRestHost::new(&_ext);
    date_shift::run_place_date_shift_key(&host, out_e as u64, group_exprs as u64)
}

pub(super) fn cte_window_subq_props_rs(
    query: *mut c_void,
    from: *mut c_void,
    state: *mut c_void,
    whole: bool,
    refs: *mut c_void,
    count: i32,
    filter: *mut c_void,
    project: *mut c_void,
) -> Result<bool, SiftError> {
    let mut matched = false;
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    // SAFETY: arguments forwarded from `sift_cte_window_subquery_props`.
    let st = unsafe {
        crate::guard::run_ffi(&raw mut eb, || {
            sift_rs_cte_window_subquery_props(
                query,
                from,
                state,
                whole,
                refs.cast(),
                count,
                filter,
                project.cast(),
                &raw mut matched,
            )
        })
    };
    if st != sift_abi::SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    Ok(matched)
}

pub(super) fn export_slice_cuts(e: *mut c_void, h: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(slice_cuts_rs(e.cast(), h)?)
}

pub(super) fn export_cut_find(c: *mut c_void, a: *mut c_void) -> Result<*mut c_void, SiftError> {
    cut_find_rs(c, a)
}

pub(super) fn export_cut_desc(b: *mut c_void, a: *mut c_void) -> Result<(), SiftError> {
    cut_desc_rs(b, a)
}

pub(super) fn export_hybrid_par_shape_ok(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    t: *mut c_void,
    fa: bool,
) -> Result<u64, SiftError> {
    hybrid_par_shape_ok_rs(r.cast(), l, t, fa).map(u64::from)
}

pub(super) fn export_hybrid_par_can_par(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    ks: *mut c_void,
    qs: *mut c_void,
    ql: *mut c_void,
    cl: *mut c_void,
    dj: bool,
    rk: bool,
    k: i64,
) -> Result<u64, SiftError> {
    hybrid_par_can_parallel_rs(r.cast(), l, dj, rk, k, ks, qs.cast(), ql, cl.cast()).map(u64::from)
}

pub(super) fn export_hybrid_par_add_partial(
    r: *mut c_void,
    l: *mut sift_abi::HostRelOptInfo,
    t: *mut c_void,
    s: *mut c_void,
    c: f64,
    w: f64,
) -> Result<(), SiftError> {
    hybrid_par_add_partial_rs(r.cast(), l, t, s, c, w)
}

pub(super) fn export_text_qual_of(
    cl: *mut c_void,
    q: *mut c_void,
    co: *mut c_void,
    ri: u32,
) -> Result<u64, SiftError> {
    Ok(u64::from(text_qual_of_rs(cl, ri, q, co.cast())?))
}

pub(super) fn export_scope_memo_publish(s: *mut c_void, cx: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(scope_memo_publish_rs(s, cx)?))
}

pub(super) fn export_scope_memo_oldest(ctx: *mut c_void) -> Result<u64, SiftError> {
    Ok(scope_memo_oldest_rs(ctx)?)
}

pub(super) fn export_scope_memo_evict(ctx: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(scope_memo_evict_oldest_rs(ctx)?))
}

pub(super) fn export_scope_memo_register(
    reg: *mut c_void,
    k: *mut c_void,
) -> Result<(), SiftError> {
    scope_memo_register_rs(reg.cast(), k)
}
