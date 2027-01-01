use crate::hooks::sift_scope_fact_oid;
use crate::ile::util::sift_agg_force_price;
use crate::pg::{NodeOpt, opt_abi, required_node};
use crate::plan::host::invoke::{caught, live};
use sift_pg_sys::pg as sys;

use crate::plan::pb::exports::card::{
    sift_agg_card_group_estimate, sift_agg_scope_index_advice, sift_agg_scope_join_cost,
};
use crate::plan::pb::exports::join::{sift_agg_scope_out_float_sum_has_nan, sift_agg_scope_union_key_col};

use crate::plan::rewrites::offset_sums::distinct_key_of_row_impl;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
unsafe extern "C" {
    static sift_agg_scope_why_subselect: *const core::ffi::c_char;
}
pub fn spec_count(target: &sift_abi::HostRel) -> Result<u64, SiftError> {
    let specs = crate::plan::pb::core::scope_specs_rs(target)?;
    Ok(live!(specs.as_ptr().cast::<crate::plan::fuse::scope::CScopeSpecsHead>()).map_or(0, |s| s.n as u64))
}
pub fn spec_key_name<'pg>(
    target: &sift_abi::HostRel,
    value0: u64,
) -> Result<Option<PgRef<'pg, core::ffi::c_char>>, SiftError> {
    let specs = crate::plan::pb::core::scope_specs_rs(target)?;
    let specs = super::super::invoke::need(
        live!(specs.as_ptr().cast::<crate::plan::fuse::scope::CScopeSpecsHead>()),
        "missing scope specifications",
    )?;
    Ok(unsafe { PgRef::from_raw(({ (*specs.s[value0 as usize]).key_name }).cast()) })
}
pub use crate::plan::host::inlines::sift_agg_spec_free as free_spec;
pub fn why_subselect() -> &'static str {
    unsafe { crate::guard::cstr_or_empty(sift_agg_scope_why_subselect) }
}
pub fn scope_legs(
    target: &sift_abi::HostRel,
    value0: u64,
    value1: &mut [crate::plan::abi::scope::CSiftScopeLeg; 2],
) -> Result<u64, SiftError> {
    Ok(crate::plan::pb::core::scope_legs_rs(target, value0 as i32, value1)? as i64 as u64)
}
pub fn scope_union_key_col(target: Option<PgRef<'_, sys::Query>>, value0: NodeOpt<'_>) -> Result<u64, SiftError> {
    unsafe { sift_agg_scope_union_key_col(opt_abi(target), value0) }.map(|v| i64::from(v) as u64)
}
pub fn card_group_estimate(
    target: NodeOpt<'_>,
    value0: NodeOpt<'_>,
    value1: NodeOpt<'_>,
    value2: NodeOpt<'_>,
    value3: u64,
) -> Result<u64, SiftError> {
    unsafe {
        sift_agg_card_group_estimate(
            target,
            PgRef::from_raw(value0.as_ptr().cast()),
            PgRef::from_raw(value1.as_ptr().cast()),
            value2,
            f64::from_bits(value3),
        )
    }
    .map(f64::to_bits)
}
pub fn quals_sel(target: NodeOpt<'_>, value0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let (root, quals) = (crate::plan::pb::planner_root(target), crate::plan::pb::node_list(value0));
    Ok(crate::plan::pb::cost_scan::quals_sel_rs(root, quals, 0)?.to_bits())
}
pub(crate) use crate::plan::pb::range_win::scope_spec_pack;
pub fn force_price(target: Option<PgRef<'_, sys::Path>>) -> Result<(), SiftError> {
    caught!(sift_agg_force_price, target.as_ptr().cast())?;
    Ok(())
}
pub fn vn_rewrite_tlist_opts(target: NodeOpt<'_>) -> Result<PgListRef<'_, sift_pg_sys::pg::TargetEntry>, SiftError> {
    let list = crate::plan::expr::compile::vn_rewrite_tlist_opts_impl(target.as_ptr().cast(), true)?;
    // SAFETY: the rewritten target list lives in the planner context.
    Ok(unsafe { PgListRef::from_raw(list.cast()) })
}
pub fn vn_rewrite_aggs_opts(target: NodeOpt<'_>) -> Result<NodeOpt<'_>, SiftError> {
    let node = crate::plan::expr::compile::vn_rewrite_aggs_opts_impl(target.as_ptr().cast(), true)?;
    // SAFETY: the rewritten expression lives in the planner context.
    Ok(unsafe { crate::pg::borrow_node(node) })
}
pub fn scope_out_float_sum_has_nan(
    target: Option<PgRef<'_, sys::PlannerInfo>>,
    value0: Option<PgRef<'_, sys::RelOptInfo>>,
) -> Result<u64, SiftError> {
    unsafe { sift_agg_scope_out_float_sum_has_nan(opt_abi(target), crate::plan::pb::host_ref(value0)) }.map(u64::from)
}
pub fn scope_join_cost(target: Option<PgRef<'_, sys::Path>>, value0: u64) -> Result<u64, SiftError> {
    unsafe { sift_agg_scope_join_cost(opt_abi(target), value0 as u32) }.map(f64::to_bits)
}
pub fn top_attno_of(
    target: Option<PgRef<'_, sys::PlannerInfo>>,
    value0: Option<PgRef<'_, sys::RelOptInfo>>,
    value1: u64,
    value2: u64,
) -> Result<u64, SiftError> {
    Ok(crate::plan::rewrites::partition::top_attno_of_impl(target, value0, value1 as u32, value2 as i16)? as i64 as u64)
}
pub fn scope_index_advice(target: NodeOpt<'_>, value0: NodeOpt<'_>, value1: u64, value2: u64) -> Result<(), SiftError> {
    unsafe { sift_agg_scope_index_advice(target, value0, (value1) as i16, (value2) as i16) }?;
    Ok(())
}
pub fn scope_fact_oid(target: Option<PgRef<'_, sift_abi::HostRel>>) -> Result<u64, SiftError> {
    unsafe { pg_try_call(|| (sift_scope_fact_oid(target.as_ptr().cast())) as u64) }
}
pub fn distinct_key_of_row(target: NodeOpt<'_>, row: NodeOpt<'_>) -> Result<u64, SiftError> {
    match unsafe { (PgRef::from_raw(target.as_ptr().cast()), PgRef::from_raw(row.as_ptr().cast())) } {
        (Some(a), Some(b)) => distinct_key_of_row_impl(a, b).map(u64::from),
        _ => Ok(0),
    }
}
pub fn deparse_planning(target: *mut PgNode, context: *mut PgNode, pretty: bool) -> Result<*mut PgNode, SiftError> {
    Ok(crate::plan::node::ca::deparse(pretty, required_node(&target)?, required_node(&context)?)?
        .map_or(core::ptr::null_mut(), |s| s.as_ptr().cast_mut().cast()))
}
