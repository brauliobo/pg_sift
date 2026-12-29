use crate::plan::host::invoke;
use sift_abi::PgNode;
use sift_pg_base::pg::pg_try_call;
mod exists;
mod unnest;
pub use crate::hooks::{sift_conn_probe_batch, sift_conn_probe_begin};
pub use crate::hooks::{sift_jrnl_changed, sift_jrnl_inserted_rows, sift_jrnl_vouches};
use crate::plan::cte::cols_api;
use crate::plan::host::{inspect, operations, pg};
use core::ptr;
pub use exists::*;
pub use unnest::*;
#[cfg(feature = "host-pg")]
pub mod tail;

use crate::plan::host::inlines::scalar_op;
use core::ffi::c_int;

use sift_host::SiftError;

use super::{join_cb, u2p};
use crate::plan::host::fields::*;

pub use crate::hooks::{
    sift_agg_has_numeric_paths, sift_distinct_row_key, sift_dkey_null, sift_mem_alloc,
};
#[cfg(feature = "testing")]
pub use crate::hooks::{
    sift_mem_assert_within, sift_store_ops_for_oid, sift_store_ops_require, sift_text_bytes_equal,
};
pub use crate::ile::bounds_exists::agg_interval_day_bounds;
pub use crate::ile::call_raises_ops::{agg_btree_pair_user_proc, agg_type_user_compared};
pub use crate::ile::dim_keys::{
    sift_agg_dim_join_paths, sift_agg_dim_keys_join, sift_agg_dim_path,
};
pub use crate::ile::exists_split::{
    sift_agg_exists_collect_filter_dims, sift_agg_exists_in_stmt, sift_agg_exists_join,
    sift_agg_exists_join_clause, sift_agg_exists_main_unique, sift_agg_exists_split,
    sift_agg_exists_split_else, sift_agg_exists_subplan, sift_agg_exists_test_dim,
    sift_agg_exists_test_dim_of, sift_agg_exists_test_subplan,
};
pub use crate::ile::host_spec::{sift_agg_ext_new, sift_agg_spec_pack, sift_agg_spec_unpack};
pub use crate::ile::jsonb::{sift_agg_jsonb_expr_typeof_checked, sift_agg_strip_safe_json_casts};
pub use crate::ile::jsonb_exact::{
    sift_agg_test_dim_keys_exact_safe, sift_agg_unnest_tests_exact_safe,
};
pub use crate::ile::keys_src::{
    sift_agg_plan_scan_quals, sift_agg_rel_scannable, sift_agg_rescan_child, sift_agg_source_enter,
    sift_agg_table_spec_cost,
};
pub use crate::ile::safety::{
    agg_planned_qual_may_raise, agg_planned_rinfos_may_raise, agg_query_has_rls,
    agg_rel_security_ok, agg_rinfos_may_raise, agg_rte_has_rls, agg_sort_raises,
};
pub use crate::ile::safety_pred::{
    agg_node_may_raise, agg_node_null_on_null, agg_planned_expr_may_raise,
    agg_planned_expr_may_raise_after, agg_planned_query_has_outer_refs,
    agg_planned_support_call_may_raise, agg_planned_virtual_expr_may_raise_after,
    agg_query_aggs_may_raise, initplan_of,
};
pub use crate::ile::unique_key::{sift_agg_att_not_null, sift_agg_rel_unique_on};
pub use crate::ile::util::{
    sift_agg_rel_open, sift_agg_rel_ordered, sift_agg_rel_owned, sift_agg_rel_sorted_by,
    sift_agg_session_dependent,
};
pub use crate::plan::bridge::ast_helpers::sift_agg_plain_var;
pub use crate::plan::bridge::shells::{CSiftGraceJoin, sift_asof_close};
pub use crate::plan::bridge::shells_spill::{
    sift_gjoin_create, sift_gjoin_free, sift_gjoin_set_filter,
};
pub use crate::plan::cte::exports::{
    sift_agg_pg_derived_col, sift_agg_plan_doc_column, sift_agg_plan_json_vars,
    sift_agg_plan_read_column, sift_agg_plan_unnest_keys, sift_agg_read_of, sift_cte_fold_consts,
    sift_cte_func_series_nonempty, sift_cte_series_nonempty,
};
pub use crate::plan::dim::cache::sift_dimcache_whole_table;
pub use crate::plan::expr::lower::{
    sift_agg_input_add_value, sift_agg_input_add_var, sift_agg_input_init_info,
    sift_agg_input_init_rel, sift_agg_input_init_table,
};
pub use crate::plan::fuse::api::sift_agg_group_order_may_raise;
pub use crate::plan::group::node::{
    sift_agg_group_finish, sift_agg_group_free, sift_agg_group_new, sift_agg_group_new_within,
    sift_agg_group_next, sift_agg_group_update,
};
pub use crate::plan::group::order::{
    sift_agg_explain_groups, sift_agg_order_end, sift_agg_order_next, sift_agg_order_run,
};
pub use crate::plan::ir::emit_cost::{sift_agg_plan_rows_scan_price, sift_agg_star_dim_bytes};
pub use crate::plan::ir::extract_grain::sift_agg_compile_fact;
pub use crate::plan::join::grace::{
    sift_rs_gjoin_build, sift_rs_gjoin_build_done, sift_rs_gjoin_probe,
};
pub use crate::plan::join::grace_spill::sift_rs_gjoin_stats;
pub use crate::plan::node::datum::{
    sift_agg_result_put, sift_agg_result_vec_type, sift_agg_type_native, vec_datum_res,
};
pub use crate::plan::node::explain::sift_agg_explain_join_names;
pub use crate::plan::node::misc::{sift_agg_exec_begin, sift_agg_exec_reset};
pub use crate::plan::order::jsonb::sift_agg_json_cast_order_ok;
pub use crate::plan::pb::exports::card::{
    sift_agg_agg_cost, sift_agg_aggs_row_cost, sift_agg_base_lead_att, sift_agg_cte_root,
    sift_agg_dim_cost, sift_agg_join_dim_always_read, sift_agg_join_dim_quals_raise,
    sift_agg_join_eclasses_raise, sift_agg_join_key_share, sift_agg_join_path_always_read_first,
    sift_agg_join_rel_raises, sift_agg_key_skew, sift_agg_lead_heap_att, sift_agg_lookups_guess,
    sift_agg_quals_sel, sift_agg_read_cost, sift_agg_reads_other_score, sift_agg_series_quals,
    sift_agg_series_rte, sift_agg_series_seed,
};
pub use crate::plan::pb::exports::join::{
    sift_agg_join_dim_raises, sift_agg_join_fact_probe_quals,
    sift_agg_join_memoize_params_may_raise, sift_agg_stat_int_span,
};
pub use crate::plan::pb::exports::{
    sift_agg_arm_refused_cat, sift_agg_arm_refused_rows, sift_agg_group_exprs_of,
    sift_agg_group_spill_cost, sift_agg_lookup_keys_guess,
};
pub use crate::plan::pb::join_star::sift_agg_series_cost;
pub use crate::plan::qual::filter::{sift_agg_doc_present_var, sift_agg_guarded_qual};
pub use crate::plan::rewrites::partition::{sift_agg_fact_paths, sift_agg_partitioned_rel_ok};
pub use crate::plan::rewrites::path_build::{
    sift_agg_explain_count, sift_agg_explain_index, sift_agg_spec_collect_params,
};
pub use crate::plan::rewrites::plan::{sift_agg_compile_on, sift_agg_index_owned};
pub use crate::plan::s1::exports::{sift_agg_pgexpr_item, sift_agg_pgexpr_plan_ok};
pub use crate::plan::scope::route_plan::plan::{
    sift_agg_scope_route_attach, sift_agg_scope_route_price,
};
pub use crate::plan::scope::route_plan::{
    sift_agg_scope_route_build, sift_agg_scope_route_explain,
};
pub use crate::plan::scope::scan_shell::{
    sift_jpar_buf_append, sift_jpar_dsm_estimate, sift_jpar_dsm_init, sift_jpar_dsm_reinit,
    sift_jpar_finish_stats, sift_jpar_read_stats, sift_jpar_record_stats, sift_jpar_run_build,
    sift_jpar_worker_attach, sift_jpar_worker_work_mem,
};
pub use crate::plan::star::plan::sift_agg_star_column;
pub use crate::plan::star::run_exports::sift_agg_star_budget;
pub use crate::plan::tail::lateral_arms::{sift_agg_is_lateral_arm_case, sift_agg_short_mutator};
pub use crate::plan::tail::order_paths::sift_agg_order_push_paths;
pub use crate::plan::tail::topn_rows::{sift_agg_rows_add, sift_agg_rows_compile};
pub use crate::plan::unnest::cells::two_dead::sift_agg_two_dead_left_dim;
pub use crate::plan::unnest::exists::plan::{
    sift_agg_unnest_exists_seed, sift_agg_unnest_split_flag, sift_agg_unnest_test_info,
    sift_agg_unnest_test_ri, sift_agg_unnest_tests_beside, sift_agg_unnest_tests_seed,
};
pub use crate::plan::unnest::jsonb::sift_agg_unnest_rte_joined;
pub use crate::plan::unnest::jsonb_seed::{
    sift_agg_each_value_read, sift_agg_unnest_column, sift_agg_unnest_seed,
};
pub use crate::plan::unnest::plan::{
    sift_agg_quals_in_order, sift_agg_unnest_ready, sift_agg_unnest_where_order_unsafe,
};
pub use crate::plan::unnest::test_dim_plan::{
    sift_agg_unnest_seed_test_dims, sift_agg_unnest_test_elem_col,
};

