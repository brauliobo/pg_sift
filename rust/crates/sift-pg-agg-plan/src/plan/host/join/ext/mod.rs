mod exists;
mod unnest;
pub use crate::hooks::{sift_conn_probe_batch, sift_conn_probe_begin};
pub use crate::hooks::{sift_jrnl_changed, sift_jrnl_inserted_rows, sift_jrnl_vouches};
use crate::plan::cte::cols_api;
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg;
use core::ffi::c_void;
use core::ptr;
pub use exists::*;
pub use unnest::*;
#[cfg(feature = "host-pg")]
pub mod tail;

use crate::plan::host::inlines::scalar_op;
use core::ffi::c_int;

use sift_host::SiftError;

use super::{join_cb, u2p};
use crate::plan::host::client::SiftApArgs;
use crate::plan::host::fields::*;

pub use crate::hooks::sift_agg_has_numeric_paths;
pub use crate::hooks::sift_distinct_row_key;
pub use crate::hooks::sift_dkey_null;
pub use crate::hooks::sift_mem_alloc;
#[cfg(feature = "testing")]
pub use crate::hooks::sift_mem_assert_within;
pub use crate::hooks::sift_store_ops_for_oid;
pub use crate::hooks::sift_store_ops_require;
pub use crate::hooks::sift_text_bytes_equal;
pub use crate::ile::bounds_exists::agg_interval_day_bounds;
pub use crate::ile::call_raises_ops::agg_btree_pair_user_proc;
pub use crate::ile::call_raises_ops::agg_type_user_compared;
pub use crate::ile::dim_keys::sift_agg_dim_join_paths;
pub use crate::ile::dim_keys::sift_agg_dim_keys_join;
pub use crate::ile::dim_keys::sift_agg_dim_path;
pub use crate::ile::exists_split::sift_agg_exists_collect_filter_dims;
pub use crate::ile::exists_split::sift_agg_exists_in_stmt;
pub use crate::ile::exists_split::sift_agg_exists_join;
pub use crate::ile::exists_split::sift_agg_exists_join_clause;
pub use crate::ile::exists_split::sift_agg_exists_main_unique;
pub use crate::ile::exists_split::sift_agg_exists_split;
pub use crate::ile::exists_split::sift_agg_exists_split_else;
pub use crate::ile::exists_split::sift_agg_exists_subplan;
pub use crate::ile::exists_split::sift_agg_exists_test_dim;
pub use crate::ile::exists_split::sift_agg_exists_test_dim_of;
pub use crate::ile::exists_split::sift_agg_exists_test_subplan;
pub use crate::ile::host_spec::sift_agg_ext_new;
pub use crate::ile::host_spec::sift_agg_spec_pack;
pub use crate::ile::host_spec::sift_agg_spec_unpack;
pub use crate::ile::jsonb::sift_agg_jsonb_expr_typeof_checked;
pub use crate::ile::jsonb::sift_agg_strip_safe_json_casts;
pub use crate::ile::jsonb_exact::sift_agg_test_dim_keys_exact_safe;
pub use crate::ile::jsonb_exact::sift_agg_unnest_tests_exact_safe;
pub use crate::ile::keys_src::sift_agg_plan_scan_quals;
pub use crate::ile::keys_src::sift_agg_rel_scannable;
pub use crate::ile::keys_src::sift_agg_rescan_child;
pub use crate::ile::keys_src::sift_agg_source_enter;
pub use crate::ile::keys_src::sift_agg_table_spec_cost;
pub use crate::ile::safety::agg_planned_qual_may_raise;
pub use crate::ile::safety::agg_planned_rinfos_may_raise;
pub use crate::ile::safety::agg_query_has_rls;
pub use crate::ile::safety::agg_rel_security_ok;
pub use crate::ile::safety::agg_rinfos_may_raise;
pub use crate::ile::safety::agg_rte_has_rls;
pub use crate::ile::safety::agg_sort_raises;
pub use crate::ile::safety_pred::agg_node_may_raise;
pub use crate::ile::safety_pred::agg_node_null_on_null;
pub use crate::ile::safety_pred::agg_planned_expr_may_raise;
pub use crate::ile::safety_pred::agg_planned_expr_may_raise_after;
pub use crate::ile::safety_pred::agg_planned_query_has_outer_refs;
pub use crate::ile::safety_pred::agg_planned_support_call_may_raise;
pub use crate::ile::safety_pred::agg_planned_virtual_expr_may_raise_after;
pub use crate::ile::safety_pred::agg_query_aggs_may_raise;
pub use crate::ile::safety_pred::initplan_of;
pub use crate::ile::unique_key::sift_agg_att_not_null;
pub use crate::ile::unique_key::sift_agg_rel_unique_on;
pub use crate::ile::util::sift_agg_rel_open;
pub use crate::ile::util::sift_agg_rel_ordered;
pub use crate::ile::util::sift_agg_rel_owned;
pub use crate::ile::util::sift_agg_rel_sorted_by;
pub use crate::ile::util::sift_agg_session_dependent;
pub use crate::plan::bridge::ast_helpers::sift_agg_plain_var;
pub use crate::plan::bridge::shells::sift_asof_close;
pub use crate::plan::bridge::shells_spill::sift_gjoin_build;
pub use crate::plan::bridge::shells_spill::sift_gjoin_build_done;
pub use crate::plan::bridge::shells_spill::sift_gjoin_create;
pub use crate::plan::bridge::shells_spill::sift_gjoin_free;
pub use crate::plan::bridge::shells_spill::sift_gjoin_next;
pub use crate::plan::bridge::shells_spill::sift_gjoin_probe;
pub use crate::plan::bridge::shells_spill::sift_gjoin_probe_next;
pub use crate::plan::bridge::shells_spill::sift_gjoin_set_filter;
pub use crate::plan::bridge::shells_spill::sift_gjoin_stats;
pub use crate::plan::cte::exports::sift_agg_pg_derived_col;
pub use crate::plan::cte::exports::sift_agg_plan_doc_column;
pub use crate::plan::cte::exports::sift_agg_plan_json_vars;
pub use crate::plan::cte::exports::sift_agg_plan_read_column;
pub use crate::plan::cte::exports::sift_agg_plan_unnest_keys;
pub use crate::plan::cte::exports::sift_agg_read_of;
pub use crate::plan::cte::exports::sift_cte_fold_consts;
pub use crate::plan::cte::exports::sift_cte_func_series_nonempty;
pub use crate::plan::cte::exports::sift_cte_series_nonempty;
pub use crate::plan::dim::cache::sift_dimcache_whole_table;
pub use crate::plan::expr::lower::sift_agg_input_add_value;
pub use crate::plan::expr::lower::sift_agg_input_add_var;
pub use crate::plan::expr::lower::sift_agg_input_init_info;
pub use crate::plan::expr::lower::sift_agg_input_init_rel;
pub use crate::plan::expr::lower::sift_agg_input_init_table;
pub use crate::plan::fuse::api::sift_agg_group_order_may_raise;
pub use crate::plan::group::node::sift_agg_group_finish;
pub use crate::plan::group::node::sift_agg_group_free;
pub use crate::plan::group::node::sift_agg_group_new;
pub use crate::plan::group::node::sift_agg_group_new_within;
pub use crate::plan::group::node::sift_agg_group_next;
pub use crate::plan::group::node::sift_agg_group_update;
pub use crate::plan::group::order::sift_agg_explain_groups;
pub use crate::plan::group::order::sift_agg_order_end;
pub use crate::plan::group::order::sift_agg_order_next;
pub use crate::plan::group::order::sift_agg_order_run;
pub use crate::plan::ir::emit_cost::sift_agg_plan_rows_scan_price;
pub use crate::plan::ir::emit_cost::sift_agg_star_dim_bytes;
pub use crate::plan::ir::extract_grain::sift_agg_compile_fact;
pub use crate::plan::node::datum::sift_agg_result_put;
pub use crate::plan::node::datum::sift_agg_result_vec_type;
pub use crate::plan::node::datum::sift_agg_type_native;
pub use crate::plan::node::datum::vec_datum_res;
pub use crate::plan::node::explain::sift_agg_explain_join_names;
pub use crate::plan::node::misc::sift_agg_exec_begin;
pub use crate::plan::node::misc::sift_agg_exec_reset;
pub use crate::plan::order::jsonb::sift_agg_json_cast_order_ok;
pub use crate::plan::pb::exports::card::sift_agg_agg_cost;
pub use crate::plan::pb::exports::card::sift_agg_aggs_row_cost;
pub use crate::plan::pb::exports::card::sift_agg_base_lead_att;
pub use crate::plan::pb::exports::card::sift_agg_cte_root;
pub use crate::plan::pb::exports::card::sift_agg_dim_cost;
pub use crate::plan::pb::exports::card::sift_agg_join_dim_always_read;
pub use crate::plan::pb::exports::card::sift_agg_join_dim_quals_raise;
pub use crate::plan::pb::exports::card::sift_agg_join_eclasses_raise;
pub use crate::plan::pb::exports::card::sift_agg_join_key_share;
pub use crate::plan::pb::exports::card::sift_agg_join_path_always_read_first;
pub use crate::plan::pb::exports::card::sift_agg_join_rel_raises;
pub use crate::plan::pb::exports::card::sift_agg_key_skew;
pub use crate::plan::pb::exports::card::sift_agg_lead_heap_att;
pub use crate::plan::pb::exports::card::sift_agg_lookups_guess;
pub use crate::plan::pb::exports::card::sift_agg_quals_sel;
pub use crate::plan::pb::exports::card::sift_agg_read_cost;
pub use crate::plan::pb::exports::card::sift_agg_reads_other_score;
pub use crate::plan::pb::exports::card::sift_agg_series_quals;
pub use crate::plan::pb::exports::card::sift_agg_series_rte;
pub use crate::plan::pb::exports::card::sift_agg_series_seed;
pub use crate::plan::pb::exports::join::sift_agg_join_dim_raises;
pub use crate::plan::pb::exports::join::sift_agg_join_fact_probe_quals;
pub use crate::plan::pb::exports::join::sift_agg_join_memoize_params_may_raise;
pub use crate::plan::pb::exports::join::sift_agg_stat_int_span;
pub use crate::plan::pb::exports::sift_agg_arm_refused_cat;
pub use crate::plan::pb::exports::sift_agg_arm_refused_rows;
pub use crate::plan::pb::exports::sift_agg_group_exprs_of;
pub use crate::plan::pb::exports::sift_agg_group_spill_cost;
pub use crate::plan::pb::exports::sift_agg_lookup_keys_guess;
pub use crate::plan::pb::join_star::sift_agg_series_cost;
pub use crate::plan::qual::filter::sift_agg_doc_present_var;
pub use crate::plan::qual::filter::sift_agg_guarded_qual;
pub use crate::plan::rewrites::partition::sift_agg_fact_paths;
pub use crate::plan::rewrites::partition::sift_agg_partitioned_rel_ok;
pub use crate::plan::rewrites::path_build::sift_agg_explain_count;
pub use crate::plan::rewrites::path_build::sift_agg_explain_index;
pub use crate::plan::rewrites::path_build::sift_agg_spec_collect_params;
pub use crate::plan::rewrites::plan::sift_agg_add_join_path;
pub use crate::plan::rewrites::plan::sift_agg_compile_on;
pub use crate::plan::rewrites::plan::sift_agg_index_owned;
pub use crate::plan::s1::exports::sift_agg_pgexpr_item;
pub use crate::plan::s1::exports::sift_agg_pgexpr_plan_ok;
pub use crate::plan::scope::route_plan::plan::sift_agg_scope_route_attach;
pub use crate::plan::scope::route_plan::plan::sift_agg_scope_route_price;
pub use crate::plan::scope::route_plan::sift_agg_scope_route_build;
pub use crate::plan::scope::route_plan::sift_agg_scope_route_explain;
pub use crate::plan::scope::scan_shell::sift_jpar_buf_append;
pub use crate::plan::scope::scan_shell::sift_jpar_dsm_estimate;
pub use crate::plan::scope::scan_shell::sift_jpar_dsm_init;
pub use crate::plan::scope::scan_shell::sift_jpar_dsm_reinit;
pub use crate::plan::scope::scan_shell::sift_jpar_finish_stats;
pub use crate::plan::scope::scan_shell::sift_jpar_read_stats;
pub use crate::plan::scope::scan_shell::sift_jpar_record_stats;
pub use crate::plan::scope::scan_shell::sift_jpar_run_build;
pub use crate::plan::scope::scan_shell::sift_jpar_worker_attach;
pub use crate::plan::scope::scan_shell::sift_jpar_worker_work_mem;
pub use crate::plan::star::plan::sift_agg_dim_project_pexprs;
pub use crate::plan::star::plan::sift_agg_star_column;
pub use crate::plan::star::plan::sift_agg_star_upper_paths;
pub use crate::plan::star::run_exports::sift_agg_star_budget;
pub use crate::plan::tail::lateral_arms::sift_agg_is_lateral_arm_case;
pub use crate::plan::tail::lateral_arms::sift_agg_short_mutator;
pub use crate::plan::tail::order_paths::sift_agg_order_push_paths;
pub use crate::plan::tail::topn_rows::sift_agg_rows_add;
pub use crate::plan::tail::topn_rows::sift_agg_rows_compile;
pub use crate::plan::unnest::cells::two_dead::sift_agg_two_dead_left_dim;
pub use crate::plan::unnest::exists::plan::sift_agg_unnest_exists_seed;
pub use crate::plan::unnest::exists::plan::sift_agg_unnest_split_flag;
pub use crate::plan::unnest::exists::plan::sift_agg_unnest_test_info;
pub use crate::plan::unnest::exists::plan::sift_agg_unnest_test_ri;
pub use crate::plan::unnest::exists::plan::sift_agg_unnest_tests_beside;
pub use crate::plan::unnest::exists::plan::sift_agg_unnest_tests_seed;
pub use crate::plan::unnest::jsonb::sift_agg_unnest_rte_joined;
pub use crate::plan::unnest::jsonb_seed::sift_agg_each_value_read;
pub use crate::plan::unnest::jsonb_seed::sift_agg_unnest_column;
pub use crate::plan::unnest::jsonb_seed::sift_agg_unnest_seed;
pub use crate::plan::unnest::plan::sift_agg_quals_in_order;
pub use crate::plan::unnest::plan::sift_agg_unnest_ready;
pub use crate::plan::unnest::plan::sift_agg_unnest_where_order_unsafe;
pub use crate::plan::unnest::test_dim_plan::sift_agg_unnest_seed_test_dims;
pub use crate::plan::unnest::test_dim_plan::sift_agg_unnest_test_elem_col;

