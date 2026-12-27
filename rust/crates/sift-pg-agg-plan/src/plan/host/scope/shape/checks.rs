use super::*;
use sift_plan_ir::pg_ast::PgPtr;
pub(crate) fn query_expr_raises(node: PgPtr, other: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::query_expr_may_raise_impl(
        node.raw.cast(),
        other.raw.cast(),
    )?))
}

pub(crate) fn query_qual_raises(node: PgPtr, other: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::query_qual_may_raise_impl(
        node.raw.cast(),
        other.raw.cast(),
    )?))
}

pub(crate) fn sorts_raise(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::query_sorts_raise_impl(
        node.raw.cast(),
    )?))
}

pub(crate) fn derives_raising(node: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(agg_query_derives_raising, bool_ptr, node)?)
}

pub(crate) fn dropped_raises(node: u64, other: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        agg_query_dropped_may_raise,
        bool_ptr_ptr,
        node,
        other
    )?)
}

pub(crate) fn query_outer_refs(node: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(agg_query_has_outer_refs, bool_ptr, node)?)
}

pub(crate) fn query_reads_rls(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::query_reads_rls_impl(
        node.raw.cast(),
    )?))
}

pub(crate) fn rte_has_rls(node: PgPtr, other: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::rte_has_rls_impl(
        node.raw.cast(),
        other.raw.cast(),
        false,
    )?))
}

pub(crate) fn query_one_row(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::query_one_row_impl(node.raw.cast())?))
}

pub(crate) fn query_extern_param(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::query_has_extern_param_impl(
        node.raw.cast(),
    )?))
}

pub(crate) fn query_raises(node: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(agg_cte_query_may_raise, bool_ptr, node)?)
}

pub(crate) fn query_raises_except(node: u64, other: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        agg_cte_query_may_raise_except,
        bool_ptr_ptr,
        node,
        other
    )?)
}

pub(crate) fn body_raises(
    node: PgPtr,
    other: PgPtr,
    third: PgPtr,
    fourth: PgPtr,
    fifth: u64,
) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::cte_body_expr_may_raise_stack_impl(
        node.raw.cast(),
        other.raw.cast(),
        third.raw.cast(),
        fourth.raw.cast(),
        fifth != 0,
    )?))
}

pub(crate) fn agg_raises(node: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(agg_aggref_raises, bool_ptr, node)?)
}

pub(crate) fn transition_raises(node: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(agg_aggref_trans_raises, bool_ptr, node)?)
}

pub(crate) fn limit_raises(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::limit_raises_impl(node.raw.cast())?))
}

pub(crate) fn rte_raises(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::call_raises::rte_raises_itself_impl(
        node.raw.cast(),
    )?))
}

pub(crate) fn node_quiet(node: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(agg_node_quiet, bool_ptr, node)?)
}

pub(crate) fn has_param(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::has_any_param_impl(node.raw.cast())?))
}

pub(crate) fn exec_param(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::node_has_exec_param_impl(
        node.raw.cast(),
    )?))
}

pub(crate) fn unplanned_raises(node: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(agg_unplanned_node_may_raise, bool_ptr, node)?)
}

pub(crate) fn user_compared(node: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(agg_type_user_compared, bool_u32, node)?)
}

pub(crate) fn sort_raises(node: PgPtr, other: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::sort_raises_impl(
        node.raw.cast(),
        other.raw.cast(),
    )?))
}

pub(crate) fn planned_raises(node: PgPtr, other: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::planned_expr_may_raise_impl(
        node.raw.cast(),
        other.raw.cast(),
    )?))
}

pub(crate) fn virtual_opt(node: PgPtr, other: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::planned_virtual_opt_impl(
        node.raw.cast(),
        other.raw.cast(),
        false,
    )?))
}

pub(crate) fn plain_var(node: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::bridge::ast_helpers::plain_var_impl(node))
}

pub(crate) fn ungroup_expr(node: u64, other: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::bridge::ast_helpers::ungroup_expr_impl(
        node, other,
    )?)
}

