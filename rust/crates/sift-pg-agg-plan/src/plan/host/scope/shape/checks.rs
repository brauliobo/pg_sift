use super::*;
use crate::ile::safety;
use crate::pg::NodeOpt;
use crate::plan::bridge::ast_helpers;

use crate::plan::fuse::exec_safety::subplan_is_quiet;
use crate::plan::join::pg::u64_p;
use crate::plan::node::datum;
use crate::plan::qual::jsonb;
use crate::plan::tail::rows_out;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::pg_try_call;

pub(crate) fn type_class(node: u64) -> Result<u64, SiftError> {
    Ok(match node as u32 {
        21 | 23 | 1082 => 1,
        20 | 1114 | 1184 | 1700 => 2,
        700 | 701 => 3,
        16 => 4,
        25 | 1043 => 5,
        _ => 0,
    })
}

pub(crate) fn query_expr_raises(node: NodeOpt<'_>, other: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::query_expr_may_raise_impl(
        crate::pg::required_node(&node.as_ptr().cast())?,
        crate::pg::planner_node(&other.as_ptr().cast()),
    )?))
}
pub(crate) fn query_qual_raises(node: NodeOpt<'_>, other: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::query_qual_may_raise_impl(
        crate::pg::required_node(&node.as_ptr().cast())?,
        crate::pg::planner_node(&other.as_ptr().cast()),
    )?))
}
pub(crate) fn sorts_raise(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::sorts_raise(crate::pg::required_node(&node.as_ptr().cast())?)?))
}
pub(crate) fn query_reads_rls(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::query_reads_rls_impl(crate::pg::planner_node(&node.as_ptr().cast()))?))
}
pub(crate) fn rte_has_rls(node: NodeOpt<'_>, other: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::rte_has_rls_impl(
        crate::pg::required_node(&node.as_ptr().cast())?,
        crate::pg::planner_node(&other.as_ptr().cast()),
        false,
    )?))
}
pub(crate) fn query_one_row(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::query_one_row_impl(crate::pg::required_node(&node.as_ptr().cast())?)?))
}
pub(crate) fn query_extern_param(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::query_has_extern_param_impl(crate::pg::planner_node(&node.as_ptr().cast()))?))
}
pub(crate) fn body_raises(
    node: NodeOpt<'_>,
    other: NodeOpt<'_>,
    third: NodeOpt<'_>,
    fourth: NodeOpt<'_>,
    fifth: u64,
) -> Result<u64, SiftError> {
    Ok(u64::from(safety::cte_body_expr_may_raise_stack_impl(
        crate::pg::planner_list(&node.as_ptr().cast()),
        crate::pg::planner_node(&other.as_ptr().cast()),
        crate::pg::planner_node(&third.as_ptr().cast()),
        crate::pg::planner_list(&fourth.as_ptr().cast()),
        fifth != 0,
    )?))
}
pub(crate) fn agg_raises(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::aggref_raises_impl(crate::pg::planner_node(&node.as_ptr()))?))
}
pub(crate) fn limit_raises(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::limit_raises_impl(crate::pg::planner_node(&node.as_ptr().cast()))?))
}
pub(crate) fn rte_raises(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::rte_raises_itself_impl(crate::pg::planner_node(&node.as_ptr().cast()))?))
}

pub(crate) fn node_quiet(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::node_quiet_impl(crate::pg::planner_node(&node.as_ptr()))?))
}

