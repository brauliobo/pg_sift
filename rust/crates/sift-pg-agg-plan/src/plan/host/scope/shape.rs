#![cfg(feature = "host-pg")]
use crate::hooks::sift_dkey_datum_type;
use crate::hooks::store_ops_for_oid;
use crate::ile::jsonb::{sift_agg_has_jsonb_srf, sift_agg_quiet_param};
use crate::ile::jsonb_exact::sift_agg_cte_body_exact_bounded;
use crate::ile::safety::agg_aggref_trans_raises;
use crate::ile::{host_spec, safety};
use crate::pg::NodeOpt;
use crate::plan::abi::rewrite::{CAggPlan, CSiftAggRel};
use crate::plan::expr::coalesce::sift_agg_jsonb_number_cast;
use crate::plan::host::client::{fd_get, fd_ptr, field_pointer, list_node};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::extern_param;
use crate::plan::host::{inspect, pg};
use crate::plan::join::pg::u64_p;
use crate::plan::node::datum::type_generic;
use crate::plan::pb::exports::card::{
    sift_cte_resolve_values_rtes, sift_gset_having_safe, sift_gset_strip_bounded_arith,
};
use crate::plan::pb::exports::join::sift_agg_tests_split;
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
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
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
    let Some(ap) = (unsafe { plan.as_ptr().cast::<CAggPlan>().as_ref() }) else {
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
    eval::doc_chain(expr.as_ptr())
}
pub(crate) fn doc_present_var(plan: NodeOpt<'_>, arg: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    // SAFETY: `plan` is a live `CAggPlan` for this call.
    let Some(ap) = (unsafe { plan.as_ptr().cast::<CAggPlan>().as_ref() }) else {
        return Ok(ptr::null_mut());
    };
    Ok(filter::doc_present_var(ap, arg.as_ptr().cast())?.map_or(ptr::null_mut(), |(var, _)| var))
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
    with_plan_rel(
        plan,
        numeric_paths,
        |_, rel| Ok(write_col(dst, eval::bind_json_column(6, (&raw const *rel).cast(), expr.as_ptr())?)),
        false,
    )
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
            let Some((col, path)) = eval::json_map_member((&raw const *rel).cast(), expr.as_ptr())? else {
                return Ok(None);
            };
            *dst = col;
            Ok(Some(path))
        },
        None,
    )
}
pub(crate) fn doc_unnest_group(
    plan: NodeOpt<'_>,
    doc: *const PgNode,
    key_node: *mut PgNode,
) -> Result<Option<(i32, i32)>, SiftError> {
    with_plan_rel(
        plan,
        false,
        |ap, rel| {
            let Some(att) = jsonb::doc_of((&raw const *rel).cast(), doc)? else {
                return Ok(None);
            };
            let key =
                if key_node.is_null() { ptr::null() } else { inspect::string_value(key_node).cast_const().cast() };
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
            let ls = jsonb::rel_leaves_schema((&raw const *rel).cast())?;
            // SAFETY: `ls` is null or points to the live leaf schema for `rel`.
            if let Some(schema) = unsafe { ls.as_ref() }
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
pub(crate) fn json_vars(
    plan: NodeOpt<'_>,
    expr: NodeOpt<'_>,
    values: bool,
    truth: bool,
) -> Result<*mut PgNode, SiftError> {
    // SAFETY: `plan` is null or a live `CAggPlan` for this call.
    let rel = unsafe { plan.as_ptr().cast::<CAggPlan>().as_ref() }
        .map(CAggPlan::relation_input)
        .transpose()?
        .unwrap_or_default();
    eval::json_vars_rs((&raw const rel).cast(), expr, values, truth, crate::plan::cte::cols_api::member_vatt_rs, plan)
}
pub(crate) fn custom_scan_indexes(scan: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let cs = scan.as_ptr();
    let flags = inspect::method_flags(cs.cast_const().cast());
    let has_spec = ((flags >> 2) & 1) != 0;
    let is_sc = ((flags >> 1) & 1) != 0;
    let cp = field_pointer(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE);
    let mut oids = ptr::null_mut::<PgNode>();
    if has_spec {
        let sp = host_spec::spec_unpack_impl(cp.cast(), ptr::null_mut::<PgNode>())?.cast();
        let rid = fd_get(sp, FD_SIFTAGGSPEC_RELID);
        if rid != 0 {
            let h = crate::plan::host::pg::index_relation(rid, 0)?;
            oids = pg::append_oid(oids.cast(), h)?.cast();
        }
        super::summary::free_spec(sp)?;
    } else if is_sc && !cp.is_null() {
        let scs = list_node(cp.cast(), 0);
        for i_item in crate::plan::host::client::list_ptrs(scs.cast()) {
            let us = (crate::plan::pb::range_win::scope_spec_unpack_rs(i_item.cast_const().cast())?).cast::<PgNode>();
            let rid = fd_get(us, FD_SCOPESPEC_RELID);
            if rid != 0 {
                let h = crate::plan::host::pg::index_relation(rid, 0)?;
                oids = pg::append_oid(oids.cast(), h)?.cast();
            }
        }
    }
    Ok(oids)
}
/// The text of the condition that a single-table plan was refused at.
pub(crate) fn why_text(plan: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let p = plan.as_ptr();
    // SAFETY: the refusal borrows the aggregate plan during deparsing.
    let plan = unsafe { p.cast::<CAggPlan>().as_ref() };
    let inputs = plan.map(CAggPlan::inputs);
    let relid_i = inputs.as_ref().and_then(|i| i.base).map_or(0, |r| u64::from(r.relid()));
    let rid = inputs.and_then(|i| i.base_entry()).map_or(0, |r| u64::from(r.relid()));
    let wa = fd_ptr(p, FD_AGGPLAN_WHY_AT);
    let ex = crate::pg::node_ptr(placeholder_values_impl(plan, u64_p(wa))?.1);
    pg::ast_change_vars(ex.cast(), relid_i, 1, 0)?;
    Ok(pg::deparse(ex.cast(), rid, 0, 0)?.cast())
}
pub(crate) fn refuse_single(plan: NodeOpt<'_>, detail: NodeOpt<'_>) -> Result<(), SiftError> {
    let p = plan.as_ptr();
    let why = fd_get(p, FD_AGGPLAN_WHY);
    let rl = fd_ptr(p, FD_AGGPLAN_REL);
    let tup = fd_get(rl, FD_RELOPTINFO_TUPLES);
    // SAFETY: the arm is a static string.
    let arm = unsafe { PgRef::from_raw(c"single".as_ptr().cast_mut().cast()) };
    unsafe { sift_agg_arm_refused_rows(arm, why as u32, detail, f64::from_bits(tup)) }
}
