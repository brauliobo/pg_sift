#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::plan::fields::child;
use sift_pg_sys::pg as sys;

use crate::hooks::sift_dkey_datum_type;
use crate::hooks::store_ops_for_oid;
use crate::ile::jsonb::{quiet_param_impl, sift_agg_has_jsonb_srf};
use crate::ile::jsonb_exact::sift_agg_cte_body_exact_bounded;
use crate::ile::safety::agg_aggref_trans_raises;
use crate::ile::{host_spec, safety};
use crate::plan::abi::rewrite::{CAggPlan, CSiftAggRel};
use crate::plan::expr::coalesce::sift_agg_jsonb_number_cast;
use crate::plan::host::client::list_node;
use crate::plan::host::inlines::extern_param;
use crate::plan::host::{inspect, pg};
use crate::plan::join::pg::u64_p;
use crate::plan::node::datum::type_generic;
use crate::plan::pb::exports::card::sift_gset_having_safe;
use crate::plan::pb::exports::sift_agg_arm_refused_rows;
use crate::plan::qual::filter;
use crate::plan::qual::jsonb::{self, eval};
use crate::plan::spill::ht::genkey_supported;
use crate::plan::star::columns;
use crate::plan::tail::rows_out::placeholder_values_impl;
use crate::plan::unnest::elements::elem_reads_as_vars_impl;
use crate::plan::unnest::exists::plan::unnest_test_vatt_impl;
use crate::plan::unnest::jsonb_seed::unnest_column_inner;
use core::ptr;
use safety::agg_query_dropped_may_raise;
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
pub(crate) mod checks;
#[inline]
fn write_col(dst: &mut CSiftAggCol, col: Option<CSiftAggCol>) -> bool {
    let Some(col) = col else { return false };
    *dst = col;
    true
}
fn with_plan_rel<T>(
    plan: NodeOpt<'_>,
    numeric_paths: bool,
    f: impl FnOnce(&CAggPlan, &CSiftAggRel) -> Result<T, SiftError>,
    default: T,
) -> Result<T, SiftError> {
    // SAFETY: `plan` is a live `CAggPlan` for this call.
    let Some(ap) = (crate::plan::host::invoke::live!(plan.as_ptr().cast::<CAggPlan>())) else {
        return Ok(default);
    };
    let mut rel = ap.relation_input()?;
    rel.numeric_paths = numeric_paths;
    f(ap, &rel)
}
pub(crate) fn star_or_unnest_column(
    plan: NodeOpt<'_>,
    expr: NodeOpt<'_>,
    dst: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    // SAFETY: `plan` and `expr` are live for this call.
    let col = unsafe {
        let ap = &mut *plan.as_ptr().cast::<CAggPlan>();
        match columns::column(ap, expr.as_ptr())? {
            Some(column) => Some(column),
            None => unnest_column_inner(ap, expr)?,
        }
    };
    Ok(write_col(dst, col))
}
pub(crate) fn joined_column(
    plan: NodeOpt<'_>,
    expr: NodeOpt<'_>,
    key: bool,
    dst: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    // SAFETY: `plan` and `expr` are live for this call.
    let col = unsafe { columns::joined_column(&mut *plan.as_ptr().cast::<CAggPlan>(), expr, key)? };
    Ok(write_col(dst, col))
}
pub(crate) fn unnest_column(plan: NodeOpt<'_>, expr: NodeOpt<'_>, dst: &mut CSiftAggCol) -> Result<bool, SiftError> {
    // SAFETY: `plan` and `expr` are live for this call.
    let col = unsafe { unnest_column_inner(&mut *plan.as_ptr().cast::<CAggPlan>(), expr)? };
    Ok(write_col(dst, col))
}
pub(crate) fn unnest_test_vatt(plan: NodeOpt<'_>, expr: NodeOpt<'_>) -> Result<i32, SiftError> {
    // SAFETY: `plan` and `expr` are live for this call.
    unsafe { unnest_test_vatt_impl(&*plan.as_ptr().cast::<CAggPlan>(), PgRef::from_raw(expr.as_ptr().cast())) }
}
pub(crate) fn doc_chain(expr: NodeOpt<'_>) -> Result<(*const PgNode, *mut PgNode), SiftError> {
    eval::doc_chain(expr).map(|(doc, path)| (doc.as_ptr().cast_const(), path.as_ptr().cast()))
}
pub(crate) fn doc_present_var<'pg>(
    plan: NodeOpt<'_>,
    arg: NodeOpt<'pg>,
) -> Result<Option<PgRef<'pg, sys::Var>>, SiftError> {
    // SAFETY: `plan` is a live `CAggPlan` for this call.
    let Some(ap) = (crate::plan::host::invoke::live!(plan.as_ptr().cast::<CAggPlan>())) else {
        return Ok(None);
    };
    Ok(crate::plan::fields::typed(filter::doc_present_var(ap, arg)?))
}
pub(crate) fn json_type_column(plan: NodeOpt<'_>, expr: NodeOpt<'_>, dst: &mut CSiftAggCol) -> Result<bool, SiftError> {
    with_plan_rel(
        plan,
        false,
        |_, rel| {
            // SAFETY: `rel` is a valid `CSiftAggRel` for this call.
            let col = eval::json_type_col(unsafe { PgRef::from_raw((&raw const *rel).cast_mut().cast()) }, expr)?;
            Ok(write_col(dst, col))
        },
        false,
    )
}
pub(crate) fn json_read_column(
    plan: NodeOpt<'_>,
    expr: NodeOpt<'_>,
    numeric_paths: bool,
    dst: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    with_plan_rel(plan, numeric_paths, |_, rel| Ok(write_col(dst, eval::bind_json_column(6, Some(rel), expr)?)), false)
}
pub(crate) fn json_map_member(
    plan: NodeOpt<'_>,
    expr: NodeOpt<'_>,
    numeric_paths: bool,
    dst: &mut CSiftAggCol,
) -> Result<Option<*mut PgNode>, SiftError> {
    with_plan_rel(
        plan,
        numeric_paths,
        |_, rel| {
            let Some((col, path)) = eval::json_map_member(Some(rel), expr)? else {
                return Ok(None);
            };
            *dst = col;
            Ok(Some(path.as_ptr()))
        },
        None,
    )
}
pub(crate) fn doc_unnest_group(
    plan: NodeOpt<'_>,
    doc: NodeOpt<'_>,
    key_node: NodeOpt<'_>,
) -> Result<Option<(i32, i32)>, SiftError> {
    with_plan_rel(
        plan,
        false,
        |ap, rel| {
            let Some(att) = jsonb::doc_of(Some(rel), unsafe { PgRef::from_raw(doc.as_ptr().cast_const()) })? else {
                return Ok(None);
            };
            let key = if key_node.is_none() {
                ptr::null()
            } else {
                inspect::string_value(crate::pg::planner_node(&key_node.as_ptr().cast()))
                    .as_ptr()
                    .cast::<PgNode>()
                    .cast_const()
                    .cast()
            };
            // SAFETY: `ap.leaves` is live on `ap` and `key` is null or a NUL-terminated string.
            let group = unsafe { crate::hooks::sift_agg_unnest_group_of(&raw const ap.leaves, att, key) };
            Ok(Some((att, group)))
        },
        None,
    )
}
pub(crate) fn json_rel_leaf(plan: NodeOpt<'_>, col: &CSiftAggCol) -> Result<(i32, u64), SiftError> {
    with_plan_rel(
        plan,
        false,
        |_, rel| {
            let ls = jsonb::rel_leaves_schema(Some(rel))?;
            // SAFETY: `ls` is null or points to the live leaf schema for `rel`.
            if let Some(schema) = ls
                && col.jleaf > 0
                && let Some(leaf) = schema.cols().get((col.jleaf - 1) as usize)
            {
                return Ok((i32::from(leaf.parent), u64::from(leaf.store)));
            }
            Ok((-1, 0))
        },
        (-1, 0),
    )
}
pub(crate) fn json_vars<'pg>(
    plan: NodeOpt<'_>,
    expr: NodeOpt<'_>,
    values: bool,
    truth: bool,
) -> Result<NodeOpt<'pg>, SiftError> {
    // SAFETY: `plan` is null or a live `CAggPlan` for this call.
    let rel = crate::plan::host::invoke::live!(plan.as_ptr().cast::<CAggPlan>())
        .map(CAggPlan::relation_input)
        .transpose()?
        .unwrap_or_default();
    eval::json_vars(Some(&rel), expr, values, truth, plan)
        .map(PgRefOpt::as_ptr)
        .map(|p| unsafe { PgRef::from_raw(p.cast()) })
}
pub(crate) fn custom_scan_indexes<'pg>(scan: NodeOpt<'_>) -> Result<Option<PgRef<'pg, PgList>>, SiftError> {
    let cs = scan.as_ptr();
    let flags = inspect::method_flags(crate::pg::required_node(&cs.cast())?);
    let has_spec = ((flags >> 2) & 1) != 0;
    let is_sc = ((flags >> 1) & 1) != 0;
    let cp = child!(&cs, CustomScan, custom_private).as_ptr();
    let mut oids = ptr::null_mut::<PgNode>();
    if has_spec {
        let sp: *mut PgNode = host_spec::unpack_spec(crate::pg::planner_list(&cp.cast()), None)?.as_ptr().cast();
        let rid = u64::from(unsafe { (*sp.cast::<sift_pg_agg_abi::agg::CSiftAggSpec>()).relid });
        if rid != 0 {
            let h = crate::plan::host::pg::index_relation(rid, 0)?;
            oids = pg::append_oid(oids.cast(), h)?.cast();
        }
        super::summary::free_spec(unsafe { PgRef::from_raw(sp.cast()) })?;
    } else if is_sc && !cp.is_null() {
        let scs = list_node(cp.cast(), 0);
        for i_item in crate::plan::host::client::list_ptrs(scs.cast()) {
            let packed = unsafe { PgListRef::from_raw(i_item.cast()) };
            let rid = u64::from(crate::plan::pb::range_win::scope_spec_unpack_rs(packed)?.relid);
            if rid != 0 {
                let h = crate::plan::host::pg::index_relation(rid, 0)?;
                oids = pg::append_oid(oids.cast(), h)?.cast();
            }
        }
    }
    Ok(unsafe { PgRef::from_raw(oids.cast()) })
}
/// The text of the condition that a single-table plan was refused at.
pub(crate) fn why_text<'pg>(plan: NodeOpt<'_>) -> Result<Option<PgRef<'pg, core::ffi::c_char>>, SiftError> {
    let p = plan.as_ptr();
    // SAFETY: the refusal borrows the aggregate plan during deparsing.
    let aggregate = crate::plan::host::invoke::live!(p.cast::<CAggPlan>());
    let inputs = aggregate.map(CAggPlan::inputs);
    let relid_i = inputs.as_ref().and_then(|i| i.base).map_or(0, |r| u64::from(r.relid()));
    let rid = inputs.and_then(|i| i.base_entry()).map_or(0, |r| u64::from(r.relid()));
    let wa = aggregate.map_or(ptr::null_mut(), |p| p.why_at);
    let ex = crate::pg::node_ptr(placeholder_values_impl(plan, u64_p(wa))?.1);
    pg::ast_change_vars(ex.cast(), relid_i, 1, 0)?;
    Ok(unsafe { PgRef::from_raw((pg::deparse(ex.cast(), rid, 0, 0)?).cast()) })
}
pub(crate) fn refuse_single(plan: NodeOpt<'_>, detail: NodeOpt<'_>) -> Result<(), SiftError> {
    let p = plan.as_ptr();
    let plan =
        crate::plan::host::invoke::need(crate::plan::host::invoke::live!(p.cast::<CAggPlan>()), "missing CAggPlan")?;
    let why = plan.why;
    let tup = plan.inputs().base.map_or(0., |v| v.tuples());
    // SAFETY: the arm is a static string.
    let arm = unsafe { PgRef::from_raw(c"single".as_ptr().cast_mut().cast()) };
    unsafe { sift_agg_arm_refused_rows(arm, why as u32, detail, tup) }
}