pub(crate) fn outer_vars(node: u64, other: u64) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::bridge::ast_helpers::has_outer_vars_impl(node, other as i32)?,
    ))
}

pub(crate) fn jsonb_srf(node: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(sift_agg_has_jsonb_srf, bool_ptr, node)?)
}

pub(crate) fn exact_bounded(node: u64, other: u64, third: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        sift_agg_cte_body_exact_bounded,
        bool_ptr_ptr_ptr,
        node,
        other,
        third
    )?)
}

pub(crate) fn drop_restated(node: u64, other: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        sift_agg_cte_drop_restated,
        bool_ptr_ptr,
        node,
        other
    )?)
}

pub(crate) fn quiet_subplan(node: u64, other: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        sift_agg_subplan_is_quiet,
        bool_ptr_ptr,
        node,
        other
    )?)
}

pub(crate) fn having_safe(node: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(sift_gset_having_safe, bool_ptr, node)?)
}

pub(crate) fn strip_arithmetic(node: u64, other: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        sift_gset_strip_bounded_arith,
        ptr_ptr_ptr,
        node,
        other
    )?)
}

pub(crate) fn sublinks(node: u64, other: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::bridge::ast_helpers::collect_sublinks_impl(
        node,
        other as i32,
    )?)
}

pub(crate) fn has_jsonb(node: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::qual::jsonb::expr_has_jsonb(node)?))
}

pub(crate) fn number_cast(node: u64) -> Result<u64, SiftError> {
    Ok(u64::from(sift_agg_jsonb_number_cast(node as u32)))
}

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

pub(crate) fn placeholder_above(node: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        sift_agg_placeholder_above_join,
        ptr_ptr,
        node
    )?)
}

pub(crate) fn placeholder_below(node: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::tail::rows_out::ph_below_join(node)))
}

pub(crate) fn pgexpr_exec(node: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(sift_agg_pgexpr_exec, bool_ptr, node)?)
}

pub(crate) fn elem_reads(node: u64, other: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        sift_agg_elem_reads_as_vars,
        ptr_ptr_ptr,
        node,
        other
    )?)
}

pub(crate) fn tests_split(node: u64, other: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        sift_agg_tests_split,
        ptr_ptr_ptr,
        node,
        other
    )?)
}

pub(crate) fn outer_refs(node: PgPtr, other: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety_pred::outer_refs_node_impl(
        node.raw.cast(),
        other as c_int,
    )?))
}

pub(crate) fn may_raise(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::node_may_raise_impl(
        node.raw.cast(),
    )?))
}

pub(crate) fn nonstrict(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety_pred::node_nonstrict_impl(
        node.raw.cast(),
    )?))
}

pub(crate) fn type_support(node: u64) -> Result<u64, SiftError> {
    Ok({
        u64::from(crate::plan::node::datum::type_native(node as u32)?)
            | (u64::from(type_generic(node as u32)?) << 1)
            | (u64::from(sift_dkey_datum_type(node as u32)) << 2)
            | (u64::from(genkey_supported(node as u32)?) << 3)
    })
}

pub(crate) fn external_param(node: u64, other: u64, third: u64) -> Result<u64, SiftError> {
    Ok(p2u(extern_param(1, node, other, third)?))
}

pub(crate) fn range_ref(node: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::bridge::pg::make_rtr(node as u32)?)
}

pub(crate) fn case_when(node: u64, other: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::bridge::ast_helpers::case_when_impl(
        node, other,
    )?)
}

pub(crate) fn single_rel_query(node: u64, other: u64, third: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        sift_agg_single_rel_query,
        ptr_ptr_ptr_ptr_ptr,
        node,
        0,
        other,
        third
    )?)
}

pub(crate) fn quiet_param(node: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(sift_agg_quiet_param, ptr_ptr, node)?)
}

pub(crate) fn store_ops(node: u64, other: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        sift_store_ops_for_oid,
        ptr_u32_bool,
        node,
        u64::from(other != 0)
    )?)
}

pub(crate) fn resolve_values(node: u64, other: u64) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        sift_cte_resolve_values_rtes,
        ptr_ptr_ptr,
        node,
        other
    )?)
}
