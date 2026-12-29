use super::*;
use crate::ile::{call_raises, safety};
use crate::plan::bridge::{ast_helpers, pg};
use crate::plan::node::datum;
use crate::plan::qual::jsonb;
use crate::plan::tail::rows_out;
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::pg_try_call;
use sift_plan_ir::pg_ast::PgPtr;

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
    Ok(u64::from(safety::query_sorts_raise_impl(node.raw.cast())?))
}
pub(crate) fn query_reads_rls(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety::query_reads_rls_impl(node.raw.cast())?))
}
pub(crate) fn rte_has_rls(node: PgPtr, other: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety::rte_has_rls_impl(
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
    Ok(unsafe {
        pg_try_call(|| {
            u64::from(agg_aggref_raises(
                (node as usize as *mut sift_abi::PgNode).cast(),
            ))
        })
    }?)
}
pub(crate) fn limit_raises(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::limit_raises_impl(node.raw.cast())?))
}
pub(crate) fn rte_raises(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(call_raises::rte_raises_itself_impl(
        node.raw.cast(),
    )?))
}

pub(crate) fn node_quiet(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::node_quiet_impl(node)?))
}

pub(crate) fn has_param(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::has_any_param_impl(node.raw.cast())?))
}
pub(crate) fn exec_param(node: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::node_has_exec_param_impl(
        node.raw.cast(),
    )?))
}
pub(crate) fn user_compared(node: u64) -> Result<u64, SiftError> {
    Ok(unsafe { pg_try_call(|| u64::from(agg_type_user_compared((node) as u32))) }?)
}
pub(crate) fn sort_raises(node: PgPtr, other: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(safety::sort_raises_impl(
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
pub(crate) fn has_jsonb(node: u64) -> Result<u64, SiftError> {
    Ok(u64::from(jsonb::expr_has_jsonb(node)?))
}
pub(crate) fn number_cast(node: u64) -> Result<u64, SiftError> {
    Ok(u64::from(sift_agg_jsonb_number_cast(node as u32)))
}
pub(crate) fn placeholder_above(node: u64) -> Result<*mut PgNode, SiftError> {
    Ok(unsafe {
        pg_try_call(|| {
            (sift_agg_placeholder_above_join((node as usize as *mut sift_abi::PgNode).cast()))
                .cast::<sift_abi::PgNode>()
        })
    }?
    .cast())
}
pub(crate) fn outer_refs(node: PgPtr, other: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety_pred::outer_refs_node_impl(
        node.raw.cast(),
        other as i32,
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
    Ok(u64::from(datum::type_native(node as u32)?)
        | (u64::from(type_generic(node as u32)?) << 1)
        | (u64::from(sift_dkey_datum_type(node as u32)) << 2)
        | (u64::from(genkey_supported(node as u32)?) << 3))
}
pub(crate) fn external_param(
    node: u64,
    other: u64,
    third: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(extern_param(1, node, other, third)?)
}
pub(crate) fn range_ref(node: u64) -> Result<u64, SiftError> {
    pg::make_rtr(node as u32)
}
pub(crate) fn store_ops(node: u64, other: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(unsafe {
        pg_try_call(|| {
            (sift_store_ops_for_oid((node) as u32, other != 0))
                .cast_mut()
                .cast::<sift_abi::PgNode>()
        })
    }?)
}
pub(crate) fn derives_raising(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::call_raises::query_derives_raising_impl(node)?,
    ))
}
pub(crate) fn dropped_raises(
    node: *mut sift_abi::PgNode,
    other: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(unsafe { agg_query_dropped_may_raise(node.cast(), other.cast()) }.map(u64::from)?)
}
pub(crate) fn query_outer_refs(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::outer_refs_impl(
        ptr::null_mut(),
        0,
        node,
        true,
    )?))
}
pub(crate) fn query_raises(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::cte_query_may_raise_impl(node)?))
}
pub(crate) fn query_raises_except(
    node: *mut sift_abi::PgNode,
    other: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(u64::from(safety_pred::cte_query_may_raise_except_impl(
        node,
        other.cast(),
    )?))
}
pub(crate) fn transition_raises(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(unsafe { agg_aggref_trans_raises((node).cast_const().cast()) }.map(u64::from)?)
}
pub(crate) fn unplanned_raises(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(unsafe { pg_try_call(|| u64::from(agg_unplanned_node_may_raise(node.cast()))) }?)
}
pub(crate) fn plain_var(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok((ast_helpers::plain_var_impl(node)) as usize as u64)
}
pub(crate) fn ungroup_expr(
    node: *mut sift_abi::PgNode,
    other: *mut sift_abi::PgNode,
) -> Result<*mut PgNode, SiftError> {
    Ok(ast_helpers::ungroup_expr_impl(node, other)? as usize as *mut PgNode)
}
pub(crate) fn outer_vars(node: *mut sift_abi::PgNode, other: u64) -> Result<u64, SiftError> {
    Ok(u64::from(ast_helpers::has_outer_vars_impl(
        node,
        other as i32,
    )?))
}
pub(crate) fn jsonb_srf(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(unsafe { pg_try_call(|| u64::from(sift_agg_has_jsonb_srf(node.cast()))) }?)
}
pub(crate) fn exact_bounded(
    node: *mut sift_abi::PgNode,
    other: *mut sift_abi::PgNode,
    third: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(unsafe {
        pg_try_call(|| {
            u64::from(sift_agg_cte_body_exact_bounded(
                node.cast(),
                other.cast(),
                third.cast(),
            ))
        })
    }?)
}
pub(crate) fn drop_restated(
    node: *mut sift_abi::PgNode,
    other: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(crate::plan::host::invoke::bool_ptr_ptr(
        sift_agg_cte_drop_restated as *mut sift_abi::PgNode,
        node,
        other,
    )?)
}
pub(crate) fn quiet_subplan(
    node: *mut sift_abi::PgNode,
    other: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(unsafe { pg_try_call(|| u64::from(sift_agg_subplan_is_quiet(node.cast(), other.cast()))) }?)
}
pub(crate) fn having_safe(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(unsafe { sift_gset_having_safe(node.cast()) }.map(u64::from)?)
}
pub(crate) fn strip_arithmetic(
    node: *mut sift_abi::PgNode,
    other: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(
        unsafe { sift_gset_strip_bounded_arith(node.cast(), other.cast()) }
            .map(|p| p.cast::<sift_abi::PgNode>())?,
    )
}
pub(crate) fn sublinks(
    node: *mut sift_abi::PgNode,
    other: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(ast_helpers::collect_sublinks_impl(node, other as i32)?)
}
pub(crate) fn placeholder_below(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(rows_out::ph_below_join(node)))
}
pub(crate) fn pgexpr_exec(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(unsafe { pg_try_call(|| u64::from(sift_agg_pgexpr_exec(node.cast()))) }?)
}
pub(crate) fn elem_reads(
    node: *mut sift_abi::PgNode,
    other: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(crate::plan::host::invoke::ptr_ptr_ptr(
        sift_agg_elem_reads_as_vars as *mut sift_abi::PgNode,
        node,
        other,
    )?)
}
pub(crate) fn tests_split(
    node: *mut sift_abi::PgNode,
    other: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(unsafe { sift_agg_tests_split(node.cast(), other.cast()) }
        .map(|p| p.cast::<sift_abi::PgNode>())?)
}
pub(crate) fn case_when(
    node: u64,
    other: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(ast_helpers::case_when_impl(node, other)? as usize as *mut sift_abi::PgNode)
}
pub(crate) fn single_rel_query(
    node: *mut sift_abi::PgNode,
    other: *mut sift_abi::PgNode,
    third: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(unsafe {
        pg_try_call(|| {
            (sift_agg_single_rel_query(
                node.cast(),
                ptr::null_mut(),
                other.cast(),
                (third as usize as *mut sift_abi::PgNode).cast(),
            ))
            .cast::<sift_abi::PgNode>()
        })
    }?)
}
pub(crate) fn quiet_param(node: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(unsafe { sift_agg_quiet_param((node).cast_const().cast()) }
        .map(|p| p.cast::<sift_abi::PgNode>())?)
}
pub(crate) fn resolve_values(
    node: *mut sift_abi::PgNode,
    other: *mut sift_abi::PgNode,
) -> Result<*mut PgNode, SiftError> {
    Ok(
        unsafe { sift_cte_resolve_values_rtes(node.cast(), other.cast()) }
            .map(|p| p.cast::<sift_abi::PgNode>())?
            .cast(),
    )
}