pub fn call_short_mutator(a: &mut [*mut c_void; 5]) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_ptr_ptr_ptr_ptr(
        sift_agg_short_mutator as *mut c_void,
        a[0],
        a[1],
        a[2],
        a[3],
        a[4],
    )?)
}

pub fn detoast_range_datum(d: u64) -> Result<*mut c_void, SiftError> {
    let ap = pg::range_value(d)?;
    Ok(ap)
}

pub fn tupdesc_attr(td: *mut c_void, idx: u64) -> Result<[u64; 4], SiftError> {
    let tuple_attr = inspect::tuple_attr(td, idx as i64);
    Ok([
        tuple_attr.ty,
        tuple_attr.typmod,
        tuple_attr.collation,
        tuple_attr.flags,
    ])
}

pub fn planned_qual_may_raise(a: *mut c_void, b: u64) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::planned_expr_may_raise_after_impl(
            a.cast(),
            b as usize as *mut c_void,
            ptr::null_mut(),
        )?,
    ))
}
pub fn planned_support_call_may_raise(
    a: *mut c_void,
    b: u64,
    value0: *mut c_void,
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
pub fn planned_expr_may_raise(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::planned_expr_may_raise_impl(a.cast(), b)?,
    ))
}
pub fn planned_expr_may_raise_after(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::planned_expr_may_raise_after_impl(a.cast(), b, value0)?,
    ))
}
pub fn planned_virtual_expr_may_raise_after(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::planned_virtual_expr_may_raise_after_impl(a.cast(), b, value0)?,
    ))
}
pub fn planned_rinfos_may_raise(a: u64, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety::planned_rinfos_may_raise_impl(a as usize as *mut _, b.cast())?,
    ))
}
pub fn root_rte_has_rls(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::root_rte_has_rls_impl(
        a.cast(),
        b,
    )?))
}
pub fn query_has_rls_root(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::query_has_rls_root_impl(
        a.cast(),
    )?))
}
pub fn node_may_raise(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety_pred::node_may_raise_impl(a)?))
}
pub fn rel_security_ok(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::rel_security_ok_impl(
        a.cast(),
        b.cast(),
    )?))
}
pub fn node_nonstrict(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety_pred::node_nonstrict_impl(a)?))
}
pub fn rinfos_may_raise(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::rinfos_may_raise_impl(
        a.cast(),
    )?))
}
pub fn node_errors(a: *mut c_void, b: *mut c_void, c: u64) -> Result<[u64; 4], SiftError> {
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
pub fn refused_at(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::agg_refused_at(
        a,
        12,
        ptr::null_mut(),
    )))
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
pub fn query_aggs_may_raise(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::query_aggs_may_raise_impl(a)?,
    ))
}
pub fn sort_raises(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::safety::sort_raises_impl(
        a.cast(),
        b.cast(),
    )?))
}
pub fn query_expr_may_raise(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::query_expr_may_raise_impl(a, b)?,
    ))
}
pub fn planned_query_has_outer_refs(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::ile::safety_pred::planned_query_has_outer_refs_impl(a.cast())?,
    ))
}
pub fn coll_det(a: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::agg_coll_det(a)?))
}
pub fn is_plain_var(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let value = crate::plan::bridge::ast_helpers::plain_var_impl(a);
    Ok([(value) as usize as u64, 0, 0, 0])
}
pub fn strip_relabel_const(a: u64) -> Result<[u64; 4], SiftError> {
    let value = crate::plan::host::inlines::sift_strip_relabel_const(u2p(a)).cast_mut();
    Ok([(value) as usize as u64, 0, 0, 0])
}
pub fn pgexpr_plan_ok(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_agg_pgexpr_plan_ok as *mut c_void,
        a,
        b,
    )?)
}
pub fn spec_unpack(a: *mut c_void, b: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_ptr(
        sift_agg_spec_unpack as *mut c_void,
        a,
        b,
    )?)
}
pub fn spec_pack(a: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr(sift_agg_spec_pack as *mut c_void, a)?)
}
pub fn session_dependent(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::util::packed_expr_matches(a, false)?))
}
pub fn has_numeric_paths(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr(
        sift_agg_has_numeric_paths as *mut c_void,
        a,
    )?)
}
pub fn piped_keeps_fact(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(cols_api::piped_keeps_fact_rs(a)?))
}
pub fn ext_new() -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr(sift_agg_ext_new as *mut c_void)?)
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
pub fn result_type(a: u64, b: u64, c: *mut c_void) -> Result<[u64; 4], SiftError> {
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
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
) -> Result<[u64; 4], SiftError> {
    return Ok([
        if !a.is_null() {
            u64::from(cols_api::gen_raises_rs(a)?)
        } else {
            0
        },
        if !b.is_null() {
            invoke::bool_ptr(sift_agg_group_order_may_raise as *mut c_void, b)?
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
    return Ok([ap.u[0], ap.u[1], ap.u[2], ap.u[3]]);
}
pub fn budgets(a: u64) -> Result<[u64; 4], SiftError> {
    return Ok([
        crate::plan::host::inlines::sift_hash_budget()?,
        crate::plan::host::inlines::sift_work_budget(),
        if a != 0 {
            invoke::u64_int(sift_agg_star_budget as *mut c_void, a)?
        } else {
            0
        },
        0,
    ]);
}
pub fn op_strategies(a: u64) -> Result<*mut c_void, SiftError> {
    Ok(crate::plan::host::inlines::sift_op_strategies(a)?)
}
pub fn vn_rewrite_tlist(a: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(crate::plan::host::inlines::sift_vn_rewrite_tlist(a)?)
}
pub fn vn_rewrite_aggs(a: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(crate::plan::host::inlines::sift_vn_rewrite_aggs(a)?)
}
pub fn int_key(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_int_key(a, b) as u64)
}
pub fn int_key_datum(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_int_key_datum(a, b as i64))
}
pub fn star_dim_bytes(
    a: u64,
    b: u64,
    value0: *mut c_void,
    value1: u64,
    value2: u64,
    value3: u64,
    value4: u64,
    value5: u64,
) -> Result<u64, SiftError> {
    Ok(invoke::f64_u32_u32_ptr_int_f64_f64_f64_u64(
        sift_agg_star_dim_bytes as *mut c_void,
        a,
        b,
        value0,
        value1,
        value2,
        (value3 as i32 as f64).to_bits(),
        value4,
        value5,
    )?)
}
pub fn rte_stored(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::sift_agg_rte_stored(
        a,
    )))
}
pub fn rel_sorted_by(a: u64, b: u64, value0: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::util::rel_sorted_by_impl(
        a as u32,
        b != 0,
        value0.cast(),
        2,
    )?))
}
pub fn rel_ordered(a: u64, b: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::ile::util::rel_ordered_impl(
        a as u32,
        b != 0,
    )?))
}
pub fn rel_unique_on(a: *mut c_void, b: u64, value0: *mut c_void) -> Result<u64, SiftError> {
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
pub fn index_owned(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::rewrites::plan::index_owned_impl(
        a.cast(),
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
pub fn cte_root(a: *mut c_void, b: *mut c_void) -> Result<*mut c_void, SiftError> {
    crate::plan::pb::cost_share::export_cte_root(a, b)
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
pub fn dim_cost(a: *mut c_void, b: *mut c_void, value0: *mut c_void) -> Result<u64, SiftError> {
    Ok(crate::plan::pb::read_plan::export_dim_cost(a, b, value0.cast())?.to_bits())
}
pub fn key_skew(a: *mut c_void, b: *mut c_void, value0: u64) -> Result<u64, SiftError> {
    Ok(
        crate::plan::pb::price::key_skew_or_excess(a.cast(), b.cast(), value0 as i16, None)?
            .to_bits(),
    )
}
pub fn lookup_keys_guess(
    a: *mut c_void,
    b: *mut c_void,
    value0: u64,
    value1: *mut c_void,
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
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: *mut c_void,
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
pub fn read_cost(a: *mut c_void, b: *mut c_void, value0: *mut c_void) -> Result<u64, SiftError> {
    Ok(crate::plan::pb::read_plan::export_read_cost(a, b, value0.cast())?.to_bits())
}
pub fn dim_path(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: u64,
    value2: u64,
    value3: *mut c_void,
    value4: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_ptr_ptr_u32_int_ptr_ptr(
        sift_agg_dim_path as *mut c_void,
        a,
        b,
        value0,
        value1,
        value2,
        value3,
        value4,
    )?)
}
pub fn dim_project_pexprs(
    a: *mut c_void,
    b: u64,
    value0: *mut c_void,
    value1: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_int_ptr_ptr(
        sift_agg_dim_project_pexprs as *mut c_void,
        a,
        b,
        value0,
        value1,
    )?)
}
pub fn lateral_join_dim(
    a: *mut c_void,
    b: *mut c_void,
    value0: u64,
    value1: *mut c_void,
    value2: u64,
) -> Result<u64, SiftError> {
    let sh = value1.cast::<crate::plan::abi::join::CSiftAggJoinShape>();
    // SAFETY: `sh` is a live `CSiftAggJoinShape` from the caller.
    let nd = unsafe { (*sh).nd };
    Ok(u64::from(crate::ile::lat_plan::lateral_join_dim_impl(
        crate::ile::lat_plan::LateralJoinDimImplArgs {
            root: a.cast(),
            home: a,
            map: ptr::null(),
            lateral: b,
            relid: value0 as u32,
            sh,
            at: value2 as i32,
            check_raise: false,
            sp: ptr::null(),
            outer_resid_len: 0,
            ndims: nd,
        },
    )?))
}
pub fn dim_join_paths(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: *mut c_void,
    value2: u64,
) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_ptr_ptr_ptr_bool(
        sift_agg_dim_join_paths as *mut c_void,
        a,
        b,
        value0,
        value1,
        value2,
    )?)
}
pub fn is_lateral_arm_case(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_agg_is_lateral_arm_case as *mut c_void,
        a,
        b,
    )?)
}
pub fn group_exprs_of(a: *mut c_void) -> Result<*mut c_void, SiftError> {
    crate::plan::pb::core::group_exprs_of_rs(a.cast())
}
pub fn json_cast_order_ok(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr(
        sift_agg_json_cast_order_ok as *mut c_void,
        a,
    )?)
}
pub fn two_dead_left_dim(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::int_ptr(
        sift_agg_two_dead_left_dim as *mut c_void,
        a,
    )?)
}
pub fn jsonb_expr_typeof_checked(
    a: *mut c_void,
    b: *mut c_void,
    value0: u64,
    value1: u64,
    value2: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_u32_ptr_ptr(
        sift_agg_jsonb_expr_typeof_checked as *mut c_void,
        a,
        b,
        value0,
        value1 as usize as *mut c_void,
        value2,
    )?)
}
pub fn strip_safe_json_casts(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok((invoke::ptr_ptr_ptr(sift_agg_strip_safe_json_casts as *mut c_void, a, b)?) as usize as u64)
}
pub fn plan_base_relids(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok((crate::plan::pb::core::plan_base_relids_rs(a.cast(), b.cast())?) as usize as u64)
}
pub fn plan_fact_ok(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::pb::core::plan_fact_ok_rs(
        a.cast(),
        b.cast(),
    )?))
}
pub fn partitioned_rel_ok(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::rewrites::partition::partitioned_rel_ok_impl(a, b)?,
    ))
}
pub fn plan_query_ok(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::pb::core::plan_query_ok_rs(
        a.cast(),
        b.cast(),
    )?))
}
pub fn aggs_row_cost(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(crate::plan::pb::cost_scan::aggs_row_cost_rs(a.cast(), b)?.to_bits())
}
pub fn plan_scan_quals(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_ptr(
        sift_agg_plan_scan_quals as *mut c_void,
        a,
        b,
        value0,
    )?)
}
pub fn explain_group(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    host_op!(ap, join_exec, u = [14], p = [a, b])?;
    Ok(ap.u[0])
}
pub fn input_add_var(a: *mut c_void, b: u64) -> Result<u64, SiftError> {
    Ok(invoke::int_ptr_ptr(
        sift_agg_input_add_var as *mut c_void,
        a,
        b as usize as *mut c_void,
    )?)
}
pub fn input_add_value(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::int_ptr_ptr(
        sift_agg_input_add_value as *mut c_void,
        a,
        b,
    )?)
}
pub fn rel_open(a: *mut c_void, b: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_ptr_ptr_bool(
        sift_agg_rel_open as *mut c_void,
        a,
        b,
        ptr::null_mut(),
        1,
    )?)
}
pub fn group_new(
    a: *mut c_void,
    b: *mut c_void,
    value1: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_ptr_ptr(
        sift_agg_group_new as *mut c_void,
        a,
        b,
        value1,
    )?)
}
pub fn group_next(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
) -> Result<[u64; 4], SiftError> {
    let value = invoke::bool_ptr_ptr_ptr(sift_agg_group_next as *mut c_void, a, b, value0)?;
    Ok([value, 0, 0, 0])
}
pub fn group_new_within(
    a: *mut c_void,
    b: *mut c_void,
    value1: *mut c_void,
    value2: u64,
) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_ptr_ptr_u64(
        sift_agg_group_new_within as *mut c_void,
        a,
        b,
        value1,
        value2,
    )?)
}
pub fn run_ordered_groups(
    a: *mut c_void,
    b: *mut c_void,
    value0: *mut c_void,
    value1: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let cb = join_cb(6)?;
    Ok(invoke::ptr_ptr_ptr_ptr_ptr_ptr_ptr(
        sift_agg_order_run as *mut c_void,
        a,
        b,
        value0,
        ptr::null_mut(),
        cb,
        value1,
    )?)
}
pub fn order_next(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_agg_order_next as *mut c_void,
        a,
        b,
    )?)
}
pub fn run_parallel_join(
    a: *mut c_void,
    b: u64,
    value0: u64,
    value1: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let args = [value0 as usize as *mut c_void, value1];
    let mut ap = SiftApArgs::default();
    ap.u[0] = 10;
    ap.u[1] = b;
    ap.p[0] = a;
    ap.p[1] = join_cb(4)?;
    ap.p[3] = join_cb(5)?;
    ap.p[2] = args.as_ptr().cast_mut().cast();
    operations::join_exec(&mut ap)?;
    Ok(ap.p[0])
}
pub fn gjoin_create(
    a: *mut c_void,
    b: u64,
    value0: u64,
    value1: u64,
) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_u32_u64_u64(
        sift_gjoin_create as *mut c_void,
        a,
        b,
        value0,
        value1,
    )?)
}
pub fn gjoin_stats(a: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr(sift_gjoin_stats as *mut c_void, a)?)
}
pub fn gjoin_probe_next(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(
        sift_gjoin_probe_next as *mut c_void,
        a,
        b,
    )?)
}
pub fn gjoin_next(a: *mut c_void, b: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr(sift_gjoin_next as *mut c_void, a, b)?)
}
pub fn jpar_buf_append(
    a: *mut c_void,
    b: *mut c_void,
    value0: u64,
    value1: u64,
    value2: *mut c_void,
    value3: *mut c_void,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_ptr_u32_bool_ptr_u32(
        sift_jpar_buf_append as *mut c_void,
        a,
        b,
        value0,
        value1,
        value2,
        (value3) as usize as u64,
    )?)
}
pub fn jpar_worker_work_mem(a: *mut c_void) -> Result<u64, SiftError> {
    Ok(invoke::u64_ptr(
        sift_jpar_worker_work_mem as *mut c_void,
        a,
    )?)
}
pub fn jpar_dsm_estimate(a: u64, b: u64) -> Result<[*mut c_void; 4], SiftError> {
    let value =
        invoke::u64_u64_int(sift_jpar_dsm_estimate as *mut c_void, a, b)? as usize as *mut c_void;
    Ok([
        value,
        ptr::null_mut::<c_void>(),
        ptr::null_mut::<c_void>(),
        ptr::null_mut::<c_void>(),
    ])
}
pub fn jpar_worker_attach(a: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr(sift_jpar_worker_attach as *mut c_void, a)?)
}