pub fn tupdesc_attr(td: *mut PgNode, idx: u64) -> Result<[u64; 4], SiftError> {
    let tuple_attr = inspect::tuple_attr(td, idx as i64);
    Ok([
        tuple_attr.ty,
        tuple_attr.typmod,
        tuple_attr.collation,
        tuple_attr.flags,
    ])
}

pub fn node_errors(a: *mut PgNode, b: *mut PgNode, c: u64) -> Result<[u64; 4], SiftError> {
    let value = match c {
        0 => u64::from(crate::ile::safety_pred::node_may_raise_impl(a)?),
        1 => u64::from(crate::ile::safety_pred::node_nonstrict_impl(a)?),
        2 => u64::from(crate::ile::safety_pred::node_null_on_null_impl(a)?),
        3 => u64::from(crate::ile::safety::rinfos_may_raise_impl(a.cast())?),
        4 => u64::from(crate::ile::safety::query_has_rls_root_impl(a.cast())?),
        5 => u64::from(crate::ile::safety::root_rte_has_rls_impl(a.cast(), b)?),
        _ => u64::from(crate::ile::safety::rel_security_ok_impl(
            a.cast(),
            b.cast(),
        )?),
    };
    Ok([value, 0, 0, 0])
}
pub fn is_plain_var(a: *mut PgNode) -> Result<[u64; 4], SiftError> {
    let value = crate::plan::bridge::ast_helpers::plain_var_impl(a);
    Ok([(value) as usize as u64, 0, 0, 0])
}
pub fn strip_relabel_const(a: u64) -> Result<[u64; 4], SiftError> {
    let value = crate::plan::host::inlines::sift_strip_relabel_const(u2p(a)).cast_mut();
    Ok([(value) as usize as u64, 0, 0, 0])
}
pub fn aggregate_class(a: u64, c: u64) -> Result<[u64; 4], SiftError> {
    if c == 0 {
        return Ok([
            crate::plan::host::inlines::sift_agg_class(a),
            0,
            u64::from(crate::plan::node::datum::type_native(a as u32)?),
            0,
        ]);
    } else {
        return Ok([
            0,
            u64::from(a != 0 && crate::plan::bridge::ast_helpers::coll_det(a as u32)?),
            0,
            u64::from(a == 0 || crate::plan::bridge::ast_helpers::coll_det(a as u32)?),
        ]);
    }
}
pub fn result_type(a: u64, b: u64, c: *mut PgNode) -> Result<[u64; 4], SiftError> {
    return Ok([
        if a != 0 {
            u64::from(crate::plan::node::datum::result_vec_type(a as u32)?)
        } else {
            0
        },
        crate::plan::host::inlines::sift_vec_cell_size(b),
        if !c.is_null() {
            crate::plan::tail::rows_out::below_join_strip_mut(c)?
        } else {
            0
        },
        if !c.is_null() {
            u64::from(crate::plan::tail::rows_out::ph_below_join(c))
        } else {
            0
        },
    ]);
}
pub fn aggregate_errors(
    a: *mut PgNode,
    b: *mut PgNode,
    c: *mut PgNode,
) -> Result<[u64; 4], SiftError> {
    return Ok([
        if !a.is_null() {
            u64::from(cols_api::gen_raises_rs(a)?)
        } else {
            0
        },
        if !b.is_null() {
            crate::plan::host::invoke::bool_ptr(sift_agg_group_order_may_raise as *mut PgNode, b)?
        } else {
            0
        },
        if !c.is_null() {
            u64::from(crate::plan::host::inlines::sift_agg_ext_piped(c))
        } else {
            0
        },
        0,
    ]);
}
pub fn catalog() -> Result<[u64; 4], SiftError> {
    let ap = scalar_op(operations::join_exec, &[18])?;
    return Ok([ap.action, ap.tag, ap.timestamp, ap.flags]);
}
pub fn budgets(a: u64) -> Result<[u64; 4], SiftError> {
    return Ok([
        crate::plan::host::inlines::sift_hash_budget()?,
        crate::plan::host::inlines::sift_work_budget(),
        if a != 0 {
            crate::plan::host::invoke::u64_int(sift_agg_star_budget as *mut PgNode, a)?
        } else {
            0
        },
        0,
    ]);
}
pub fn rel_unique_on(a: *mut PgNode, b: u64, value0: *mut PgNode) -> Result<u64, SiftError> {
    let n = (b as u32 as i32).max(0) as usize;
    let ks = if value0.is_null() || n == 0 {
        &[]
    } else {
        // SAFETY: `value0` points to `n` live `CSiftAggKey` entries.
        unsafe { core::slice::from_raw_parts(value0.cast(), n) }
    };
    Ok(u64::from(crate::ile::unique_key::rel_unique_on_impl(
        a, ks,
    )?))
}
pub fn attribute_nulls(a: u64, b: u64) -> Result<[u64; 4], SiftError> {
    return Ok([
        u64::from(crate::ile::unique_key::att_not_null_impl(
            a as u32, b as i32,
        )?),
        u64::from(crate::plan::host::inlines::sift_att_notnull_validated(
            a, b as i64,
        )?),
        0,
        0,
    ]);
}
pub fn lateral_join_dim(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: u64,
    value1: *mut PgNode,
    value2: u64,
) -> Result<u64, SiftError> {
    let sh = value1.cast::<crate::plan::abi::join::CSiftAggJoinShape>();
    // SAFETY: `sh` is a live `CSiftAggJoinShape` from the caller.
    let nd = unsafe { (*sh).nd };
    Ok(u64::from(crate::ile::lat_plan::lateral_join_dim_impl(
        a.cast(),
        a,
        ptr::null(),
        b,
        value0 as u32,
        sh,
        value2 as i32,
        false,
        ptr::null(),
        0,
        nd,
    )?))
}
pub fn explain_group(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    let mut ap = operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [14], p = [a, b])?;
    Ok(ap.action)
}
pub fn group_next(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
) -> Result<[u64; 4], SiftError> {
    let value = unsafe {
        pg_try_call(|| u64::from(sift_agg_group_next(a.cast(), b.cast(), value0.cast())))
    }?;
    Ok([value, 0, 0, 0])
}
pub fn run_ordered_groups(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let cb = join_cb(6)?;
    crate::plan::host::invoke::ptr_ptr_ptr_ptr_ptr_ptr_ptr(
        sift_agg_order_run as *mut sift_abi::PgNode,
        a,
        b,
        value0,
        ptr::null_mut(),
        cb,
        value1,
    )
}
pub fn run_parallel_join(
    a: *mut PgNode,
    b: u64,
    value0: u64,
    value1: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let args = [value0 as usize as *mut PgNode, value1];
    let mut ap = operations::ApJoinExec {
        action: 10,
        tag: b,
        join: a.cast(),
        context: join_cb(4)?.cast(),
        output: join_cb(5)?.cast(),
        input: args.as_ptr().cast_mut().cast(),
        ..Default::default()
    };
    operations::join_exec(&mut ap)?;
    Ok(ap.join.cast())
}
pub fn jpar_dsm_estimate(a: u64, b: u64) -> Result<[*mut PgNode; 4], SiftError> {
    let value = unsafe { sift_jpar_dsm_estimate(a, b as i32) } as *mut PgNode;
    Ok([value, ptr::null_mut(), ptr::null_mut(), ptr::null_mut()])
}
pub fn detoast_range_datum(d: u64) -> Result<*mut PgNode, SiftError> {
    pg::range_value(d)
}
pub fn type_user_compared(a: u64) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::call_raises_ops::type_user_compared_impl(a as u32)?,
    ))
}
pub fn btree_pair_user_proc(a: u64, b: u64, value0: u64) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::call_raises_ops::btree_pair_user_proc_impl(a as u32, b as u32, value0 as u32)?,
    ))
}
pub fn query_sorts_raise(a: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::query_sorts_raise_impl(u2p(
        a,
    ))?))
}
pub fn coll_det(a: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::agg_coll_det(a)?))
}
pub fn op_strategies(a: u64) -> Result<*mut PgNode, SiftError> {
    Ok(crate::plan::host::inlines::sift_op_strategies(a)?)
}
pub fn int_key(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_int_key(a, b) as u64)
}
pub fn int_key_datum(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_int_key_datum(a, b as i64))
}
pub fn rel_ordered(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::util::rel_ordered_impl(
        a as u32,
        b != 0,
    )?))
}
pub fn rel_scannable(a: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::keys_src::rel_scannable_impl(
        a as u32,
    )?))
}
pub fn rel_owned(a: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::util::rel_owned_impl(
        a as u32,
        1 != 0,
    )?))
}
pub fn call_short_mutator(a: &mut [*mut PgNode; 5]) -> Result<*mut PgNode, SiftError> {
    Ok(unsafe {
        pg_try_call(|| {
            (sift_agg_short_mutator(
                (a[0]).cast(),
                (a[1]).cast(),
                (a[2]).cast(),
                (a[3]).cast(),
                (a[4]).cast(),
            ))
            .cast::<sift_abi::PgNode>()
        })
    }?)
}
pub fn planned_qual_may_raise(a: *mut PgNode, b: u64) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::planned_expr_may_raise_after_impl(
            a.cast(),
            b as usize as *mut PgNode,
            ptr::null_mut(),
        )?,
    ))
}
pub fn planned_support_call_may_raise(
    a: *mut PgNode,
    b: u64,
    value0: *mut PgNode,
    value1: u64,
    value2: u64,
) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::planned_support_call_may_raise_impl(
            a.cast(),
            b as u32,
            value0,
            value1 as u32,
            value2 as u32,
        )?,
    ))
}
pub fn planned_expr_may_raise(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::planned_expr_may_raise_impl(a.cast(), b)?,
    ))
}
pub fn planned_expr_may_raise_after(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::planned_expr_may_raise_after_impl(a.cast(), b, value0)?,
    ))
}
pub fn planned_virtual_expr_may_raise_after(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::planned_virtual_expr_may_raise_after_impl(a.cast(), b, value0)?,
    ))
}
pub fn planned_rinfos_may_raise(a: u64, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety::planned_rinfos_may_raise_impl(a as usize as *mut _, b.cast())?,
    ))
}
pub fn root_rte_has_rls(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::root_rte_has_rls_impl(
        a.cast(),
        b,
    )?))
}
pub fn query_has_rls_root(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::query_has_rls_root_impl(
        a.cast(),
    )?))
}
pub fn node_may_raise(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety_pred::node_may_raise_impl(a)?))
}
pub fn rel_security_ok(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::rel_security_ok_impl(
        a.cast(),
        b.cast(),
    )?))
}
pub fn node_nonstrict(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety_pred::node_nonstrict_impl(a)?))
}
pub fn rinfos_may_raise(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::rinfos_may_raise_impl(
        a.cast(),
    )?))
}
pub fn refused_at(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::agg_refused_at(
        a,
        12,
        ptr::null_mut(),
    )))
}
pub fn query_aggs_may_raise(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::query_aggs_may_raise_impl(a)?,
    ))
}
pub fn sort_raises(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::sort_raises_impl(
        a.cast(),
        b.cast(),
    )?))
}
pub fn query_expr_may_raise(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::query_expr_may_raise_impl(a, b)?,
    ))
}
pub fn planned_query_has_outer_refs(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::planned_query_has_outer_refs_impl(a.cast())?,
    ))
}
pub fn pgexpr_plan_ok(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(unsafe { pg_try_call(|| u64::from(sift_agg_pgexpr_plan_ok(a.cast(), b.cast()))) }?)
}
pub fn spec_unpack(a: *mut PgNode, b: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    crate::ile::host_spec::spec_unpack_impl(a.cast(), b.cast()).map(|p| p.cast())
}
pub fn spec_pack(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    crate::ile::host_spec::spec_pack_impl(a.cast())
}
pub fn session_dependent(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::util::packed_expr_matches(a, false)?))
}
pub fn has_numeric_paths(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(crate::plan::host::invoke::bool_ptr(
        sift_agg_has_numeric_paths as *mut PgNode,
        a,
    )?)
}
pub fn piped_keeps_fact(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(cols_api::piped_keeps_fact_rs(a)?))
}
pub fn ext_new() -> Result<*mut PgNode, SiftError> {
    Ok(unsafe { sift_agg_ext_new() }?.cast())
}
pub fn vn_rewrite_tlist(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(crate::plan::host::inlines::sift_vn_rewrite_tlist(a)?)
}
pub fn vn_rewrite_aggs(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(crate::plan::host::inlines::sift_vn_rewrite_aggs(a)?)
}
pub fn star_dim_bytes(
    a: u64,
    b: u64,
    value0: *mut PgNode,
    value1: u64,
    value2: u64,
    value3: u64,
    value4: u64,
    value5: u64,
) -> Result<u64, SiftError> {
    Ok(
        crate::plan::host::invoke::f64_u32_u32_ptr_int_f64_f64_f64_u64(
            sift_agg_star_dim_bytes as *mut PgNode,
            a,
            b,
            value0,
            value1,
            value2,
            (value3 as i32 as f64).to_bits(),
            value4,
            value5,
        )?,
    )
}
pub fn rte_stored(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::sift_agg_rte_stored(
        a,
    )))
}
pub fn rel_sorted_by(a: u64, b: u64, value0: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::util::rel_sorted_by_impl(
        a as u32,
        b != 0,
        value0.cast(),
        2,
    )?))
}
pub fn index_owned(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::rewrites::plan::index_owned_impl(
        a.cast(),
    )?))
}
pub fn cte_root(a: *mut PgNode, b: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    crate::plan::pb::cost_share::export_cte_root(a, b)
}
pub fn dim_cost(a: *mut PgNode, b: *mut PgNode, value0: *mut PgNode) -> Result<u64, SiftError> {
    Ok(crate::plan::pb::read_plan::export_dim_cost(a, b, value0.cast())?.to_bits())
}
pub fn key_skew(a: *mut PgNode, b: *mut PgNode, value0: u64) -> Result<u64, SiftError> {
    Ok(
        crate::plan::pb::price::key_skew_or_excess(a.cast(), b.cast(), value0 as i16, None)?
            .to_bits(),
    )
}
pub fn lookup_keys_guess(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: u64,
    value1: *mut PgNode,
) -> Result<u64, SiftError> {
    Ok(crate::plan::pb::cost_share::export_lookup_keys_guess(
        a,
        b.cast(),
        value1.cast(),
        value0 as i16,
    )?
    .to_bits())
}
pub fn lookups_guess(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: u64,
    value3: u64,
) -> Result<u64, SiftError> {
    Ok(crate::plan::pb::cost_share::export_lookups_guess(
        a,
        b.cast(),
        value0,
        value1,
        value2 as i32,
        f64::from_bits(value3),
    )?
    .to_bits())
}
pub fn read_cost(a: *mut PgNode, b: *mut PgNode, value0: *mut PgNode) -> Result<u64, SiftError> {
    Ok(crate::plan::pb::read_plan::export_read_cost(a, b, value0.cast())?.to_bits())
}
pub fn dim_path(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
    value1: u64,
    value2: u64,
    value3: *mut PgNode,
    value4: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    Ok(unsafe {
        sift_agg_dim_path(
            a.cast(),
            (b).cast_const().cast(),
            value0.cast(),
            (value1) as u32,
            (value2) as i32,
            (value3).cast_const().cast(),
            (value4).cast_const().cast(),
        )
    }
    .map(|p| p.cast::<sift_abi::PgNode>())?)
}
pub fn dim_project_pexprs(
    a: *mut PgNode,
    b: u64,
    value0: *mut PgNode,
    value1: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    crate::plan::star::plan_core::dim_project_pexprs(a, b as c_int, value0, value1)
}
pub fn dim_join_paths(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: u64,
) -> Result<*mut PgNode, SiftError> {
    Ok(unsafe {
        sift_agg_dim_join_paths(
            a.cast(),
            b.cast(),
            value0.cast(),
            value1.cast(),
            (value2) != 0,
        )
    }
    .map(|p| p.cast::<sift_abi::PgNode>())?)
}
pub fn is_lateral_arm_case(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(crate::plan::host::invoke::bool_ptr_ptr(
        sift_agg_is_lateral_arm_case as *mut PgNode,
        a,
        b,
    )?)
}
pub fn group_exprs_of(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    crate::plan::pb::core::group_exprs_of_rs(a.cast())
}
pub fn json_cast_order_ok(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::order::jsonb::json_cast_order_ok_impl(a.cast())?,
    ))
}
pub fn two_dead_left_dim(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(i64::from(crate::plan::unnest::cells::two_dead::two_dead_left_dim_impl(a.cast())?) as u64)
}
pub fn jsonb_expr_typeof_checked(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: u64,
    value1: u64,
    value2: *mut PgNode,
) -> Result<u64, SiftError> {
    Ok(unsafe {
        pg_try_call(|| {
            u64::from(sift_agg_jsonb_expr_typeof_checked(
                a.cast(),
                b.cast(),
                (value0) as u32,
                (value1 as usize as *mut PgNode).cast(),
                value2.cast(),
            ))
        })
    }?)
}
pub fn strip_safe_json_casts(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok((unsafe {
        pg_try_call(|| {
            (sift_agg_strip_safe_json_casts(a.cast(), b.cast())).cast::<sift_abi::PgNode>()
        })
    }?) as usize as u64)
}
pub fn plan_base_relids(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok((crate::plan::pb::core::plan_base_relids_rs(a.cast(), b.cast())?) as usize as u64)
}
pub fn plan_fact_ok(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::pb::core::plan_fact_ok_rs(
        a.cast(),
        b.cast(),
    )?))
}
pub fn partitioned_rel_ok(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::rewrites::partition::partitioned_rel_ok_impl(a, b)?,
    ))
}
pub fn plan_query_ok(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::pb::core::plan_query_ok_rs(
        a.cast(),
        b.cast(),
    )?))
}
pub fn aggs_row_cost(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(crate::plan::pb::cost_scan::aggs_row_cost_rs(a.cast(), b.cast_const().cast())?.to_bits())
}
pub fn plan_scan_quals(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
) -> Result<u64, SiftError> {
    Ok(unsafe {
        pg_try_call(|| u64::from(sift_agg_plan_scan_quals(a.cast(), b.cast(), value0.cast())))
    }?)
}
pub fn input_add_var(a: *mut PgNode, b: u64) -> Result<u64, SiftError> {
    Ok(unsafe {
        pg_try_call(|| {
            (sift_agg_input_add_var(a.cast(), (b as usize as *mut PgNode).cast())) as i64 as u64
        })
    }?)
}
pub fn input_add_value(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(unsafe { pg_try_call(|| (sift_agg_input_add_value(a.cast(), b.cast())) as i64 as u64) }?)
}
pub fn rel_open(a: *mut PgNode, b: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(unsafe {
        pg_try_call(|| {
            (sift_agg_rel_open(a.cast(), b.cast(), ptr::null_mut(), true))
                .cast::<sift_abi::PgNode>()
        })
    }?)
}
pub fn group_new(
    a: *mut PgNode,
    b: *mut PgNode,
    value1: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    Ok(unsafe {
        pg_try_call(|| {
            (sift_agg_group_new(a.cast(), b.cast(), value1.cast())).cast::<sift_abi::PgNode>()
        })
    }?)
}
pub fn group_new_within(
    a: *mut PgNode,
    b: *mut PgNode,
    value1: *mut PgNode,
    value2: u64,
) -> Result<*mut PgNode, SiftError> {
    Ok(crate::plan::host::invoke::ptr_ptr_ptr_ptr_u64(
        sift_agg_group_new_within as *mut PgNode,
        a,
        b,
        value1,
        value2,
    )?)
}
pub fn order_next(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    Ok(unsafe { pg_try_call(|| u64::from(sift_agg_order_next(a.cast(), b.cast()))) }?)
}
pub fn gjoin_create(
    a: *mut PgNode,
    b: u64,
    value0: u64,
    value1: u64,
) -> Result<*mut PgNode, SiftError> {
    Ok(unsafe { sift_gjoin_create(a, b as u32, value0, value1) }?.cast())
}
pub fn gjoin_stats(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(
        unsafe { sift_rs_gjoin_stats((*a.cast::<CSiftGraceJoin>()).rs) }
            .cast_mut()
            .cast(),
    )
}
pub fn jpar_buf_append(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: u64,
    value1: u64,
    value2: *mut PgNode,
    value3: *mut PgNode,
) -> Result<u64, SiftError> {
    Ok(u64::from(unsafe {
        sift_jpar_buf_append(
            a,
            b,
            value0 as u32,
            value1 != 0,
            value2,
            (value3 as usize as u64) as u32,
        )
    }))
}
pub fn jpar_worker_work_mem(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(unsafe { sift_jpar_worker_work_mem(a) })
}
pub fn jpar_worker_attach(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(unsafe { sift_jpar_worker_attach(a) })
}
