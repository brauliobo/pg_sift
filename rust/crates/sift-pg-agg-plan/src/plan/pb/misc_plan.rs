use super::backend::query;
use super::misc::{slice_cuts_rs, text_qual_of_rs};
use super::{
    Expr, PB_TAG_AGG as TAG_AGG, PB_TAG_APPEND as TAG_APPEND, PB_TAG_CUSTOM_SCAN as TAG_CUSTOM_SCAN,
    PB_TAG_LIMIT as TAG_LIMIT, PB_TAG_MATERIAL as TAG_MATERIAL, PB_TAG_MERGE_APPEND as TAG_MERGE_APPEND,
    PB_TAG_SORT as TAG_SORT, PB_TAG_UNIQUE as TAG_UNIQUE, PlanOpt, StmtOpt, TAG_BITMAP_AND, TAG_BITMAP_OR, TAG_GATHER,
    TAG_GATHER_MERGE, TAG_GROUP, TAG_INCSORT, TAG_PROJECTSET, TAG_RESULT, TAG_WINDOWAGG, backend, opt_abi,
    pg_mcxt_delete, pg_mcxt_reset, tag_of,
};
use crate::pg::NodeOpt;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::host::client::{fd_ptr, list_oids};
use crate::plan::host::fields::FD_BITMAPAND_BITMAPPLANS;
use crate::plan::host::{inspect, pg};
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_cost::plan_tail::date_shift;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::nodes::PgNodeType;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg::{self as sys, NodeTag};
/// # Safety
/// `node` is NULL or a live node.
unsafe fn entry_node<'a>(node: *const c_void) -> Expr<'a> {
    // SAFETY: the caller hands on the node that C gave.
    unsafe { PgRef::from_raw(node.cast()) }
}
/// # Safety
/// `cs` is NULL or a live node.
pub unsafe extern "C" fn sift_is_scope_scan(cs: *const c_void) -> bool {
    // SAFETY: the C caller passes a node.
    is_scope_scan_rs(unsafe { entry_node(cs) })
}
/// # Safety
/// `cs` is NULL or a live node.
pub unsafe extern "C" fn sift_has_agg_spec(cs: *const c_void) -> bool {
    // SAFETY: the C caller passes a node.
    has_agg_spec_rs(unsafe { entry_node(cs) })
}
/// # Safety
/// `cs` is NULL or a live node.
pub unsafe extern "C" fn sift_is_agg_scan_excl_join_filter(cs: *const c_void) -> bool {
    // SAFETY: the C caller passes a node.
    is_agg_scan_excl_join_filter_rs(unsafe { entry_node(cs) })
}
/// # Safety
/// `cs` is NULL or a live node.
pub unsafe extern "C" fn sift_is_agg_family_scan(cs: *const c_void) -> bool {
    // SAFETY: the C caller passes a node.
    is_agg_family_scan_rs(unsafe { entry_node(cs) })
}
/// # Safety
/// `cs` is NULL or a live node.
pub unsafe extern "C" fn sift_is_agg_scan(cs: *const c_void) -> bool {
    // SAFETY: the C caller passes a node.
    is_agg_scan_rs(unsafe { entry_node(cs) })
}
/// The plans below a node that keeps them in a list.
pub(super) fn plan_children(plan: PgRef<'_, sys::Plan>) -> PgListRef<'_, sys::Node> {
    let node = plan.node();
    match plan.tag() {
        NodeTag::T_CustomScan => node.cast::<sys::CustomScan>().map_or(PgListRef::NIL, |r| r.custom_plans()),
        NodeTag::T_Append => node.cast::<sys::Append>().map_or(PgListRef::NIL, |r| r.appendplans()),
        NodeTag::T_MergeAppend => node.cast::<sys::MergeAppend>().map_or(PgListRef::NIL, |r| r.mergeplans()),
        _ if matches!(tag_of(Some(plan)), TAG_BITMAP_AND | TAG_BITMAP_OR) => {
            let plans = fd_ptr(opt_abi(Some(plan)).as_ptr(), FD_BITMAPAND_BITMAPPLANS);
            // SAFETY: both nodes keep their plans in a list at this field.
            unsafe { PgListRef::from_raw(plans.cast()) }
        }
        _ => PgListRef::NIL,
    }
}
fn plan_of(node: Expr<'_>) -> PlanOpt<'_> {
    node.and_then(PgRef::cast)
}
pub fn plan_top_arm_used_rs(plan: PlanOpt<'_>, arm: u32) -> bool {
    let Some(plan) = plan else {
        return false;
    };
    let kids = match tag_of(Some(plan)) {
        TAG_CUSTOM_SCAN => {
            if plan_arm_rs(Some(plan)) == arm {
                return true;
            }
            if method_flag(Some(plan), 7) {
                return plan_top_arm_used_rs(plan.lefttree(), arm);
            }
            if !is_scope_scan_rs(Some(plan)) {
                return false;
            }
            plan_children(plan)
        }
        TAG_AGG | TAG_GROUP | TAG_SORT | TAG_INCSORT | TAG_LIMIT | TAG_RESULT | TAG_WINDOWAGG | TAG_PROJECTSET
        | TAG_UNIQUE | TAG_MATERIAL | TAG_GATHER | TAG_GATHER_MERGE => {
            return plan_top_arm_used_rs(plan.lefttree(), arm);
        }
        TAG_APPEND | TAG_MERGE_APPEND => plan_children(plan),
        _ => return false,
    };
    kids.iter().any(|kid| plan_top_arm_used_rs(plan_of(kid), arm))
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
    plan: PlanOpt<'_>,
    subplans: PgListRef<'_, sys::Node>,
    scratch: McxtRef<'_>,
    oids: &mut Vec<u32>,
    ams: &mut Vec<u32>,
) -> Result<(), SiftError> {
    let Some(plan) = plan else {
        return Ok(());
    };
    let kids = match plan.tag() {
        NodeTag::T_CustomScan => {
            let result = scratch.switch(|| collect_derived_scan(opt_abi(Some(plan)), oids, ams));
            let _ = pg_mcxt_reset(scratch.as_ptr());
            result?;
            plan_children(plan)
        }
        NodeTag::T_SubqueryScan => {
            let sub = plan.node().cast::<sys::SubqueryScan>().and_then(|r| r.subplan());
            collect_derived_node(sub, subplans, scratch, oids, ams)?;
            PgListRef::NIL
        }
        _ => plan_children(plan),
    };
    for kid in kids {
        collect_derived_node(plan_of(kid), subplans, scratch, oids, ams)?;
    }
    for sub in plan.init_plan() {
        let id = sub.and_then(|s| s.cast::<sys::SubPlan>()).map_or(0, |r| r.plan_id());
        if let Some(index) = id.checked_sub(1).and_then(|i| usize::try_from(i).ok()) {
            collect_derived_node(plan_of(subplans.get(index)), subplans, scratch, oids, ams)?;
        }
    }
    collect_derived_node(plan.lefttree(), subplans, scratch, oids, ams)?;
    collect_derived_node(plan.righttree(), subplans, scratch, oids, ams)
}
pub fn stmt_collect_derived_rs(stmt: StmtOpt<'_>) -> Result<(Vec<u32>, Vec<u32>), SiftError> {
    let raw = pg::create_context(ptr::null_mut(), c"sift explain derived".as_ptr().cast())?;
    let scratch = unsafe { McxtRef::from_raw(raw.cast()) };
    let tree = stmt.and_then(|r| r.plan_tree());
    let subplans = stmt.map_or(PgListRef::NIL, |r| r.subplans());
    let result = (|| {
        let (mut oids, mut ams) = (Vec::new(), Vec::new());
        collect_derived_node(tree, subplans, scratch, &mut oids, &mut ams)?;
        for sub in subplans {
            collect_derived_node(plan_of(sub), subplans, scratch, &mut oids, &mut ams)?;
        }
        Ok((oids, ams))
    })();
    let _ = pg_mcxt_delete(scratch.as_ptr());
    result
}
pub(super) fn make_date_pli_rs(base: NodeOpt<'_>, shift: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    backend::run::path_properties::shift_date(base, shift)
}
/// The common base of the day shifted expressions of the arms, and the shift of each arm.
pub(crate) fn union_day_shifts<'a>(
    exprs: &[NodeOpt<'a>],
) -> Result<Option<(NodeOpt<'a>, Vec<NodeOpt<'a>>)>, SiftError> {
    let args: Vec<u64> = exprs.iter().map(|&e| u64_p(e.as_ptr())).collect();
    let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
    let Some((base, values)) = date_shift::union_day_shifts(&host, &args)? else {
        return Ok(None);
    };
    // SAFETY: the words are the nodes that the rewrite made in the planner context.
    let node = |word| unsafe { PgRef::from_raw(crate::pg::node_ptr(word)) };
    Ok(Some((node(base), values.into_iter().map(node).collect())))
}
pub(crate) fn place_date_shift_key_rs(
    plan: &mut crate::plan::abi::rewrite::CAggPlan,
    out_e: NodeOpt<'_>,
    group_exprs: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let context = core::cell::RefCell::new(plan);
    let Some(out) = super::typed::<sys::Node>(out_e) else {
        return Ok(false);
    };
    if matches!(out.tag(), NodeTag::T_Var | NodeTag::T_Const) {
        return Ok(false);
    }
    let _ext = PtRestHost::bind(|op, a, b, c, _, _, ints| match op {
        1 => backend::run::path_properties::shift_plan(core::ptr::from_ref(&**context.borrow()).cast()),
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
            u64::from(unsafe {
                backend::run::path_properties::place_keys(
                    &mut context.borrow_mut(),
                    sift_pg_base::pg::planner::live(crate::pg::node_ptr(a))?,
                    PgRef::from_raw(crate::pg::node_ptr(b).cast()),
                )?
            }),
            0,
            0,
            0,
        ]),
        _ => Err(SiftError::invariant("invalid PtRestHost op")),
    });
    let host = PtRestHost::new(&_ext);
    date_shift::run_place_date_shift_key(&host, u64_p(out_e.as_ptr()), u64_p::<PgList>(group_exprs.as_ptr().cast()))
}
fn method_flag<T: PgNodeType>(node: Option<PgRef<'_, T>>, bit: u32) -> bool {
    (inspect::method_flags(opt_abi(node).as_ptr()) >> bit) & 1 != 0
}
pub fn is_agg_path_rs<T: PgNodeType>(path: Option<PgRef<'_, T>>) -> bool {
    inspect::agg_path(opt_abi(path)) != 0
}
pub fn is_scope_scan_rs<T: PgNodeType>(cs: Option<PgRef<'_, T>>) -> bool {
    method_flag(cs, 1)
}
pub fn has_agg_spec_rs<T: PgNodeType>(cs: Option<PgRef<'_, T>>) -> bool {
    method_flag(cs, 2)
}
pub fn is_agg_scan_excl_join_filter_rs<T: PgNodeType>(cs: Option<PgRef<'_, T>>) -> bool {
    method_flag(cs, 3)
}
pub fn is_agg_family_scan_rs<T: PgNodeType>(cs: Option<PgRef<'_, T>>) -> bool {
    method_flag(cs, 4)
}
pub fn is_agg_scan_rs<T: PgNodeType>(cs: Option<PgRef<'_, T>>) -> bool {
    method_flag(cs, 5)
}
pub fn plan_arm_rs<T: PgNodeType>(cs: Option<PgRef<'_, T>>) -> u32 {
    inspect::scan_order(opt_abi(cs)) as u32
}
pub(crate) fn export_slice_cuts(e: NodeOpt<'_>, h: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    Ok(slice_cuts_rs(e.as_ptr().cast(), h)?)
}
pub(crate) fn export_text_qual_of(cl: *mut PgNode, q: *mut PgNode, co: *mut PgNode, ri: u32) -> Result<u64, SiftError> {
    // SAFETY: the clause, the qual to fill and the slot for its column are live for this call.
    let (clause, q, co) = unsafe {
        let clause = PgRef::from_raw(cl.cast_const().cast());
        (clause, PgRef::from_raw(q), &mut *co.cast::<*const PgNode>())
    };
    let (holds, column) = text_qual_of_rs(clause, ri, q)?;
    if let Some(column) = column {
        *co = column.as_ptr().cast_const().cast();
    }
    Ok(u64::from(holds))
}
