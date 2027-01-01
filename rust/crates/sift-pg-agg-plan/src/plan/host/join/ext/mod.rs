use crate::plan::host::{operations, pg};
use sift_abi::PgNode;
use sift_pg_base::pg::pg_try_call;
mod exists;
mod unnest;
pub use crate::hooks::{sift_conn_probe_batch, sift_conn_probe_begin};
use core::ptr;
pub use exists::*;
pub use unnest::*;
#[cfg(feature = "host-pg")]
pub mod tail;

use crate::plan::host::inlines::scalar_op;

use sift_host::SiftError;

use super::join_cb;

pub use crate::hooks::{sift_agg_has_numeric_paths, sift_mem_alloc};
#[cfg(feature = "testing")]
pub use crate::hooks::{sift_mem_assert_within, sift_store_ops_require, sift_text_bytes_equal, store_ops_for_oid};
pub use crate::ile::bounds_exists::agg_interval_day_bounds;
pub use crate::ile::dim_keys::{sift_agg_dim_join_paths, sift_agg_dim_keys_join, sift_agg_dim_path};
pub use crate::ile::exists_split::{
    sift_agg_exists_in_stmt, sift_agg_exists_join, sift_agg_exists_join_clause, sift_agg_exists_split,
};
pub use crate::ile::host_spec::{sift_agg_spec_pack, sift_agg_spec_unpack};
pub use crate::ile::jsonb::sift_agg_strip_safe_json_casts;
pub use crate::ile::jsonb_exact::{sift_agg_test_dim_keys_exact_safe, sift_agg_unnest_tests_exact_safe};
pub use crate::ile::keys_src::{
    sift_agg_plan_scan_quals, sift_agg_rescan_child, sift_agg_source_enter, sift_agg_table_spec_cost,
};
pub use crate::ile::safety::agg_type_user_compared;
pub use crate::ile::safety::{agg_node_may_raise, agg_node_null_on_null, agg_planned_expr_may_raise, initplan_of};
pub use crate::ile::safety::{
    agg_planned_qual_may_raise, agg_planned_rinfos_may_raise, agg_query_has_rls, agg_rel_security_ok, agg_sort_raises,
};
pub use crate::ile::unique_key::sift_agg_rel_unique_on;
pub use crate::ile::util::{
    sift_agg_rel_open, sift_agg_rel_ordered, sift_agg_rel_owned, sift_agg_rel_sorted_by, sift_agg_session_dependent,
};
pub use crate::plan::bridge::shells::{CSiftGraceJoin, sift_asof_close};
pub use crate::plan::bridge::shells_spill::{sift_gjoin_create, sift_gjoin_free, sift_gjoin_set_filter};
pub use crate::plan::cte::exports::{
    func_series_nonempty, sift_agg_plan_json_vars, sift_agg_plan_read_column, sift_cte_fold_consts,
    sift_cte_series_nonempty,
};
pub use crate::plan::expr::lower::{
    sift_agg_input_add_value, sift_agg_input_add_var, sift_agg_input_init_info, sift_agg_input_init_rel,
    sift_agg_input_init_table,
};
pub use crate::plan::group::node::{
    sift_agg_group_finish, sift_agg_group_free, sift_agg_group_new, sift_agg_group_new_within, sift_agg_group_next,
    sift_agg_group_update,
};
pub use crate::plan::group::order::{
    sift_agg_explain_groups, sift_agg_order_end, sift_agg_order_next, sift_agg_order_run,
};
pub use crate::plan::join::grace::{sift_rs_gjoin_build, sift_rs_gjoin_build_done, sift_rs_gjoin_probe};
pub use crate::plan::join::grace_spill::sift_rs_gjoin_stats;
pub use crate::plan::node::datum::{
    sift_agg_result_put, sift_agg_result_vec_type, sift_agg_type_native, vec_datum_res,
};
pub use crate::plan::node::misc::sift_agg_exec_begin;
pub use crate::plan::order::jsonb::sift_agg_json_cast_order_ok;
pub use crate::plan::pb::exports::card::{
    sift_agg_agg_cost, sift_agg_aggs_row_cost, sift_agg_base_lead_att, sift_agg_cte_root, sift_agg_dim_cost,
    sift_agg_join_dim_always_read, sift_agg_join_key_share, sift_agg_join_path_always_read_first, sift_agg_key_skew,
    sift_agg_lead_heap_att, sift_agg_quals_sel, sift_agg_reads_other_score, sift_agg_series_quals, sift_agg_series_rte,
    sift_agg_series_seed,
};
pub use crate::plan::pb::exports::join::{
    sift_agg_join_dim_raises, sift_agg_join_fact_probe_quals, sift_agg_join_memoize_params_may_raise,
    sift_agg_stat_int_span,
};
pub use crate::plan::pb::exports::{
    sift_agg_arm_refused_rows, sift_agg_group_exprs_of, sift_agg_group_spill_cost, sift_agg_lookup_keys_guess,
};
pub use crate::plan::pb::join_star::sift_agg_series_cost;
pub use crate::plan::qual::filter::sift_agg_doc_present_var;
pub use crate::plan::rewrites::path_build::{sift_agg_explain_count, sift_agg_explain_index};
pub use crate::plan::rewrites::plan::sift_agg_index_owned;
pub use crate::plan::s1::exports::sift_agg_pgexpr_item;
pub use crate::plan::scope::route_plan::sift_agg_scope_route_explain;
pub use crate::plan::scope::scan_shell::{
    sift_jpar_buf_append, sift_jpar_dsm_estimate, sift_jpar_dsm_init, sift_jpar_dsm_reinit, sift_jpar_finish_stats,
    sift_jpar_read_stats, sift_jpar_record_stats, sift_jpar_run_build, sift_jpar_worker_attach,
    sift_jpar_worker_work_mem,
};
pub use crate::plan::star::run_exports::sift_agg_star_budget;
pub use crate::plan::tail::lateral_arms::{sift_agg_is_lateral_arm_case, sift_agg_short_mutator};
pub use crate::plan::tail::order_paths::sift_agg_order_push_paths;
pub use crate::plan::unnest::cells::two_dead::sift_agg_two_dead_left_dim;
pub use crate::plan::unnest::exists::plan::sift_agg_unnest_test_ri;
pub use crate::plan::unnest::jsonb_seed::sift_agg_unnest_column;
pub use crate::plan::unnest::plan::sift_agg_quals_in_order;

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
pub fn catalog() -> Result<[u64; 4], SiftError> {
    let ap = scalar_op(operations::join_exec, &[18])?;
    return Ok([ap.action, ap.tag, ap.timestamp, ap.flags]);
}
pub fn budgets(a: u64) -> Result<[u64; 4], SiftError> {
    return Ok([
        crate::hooks::sift_r3_dist_hash_budget(),
        crate::plan::host::inlines::sift_work_budget(),
        if a != 0 { crate::plan::star::run::star_budget_for(a as i32)? } else { 0 },
        0,
    ]);
}
pub fn attribute_nulls(a: u64, b: u64) -> Result<[u64; 4], SiftError> {
    return Ok([
        u64::from(crate::ile::unique_key::att_not_null_impl(a as u32, b as i32)?),
        u64::from(crate::plan::host::inlines::sift_att_notnull_validated(a, b as i64)?),
        0,
        0,
    ]);
}
pub fn source_next(
    source: &sift_abi::handles::SiftAggSource,
    batch: &mut sift_pg_agg_abi::acc_win_carry::CSiftAggBatch,
) -> Result<bool, SiftError> {
    let mut ap = operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [14], p = [source.as_ptr().cast::<PgNode>(), ptr::from_mut(batch).cast::<PgNode>()])?;
    Ok(ap.action != 0)
}
pub fn jpar_dsm_estimate(a: u64, b: u64) -> Result<[*mut PgNode; 4], SiftError> {
    let value = unsafe { sift_jpar_dsm_estimate(a, b as i32) } as *mut PgNode;
    Ok([value, ptr::null_mut(), ptr::null_mut(), ptr::null_mut()])
}
pub fn detoast_range_datum(d: u64) -> Result<*mut PgNode, SiftError> {
    pg::range_value(d)
}
pub fn type_user_compared(a: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::type_user_compared_impl(a as u32)?))
}
pub fn btree_pair_user_proc(a: u64, b: u64, value0: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::btree_pair_user_proc_impl(a as u32, b as u32, value0 as u32)?))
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
    Ok(sift_abi::datum::from_int(a as u32, b as i64) as u64)
}
pub fn rel_ordered(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::util::rel_ordered_impl(a as u32, b != 0)?))
}
pub fn rel_scannable(a: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::keys_src::rel_scannable_impl(a as u32)?))
}
pub fn rel_owned(a: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::util::rel_owned_impl(a as u32, 1 != 0)?))
}
pub fn call_short_mutator(a: &mut [*mut PgNode; 5]) -> Result<*mut PgNode, SiftError> {
    Ok(unsafe {
        pg_try_call(|| {
            (sift_agg_short_mutator((a[0]).cast(), (a[1]).cast(), (a[2]).cast(), (a[3]).cast(), (a[4]).cast()))
                .cast::<sift_abi::PgNode>()
        })
    }?)
}
pub fn ext_new() -> Result<*mut PgNode, SiftError> {
    Ok(crate::ile::host_spec::ext_new_impl()?.cast())
}
pub fn star_dim_bytes(
    a: u32,
    b: u32,
    pt: &[u32],
    value2: f64,
    value3: i32,
    value4: f64,
    value5: u64,
) -> Result<u64, SiftError> {
    if pt.len() > crate::plan::abi::star::SIFT_STAR_MAX_PAY {
        return Err(SiftError::invalid("too many star payload types"));
    }
    Ok(unsafe { crate::plan::ir::emit_cost::star_dim_bytes(a, b, pt, value2, value3 as f64, value4, value5) }.to_bits())
}