pub(crate) fn has_param(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::has_any_param_impl(crate::pg::planner_node(&node.as_ptr().cast()))?))
}
pub(crate) fn exec_param(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::node_has_exec_param_impl(crate::pg::planner_node(&node.as_ptr().cast()))?))
}
pub(crate) fn user_compared(node: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::type_user_compared_impl(node as u32)?))
}
pub(crate) fn sort_raises(node: NodeOpt<'_>, other: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::sort_raises(
        crate::pg::planner_list(&node.as_ptr().cast()),
        crate::pg::planner_list(&other.as_ptr().cast()),
    )?))
}
pub(crate) fn planned_raises(node: NodeOpt<'_>, other: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::planned_expression_raises(
        crate::pg::required_node(&node.as_ptr().cast())?,
        crate::pg::planner_node(&other.as_ptr().cast()),
    )?))
}
pub(crate) fn virtual_opt(node: NodeOpt<'_>, other: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::planned_virtual_opt_impl(
        crate::pg::planner_node(&node.as_ptr().cast()),
        crate::pg::planner_node(&other.as_ptr().cast()),
        false,
    )?))
}
pub(crate) fn has_jsonb(node: u64) -> Result<u64, SiftError> {
    Ok(u64::from(jsonb::expr_has_jsonb(node)?))
}
pub(crate) fn number_cast(node: u64) -> Result<u64, SiftError> {
    Ok(u64::from(sift_agg_jsonb_number_cast(node as u32)))
}
pub(crate) fn outer_refs(node: NodeOpt<'_>, other: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::outer_refs_node_impl(
        crate::pg::planner_node(&node.as_ptr().cast()),
        other as i32,
    )?))
}
pub(crate) fn may_raise(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::node_may_raise_impl(crate::pg::planner_node(&node.as_ptr().cast()))?))
}
pub(crate) fn nonstrict(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::node_nonstrict_impl(crate::pg::planner_node(&node.as_ptr().cast()))?))
}
pub(crate) fn type_support(node: u64) -> Result<u64, SiftError> {
    Ok(u64::from(datum::type_native(node as u32)?)
        | (u64::from(type_generic(node as u32)?) << 1)
        | (u64::from(sift_dkey_datum_type(node as u32)) << 2)
        | (u64::from(genkey_supported(node as u32)?) << 3))
}
pub(crate) fn external_param<'pg>(node: u64, other: u64, third: u64) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe { PgRef::from_raw(extern_param(1, node, other, third)?) })
}
pub(crate) fn store_ops(node: u64, other: u64) -> Result<*mut PgNode, SiftError> {
    Ok(store_ops_for_oid(node as u32, other != 0)?.cast_mut().cast::<PgNode>())
}
pub(crate) fn derives_raising(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::query_derives_raising_impl(crate::pg::required_node(&node.as_ptr())?)?))
}
pub(crate) fn dropped_raises(node: NodeOpt<'_>, other: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(unsafe { agg_query_dropped_may_raise(node, other) }.map(u64::from)?)
}
pub(crate) fn query_outer_refs(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::query_outer_refs_impl(node)?))
}
pub(crate) fn query_raises(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::cte_query_may_raise_impl(node)?))
}
pub(crate) fn query_raises_except(node: NodeOpt<'_>, other: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::cte_query_may_raise_except_impl(node, crate::pg::planner_list(&other.as_ptr()))?))
}
pub(crate) fn transition_raises(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(agg_aggref_trans_raises(crate::pg::tagged(node)).map(u64::from)?)
}
pub(crate) fn unplanned_raises(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(safety::unplanned_node_may_raise_impl(crate::pg::planner_node(&node.as_ptr()))?))
}
pub(crate) fn plain_var(node: *mut PgNode) -> Result<u64, SiftError> {
    Ok((ast_helpers::plain_var_impl(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(node) }).as_ptr()) as usize
        as u64)
}
pub(crate) fn ungroup_expr<'pg>(query: NodeOpt<'pg>, expr: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    ast_helpers::ungroup_expr_impl(query, expr)
}
pub(crate) fn outer_vars(node: NodeOpt<'_>, allowed: i32) -> Result<u64, SiftError> {
    Ok(u64::from(ast_helpers::has_outer_vars_impl(node, allowed)?))
}
pub(crate) fn jsonb_srf(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(unsafe { pg_try_call(|| u64::from(sift_agg_has_jsonb_srf(node))) }?)
}
pub(crate) fn exact_bounded(node: NodeOpt<'_>, other: NodeOpt<'_>, third: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(unsafe {
        pg_try_call(|| {
            u64::from(sift_agg_cte_body_exact_bounded(node, PgListRef::from_raw(other.as_ptr().cast()), third))
        })
    }?)
}
pub(crate) fn quiet_subplan(node: NodeOpt<'_>, other: NodeOpt<'_>) -> Result<u64, SiftError> {
    subplan_is_quiet(node, other).map(u64::from)
}
pub(crate) fn having_safe(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(unsafe { sift_gset_having_safe(node) }.map(u64::from)?)
}
pub(crate) fn strip_arithmetic<'pg>(query: NodeOpt<'pg>, expr: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    crate::plan::pb::gsets::strip_bounded_arith_mut(crate::pg::tagged(expr), query).map(crate::pg::opt_abi)
}
pub(crate) fn sublinks(node: NodeOpt<'_>, other: u64) -> Result<Vec<NodeOpt<'_>>, SiftError> {
    let links = ast_helpers::collect_sublinks_impl(node, other as i32)?;
    Ok(links.iter().map(crate::pg::opt_abi).collect())
}
pub(crate) fn placeholder_below(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(rows_out::ph_below_join(node)))
}
pub(crate) fn pgexpr_exec(node: NodeOpt<'_>) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::expr::compile::pgexpr_exec_ptr(node.as_ptr().cast())?))
}
pub(crate) fn elem_reads<'pg>(node: NodeOpt<'pg>, other: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    unsafe {
        Ok(PgRef::from_raw(
            elem_reads_as_vars_impl({ PgRef::from_raw(node.as_ptr().cast()) }, {
                PgRef::from_raw(other.as_ptr().cast())
            })?
            .as_ptr()
            .cast(),
        ))
    }
}
pub(crate) fn tests_split<'pg>(node: NodeOpt<'pg>, other: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    crate::plan::pb::join_safety::tests_split_impl(node, crate::pg::tagged(other)).map(crate::pg::opt_abi)
}
pub(crate) fn case_when(node: u64, other: NodeOpt<'_>) -> Result<NodeOpt<'_>, SiftError> {
    let result = ast_helpers::case_when_impl(node, other)?;
    Ok(unsafe { PgRef::from_raw(crate::pg::node_ptr(result)) })
}
pub(crate) fn single_rel_query(node: *mut PgNode, other: *mut PgNode, third: u64) -> Result<*mut PgNode, SiftError> {
    ast_helpers::single_rel_query_impl(
        unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(node) },
        None,
        u64_p(other),
        unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(crate::pg::node_ptr(third).cast()) },
    )
    .map(|q| q.as_ptr().cast())
}
pub(crate) fn quiet_param(node: NodeOpt<'_>) -> Result<NodeOpt<'_>, SiftError> {
    quiet_param_impl(crate::pg::tagged(node)).map(crate::pg::opt_abi)
}
pub(crate) fn resolve_values<'pg>(node: NodeOpt<'pg>, other: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    crate::plan::pb::cte::resolve_values_rtes_rs(crate::plan::pb::typed(node), crate::plan::pb::node_list(other))
        .map(crate::pg::opt_abi)
}

use sift_pg_base::pg::borrow::PgRefOpt;
