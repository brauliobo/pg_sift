pub use crate::hooks::{sift_conn_probe_batch, sift_conn_probe_begin};
pub use crate::hooks::{sift_jrnl_changed, sift_jrnl_inserted_rows, sift_jrnl_vouches};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;
#[cfg(feature = "host-pg")]
pub mod tail;

use crate::plan::host::inlines::{host_op, scalar_op};
use core::ffi::c_int;

use sift_host::SiftError;

use super::{join_cb, p2u, u2p};
use crate::plan::host::client::{SiftApArgs, fd_get, fd_set_batch};
use crate::plan::host::fields::*;

pub use crate::hooks::sift_agg_has_numeric_paths;
pub use crate::hooks::sift_distinct_collation_ok;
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
pub use crate::ile::lat_plan::sift_agg_lateral_join_dim;
pub use crate::ile::safety::agg_planned_qual_may_raise;
pub use crate::ile::safety::agg_planned_rinfos_may_raise;
pub use crate::ile::safety::agg_query_has_rls;
pub use crate::ile::safety::agg_query_sorts_raise;
pub use crate::ile::safety::agg_rel_security_ok;
pub use crate::ile::safety::agg_rinfos_may_raise;
pub use crate::ile::safety::agg_rte_has_rls;
pub use crate::ile::safety::agg_sort_raises;
pub use crate::ile::safety_pred::agg_node_may_raise;
pub use crate::ile::safety_pred::agg_node_nonstrict;
pub use crate::ile::safety_pred::agg_node_null_on_null;
pub use crate::ile::safety_pred::agg_planned_expr_may_raise;
pub use crate::ile::safety_pred::agg_planned_expr_may_raise_after;
pub use crate::ile::safety_pred::agg_planned_query_has_outer_refs;
pub use crate::ile::safety_pred::agg_planned_support_call_may_raise;
pub use crate::ile::safety_pred::agg_planned_virtual_expr_may_raise_after;
pub use crate::ile::safety_pred::agg_query_aggs_may_raise;
pub use crate::ile::safety_pred::agg_query_expr_may_raise;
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
pub use crate::plan::cte::exports::sift_agg_gen_raises;
pub use crate::plan::cte::exports::sift_agg_pg_derived_col;
pub use crate::plan::cte::exports::sift_agg_piped_keeps_fact;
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
pub use crate::plan::pb::exports::part2::sift_agg_agg_cost;
pub use crate::plan::pb::exports::part2::sift_agg_aggs_row_cost;
pub use crate::plan::pb::exports::part2::sift_agg_base_lead_att;
pub use crate::plan::pb::exports::part2::sift_agg_cte_root;
pub use crate::plan::pb::exports::part2::sift_agg_dim_cost;
pub use crate::plan::pb::exports::part2::sift_agg_join_dim_always_read;
pub use crate::plan::pb::exports::part2::sift_agg_join_dim_quals_raise;
pub use crate::plan::pb::exports::part2::sift_agg_join_eclasses_raise;
pub use crate::plan::pb::exports::part2::sift_agg_join_key_share;
pub use crate::plan::pb::exports::part2::sift_agg_join_path_always_read_first;
pub use crate::plan::pb::exports::part2::sift_agg_join_rel_raises;
pub use crate::plan::pb::exports::part2::sift_agg_key_skew;
pub use crate::plan::pb::exports::part2::sift_agg_lead_heap_att;
pub use crate::plan::pb::exports::part2::sift_agg_lookups_guess;
pub use crate::plan::pb::exports::part2::sift_agg_quals_sel;
pub use crate::plan::pb::exports::part2::sift_agg_read_cost;
pub use crate::plan::pb::exports::part2::sift_agg_reads_other_score;
pub use crate::plan::pb::exports::part2::sift_agg_series_quals;
pub use crate::plan::pb::exports::part2::sift_agg_series_rte;
pub use crate::plan::pb::exports::part2::sift_agg_series_seed;
pub use crate::plan::pb::exports::part3::sift_agg_join_dim_raises;
pub use crate::plan::pb::exports::part3::sift_agg_join_fact_probe_quals;
pub use crate::plan::pb::exports::part3::sift_agg_join_memoize_params_may_raise;
pub use crate::plan::pb::exports::part3::sift_agg_stat_int_span;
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
pub use crate::plan::rewrites::plan_core::sift_agg_add_join_path;
pub use crate::plan::rewrites::plan_core::sift_agg_compile_on;
pub use crate::plan::rewrites::plan_core::sift_agg_index_owned;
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
pub use crate::plan::tail::rows_out::sift_agg_placeholder_below_join;
pub use crate::plan::tail::rows_out::sift_agg_placeholder_strip;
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
pub use crate::plan::unnest::plan_cost::sift_agg_unnest_pairs_cost;
pub use crate::plan::unnest::test_dim_plan::sift_agg_unnest_seed_test_dims;
pub use crate::plan::unnest::test_dim_plan::sift_agg_unnest_test_elem_col;

pub fn call_short_mutator(a: &mut [u64; 5]) -> Result<u64, SiftError> {
    Ok(invoke::call!(
        sift_agg_short_mutator,
        ptr_ptr_ptr_ptr_ptr_ptr,
        a[0],
        a[1],
        a[2],
        a[3],
        a[4]
    )?)
}

pub fn detoast_range_datum(d: u64) -> Result<u64, SiftError> {
    let ap = pg_leaf::range_value(d)?;
    Ok(p2u(ap))
}

pub fn tupdesc_attr(td: u64, idx: u64) -> Result<[u64; 4], SiftError> {
    let tuple_attr = inspect::tuple_attr(u2p(td), idx as i64);
    Ok([
        tuple_attr.ty,
        tuple_attr.typmod,
        tuple_attr.collation,
        tuple_attr.flags,
    ])
}

macro_rules! join_call {
    ($target:path, $sig:ident, ($a:expr, $b:expr, $get:ident), [$($index:literal),+]) => {
        invoke::call!($target, $sig, $a, $b, $($get($index)),+)
    };
}
macro_rules! bind_join {
    ($a:expr, $b:expr, $get:ident) => {
        macro_rules! call {
            ($target:path, $sig:ident, $indices:tt) => {
                join_call!($target, $sig, ($a, $b, $get), $indices)
            };
        }
    };
}
pub(super) use {bind_join, join_call};
pub fn planned_errors(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    bind_join!(a, b, g);
    let value = match c {
        0 => invoke::call!(agg_planned_qual_may_raise, bool_ptr_ptr, a, b)?,
        1 => invoke::call!(agg_planned_expr_may_raise, bool_ptr_ptr, a, b)?,
        2 => invoke::call!(agg_planned_rinfos_may_raise, bool_ptr_ptr, a, b)?,
        3 => call!(agg_planned_expr_may_raise_after, bool_ptr_ptr_ptr, [0])?,
        4 => call!(
            agg_planned_virtual_expr_may_raise_after,
            bool_ptr_ptr_ptr,
            [0]
        )?,
        _ => call!(
            agg_planned_support_call_may_raise,
            bool_ptr_u32_ptr_u32_u32,
            [0, 1, 2]
        )?,
    };
    Ok([value, 0, 0, 0])
}
pub fn node_errors(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let value = match c {
        0 => u64::from(crate::ile::safety_pred::node_may_raise_impl(u2p(a))?),
        1 => u64::from(crate::ile::safety_pred::node_nonstrict_impl(u2p(a))?),
        2 => u64::from(crate::ile::safety_pred::node_null_on_null_impl(u2p(a))?),
        3 => u64::from(crate::ile::safety::rinfos_may_raise_impl(u2p(a).cast())?),
        4 => u64::from(crate::ile::safety::query_has_rls_root_impl(u2p(a).cast())?),
        5 => u64::from(crate::ile::safety::root_rte_has_rls_impl(
            u2p(a).cast(),
            u2p(b),
        )?),
        _ => u64::from(crate::ile::safety::rel_security_ok_impl(
            u2p(a).cast(),
            u2p(b).cast(),
        )?),
    };
    Ok([value, 0, 0, 0])
}
pub fn query_errors(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let value = match c {
        0 => u64::from(crate::ile::safety::query_sorts_raise_impl(u2p(a))?),
        1 => invoke::call!(agg_query_aggs_may_raise, bool_ptr, a)?,
        2 => u64::from(crate::ile::safety::sort_raises_impl(
            u2p(a).cast(),
            u2p(b).cast(),
        )?),
        3 => u64::from(crate::ile::safety_pred::query_expr_may_raise_impl(
            u2p(a),
            u2p(b),
        )?),
        4 => invoke::call!(agg_planned_query_has_outer_refs, bool_ptr, a)?,
        5 => u64::from(crate::ile::call_raises_ops::type_user_compared_impl(
            a as u32,
        )?),
        6 => u64::from(crate::ile::call_raises_ops::btree_pair_user_proc_impl(
            a as u32,
            b as u32,
            g(0) as u32,
        )?),
        7 => u64::from(crate::plan::host::inlines::agg_coll_det(a)?),
        _ => u64::from(crate::plan::host::inlines::agg_refused_at(
            u2p(a),
            b,
            u2p(g(0)),
        )),
    };
    Ok([value, 0, 0, 0])
}
pub fn plain_var(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    let value = match c {
        0 => crate::plan::bridge::ast_helpers::plain_var_impl(a),
        1 => crate::plan::host::inlines::sift_strip_relabel_const(u2p(a)) as usize as u64,
        2 => invoke::call!(sift_agg_pgexpr_plan_ok, bool_ptr_ptr, a, b)?,
        3 => invoke::call!(sift_agg_session_dependent, bool_ptr, a)?,
        4 => u64::from(crate::plan::cte::cols_api::piped_keeps_fact_rs(a)?),
        5 => invoke::call!(sift_agg_ext_new, ptr)?,
        6 => invoke::call!(sift_agg_spec_pack, ptr_ptr, a)?,
        7 => invoke::call!(sift_agg_spec_unpack, ptr_ptr_ptr, a, b)?,
        _ => invoke::call!(sift_agg_has_numeric_paths, bool_ptr, a)?,
    };
    Ok([value, 0, 0, 0])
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
pub fn result_type(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    return Ok([
        if a != 0 {
            u64::from(sift_agg_vexpr::datum_ops::agg_result_vec_type(a as i32))
        } else {
            0
        },
        crate::plan::host::inlines::sift_vec_cell_size(b),
        if c != 0 {
            crate::plan::tail::rows_out::below_join_strip_mut(c)?
        } else {
            0
        },
        if c != 0 {
            u64::from(crate::plan::tail::rows_out::ph_below_join(c))
        } else {
            0
        },
    ]);
}
pub fn aggregate_errors(a: u64, b: u64, c: u64) -> Result<[u64; 4], SiftError> {
    return Ok([
        if a != 0 {
            u64::from(crate::plan::cte::cols_api::gen_raises_rs(a)?)
        } else {
            0
        },
        if b != 0 {
            invoke::call!(sift_agg_group_order_may_raise, bool_ptr, b)?
        } else {
            0
        },
        if c != 0 {
            u64::from(crate::plan::host::inlines::sift_agg_ext_piped(u2p(c)))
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
            invoke::call!(sift_agg_star_budget, u64_int, a)?
        } else {
            0
        },
        0,
    ]);
}
pub fn rewrite(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let value = match c {
        0 => crate::plan::host::inlines::sift_vn_rewrite_tlist(u2p(a))? as usize as u64,
        1 => crate::plan::host::inlines::sift_vn_rewrite_aggs(u2p(a))? as usize as u64,
        2 => crate::plan::host::inlines::sift_op_strategies(a)? as usize as u64,
        3 => crate::plan::host::inlines::sift_int_key(a, b) as u64,
        4 => crate::plan::host::inlines::sift_int_key_datum(a, b as i64),
        _ => invoke::call!(
            sift_agg_star_dim_bytes,
            f64_u32_u32_ptr_int_f64_f64_f64_u64,
            a,
            b,
            g(0),
            g(1),
            g(2),
            ((g(3)) as i32 as f64).to_bits(),
            g(4),
            g(5)
        )?,
    };
    Ok([value, 0, 0, 0])
}
pub fn relation_checks(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    bind_join!(a, b, g);
    let value = match c {
        0 => u64::from(crate::ile::util::rel_owned_impl(a as u32, b != 0)?),
        1 => u64::from(crate::plan::rewrites::plan_core::index_owned_impl(a)?),
        2 => u64::from(crate::plan::host::inlines::sift_agg_rte_stored(u2p(a))),
        3 => invoke::call!(sift_agg_rel_scannable, bool_u32, a)?,
        4 => invoke::call!(sift_agg_rel_ordered, bool_u32_bool, a, b)?,
        5 => call!(sift_agg_rel_sorted_by, bool_u32_bool_ptr_int, [0, 1])?,
        6 => call!(sift_agg_rel_unique_on, bool_ptr_u32_ptr, [0])?,
        _ => invoke::call!(sift_agg_cte_root, ptr_ptr_ptr, a, b)?,
    };
    Ok([value, 0, 0, 0])
}
pub fn attribute_nulls(a: u64, b: u64) -> Result<[u64; 4], SiftError> {
    return Ok([
        invoke::call!(sift_agg_att_not_null, bool_u32_int, a, b)?,
        u64::from(crate::plan::host::inlines::sift_att_notnull_validated(
            a, b as i64,
        )?),
        0,
        0,
    ]);
}
pub fn join_rules(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    bind_join!(a, b, g);
    let value = match c {
        0 => call!(
            sift_agg_lookups_guess,
            f64_ptr_ptr_ptr_ptr_int_f64,
            [0, 1, 2, 3]
        )?,
        1 => call!(sift_agg_lookup_keys_guess, f64_ptr_ptr_i16_ptr, [0, 1])?,
        2 => call!(sift_agg_key_skew, f64_ptr_ptr_i16, [0])?,
        3 => call!(sift_agg_dim_cost, f64_ptr_ptr_ptr, [0])?,
        _ => call!(sift_agg_read_cost, f64_ptr_ptr_ptr, [0])?,
    };
    Ok([value, 0, 0, 0])
}
pub fn dimension_paths(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    bind_join!(a, b, g);
    let value = match c {
        0 => call!(sift_agg_dim_join_paths, ptr_ptr_ptr_ptr_ptr_bool, [0, 1, 2])?,
        1 => call!(
            sift_agg_dim_path,
            ptr_ptr_ptr_ptr_u32_int_ptr_ptr,
            [0, 1, 2, 3, 4]
        )?,
        2 => call!(sift_agg_dim_project_pexprs, ptr_ptr_int_ptr_ptr, [0, 1])?,
        3 => invoke::call!(
            sift_agg_lateral_join_dim,
            bool_ptr_ptr_ptr_ptr_u32_ptr_int,
            a,
            a,
            0,
            b,
            g(0),
            g(1),
            g(2)
        )?,
        _ => invoke::call!(sift_agg_is_lateral_arm_case, bool_ptr_ptr, a, b)?,
    };
    Ok([value, 0, 0, 0])
}
pub fn ordered_quals(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    bind_join!(a, b, g);
    let value = match c {
        0 => invoke::call!(sift_agg_quals_in_order, ptr_ptr_ptr, a, b)?,
        1 => call!(sift_agg_quals_sel, f64_ptr_ptr_int, [0])?,
        2 => call!(sift_agg_guarded_qual, ptr_ptr_ptr_ptr, [0])?,
        3 => invoke::call!(sift_agg_strip_safe_json_casts, ptr_ptr_ptr, a, b)?,
        4 => invoke::call!(sift_agg_group_exprs_of, ptr_ptr, a)?,
        5 => invoke::call!(sift_agg_reads_other_score, bool_ptr_u32, a, b)?,
        6 => invoke::call!(sift_agg_two_dead_left_dim, int_ptr, a)?,
        7 => invoke::call!(sift_agg_json_cast_order_ok, bool_ptr, a)?,
        _ => call!(
            sift_agg_jsonb_expr_typeof_checked,
            bool_ptr_ptr_u32_ptr_ptr,
            [0, 1, 2]
        )?,
    };
    Ok([value, 0, 0, 0])
}
pub fn exists(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    bind_join!(a, b, g);
    let value = match c {
        0 => call!(sift_agg_exists_join_clause, bool_ptr_ptr_ptr, [0])?,
        1 => call!(sift_agg_exists_test_subplan, ptr_ptr_ptr_ptr, [0])?,
        2 => call!(sift_agg_exists_join, bool_ptr_ptr_ptr, [0])?,
        3 => call!(sift_agg_exists_test_dim, bool_ptr_ptr_ptr, [0])?,
        4 => invoke::call!(sift_agg_exists_subplan, ptr_ptr, a)?,
        5 => call!(sift_agg_exists_split, bool_ptr_ptr_ptr, [0])?,
        6 => invoke::call!(sift_agg_exists_split_else, ptr_ptr, a)?,
        7 => invoke::call!(sift_agg_exists_main_unique, bool_ptr_ptr, a, b)?,
        8 => invoke::call!(sift_agg_exists_test_dim_of, ptr_ptr_ptr, a, b)?,
        _ => call!(sift_agg_exists_in_stmt, bool_ptr_ptr_ptr, [0])?,
    };
    Ok([value, 0, 0, 0])
}
pub fn unnest(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    bind_join!(a, b, g);
    let value = match c {
        0 => call!(sift_agg_unnest_rte_joined, bool_ptr_ptr_ptr_ptr, [0, 1])?,
        1 => call!(sift_agg_series_rte, bool_ptr_ptr_ptr_ptr, [0, 1])?,
        2 => invoke::call!(sift_agg_series_quals, bool_ptr, a)?,
        3 => invoke::call!(sift_agg_series_cost, f64_f64, a)?,
        4 => invoke::call!(sift_agg_unnest_pairs_cost, f64_ptr_ptr, a, b)?,
        5 => call!(sift_agg_series_seed, bool_ptr_ptr_ptr_bool, [0, 1])?,
        6 => call!(sift_agg_unnest_seed, bool_ptr_ptr_ptr_bool, [0, 1])?,
        7 => call!(sift_agg_unnest_tests_seed, bool_ptr_ptr_ptr, [0])?,
        _ => invoke::call!(sift_agg_unnest_seed_test_dims, bool_ptr_ptr, a, b)?,
    };
    Ok([value, 0, 0, 0])
}
pub fn unnest_tests(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    bind_join!(a, b, g);
    let value = match c {
        0 => invoke::call!(sift_agg_unnest_ready, bool_ptr, a)?,
        1 => invoke::call!(sift_agg_unnest_test_ri, bool_ptr_ptr, a, b)?,
        2 => invoke::call!(sift_agg_unnest_tests_exact_safe, bool_ptr, a)?,
        3 => invoke::call!(sift_agg_unnest_where_order_unsafe, bool_ptr_ptr, a, b)?,
        4 => invoke::call!(sift_agg_test_dim_keys_exact_safe, bool_ptr, a)?,
        5 => call!(sift_agg_unnest_split_flag, int_ptr_ptr_ptr, [0])?,
        6 => call!(sift_agg_unnest_column, bool_ptr_ptr_ptr, [0])?,
        7 => call!(sift_agg_unnest_test_elem_col, bool_ptr_int_ptr_ptr, [0, 1])?,
        _ => invoke::call!(
            sift_agg_unnest_test_info,
            bool_ptr_int_bool_ptr_ptr_ptr_ptr_ptr,
            a,
            b,
            1,
            g(0),
            g(1),
            g(2),
            0,
            0
        )?,
    };
    Ok([value, 0, 0, 0])
}
pub fn read_column(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    bind_join!(a, b, g);
    let value = match c {
        0 => call!(sift_agg_plan_read_column, bool_ptr_ptr_bool_ptr, [0, 1])?,
        1 => call!(sift_agg_plan_doc_column, bool_ptr_ptr_ptr, [0])?,
        2 => call!(sift_agg_star_column, bool_ptr_ptr_ptr, [0])?,
        3 => invoke::call!(
            sift_agg_pg_derived_col,
            bool_ptr_ptr_bool_ptr,
            a,
            b,
            0,
            g(0)
        )?,
        4 => invoke::call!(sift_agg_read_of, bool_ptr_ptr_bool_ptr, a, b, 0, g(0))?,
        5 => invoke::call!(sift_agg_each_value_read, bool_ptr_ptr, a, b)?,
        6 => invoke::call!(sift_agg_plan_unnest_keys, bool_ptr, a)?,
        _ => invoke::call!(sift_agg_plan_json_vars, ptr_ptr_ptr_bool, a, b, 0)?,
    };
    Ok([value, 0, 0, 0])
}
pub fn plan_inputs(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    bind_join!(a, b, g);
    let value = match c {
        0 => p2u(crate::plan::pb::core_bridge::plan_base_relids_rs(
            u2p(a).cast(),
            u2p(b).cast(),
        )?),
        1 => u64::from(crate::plan::pb::core_bridge::plan_fact_ok_rs(
            u2p(a).cast(),
            u2p(b).cast(),
        )?),
        2 => invoke::call!(sift_agg_partitioned_rel_ok, bool_ptr_ptr, a, b)?,
        3 => u64::from(crate::plan::pb::core_bridge::plan_query_ok_rs(
            u2p(a).cast(),
            u2p(b).cast(),
        )?),
        4 => call!(sift_agg_compile_on, bool_ptr_ptr_ptr, [0])?,
        5 => invoke::call!(sift_agg_rows_compile, bool_ptr_u32, a, b)?,
        6 => call!(
            sift_agg_compile_fact,
            bool_ptr_ptr_ptr_ptr_ptr_ptr_ptr,
            [0, 1, 2, 3, 4]
        )?,
        _ => invoke::call!(sift_agg_aggs_row_cost, f64_ptr_ptr, a, b)?,
    };
    Ok([value, 0, 0, 0])
}
pub fn series(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    bind_join!(a, b, g);
    let value = match c {
        0 => invoke::call!(sift_cte_series_nonempty, bool_ptr_ptr, a, 0)?,
        1 => invoke::call!(sift_cte_func_series_nonempty, bool_ptr, a)?,
        _ => call!(sift_agg_plan_scan_quals, bool_ptr_ptr_ptr, [0])?,
    };
    Ok([value, 0, 0, 0])
}
pub fn group(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    bind_join!(a, b, g);
    let value = match c {
        0 => {
            if g(0) != 0 {
                call!(sift_agg_group_new_within, ptr_ptr_ptr_ptr_u64, [1, 2])?
            } else {
                call!(sift_agg_group_new, ptr_ptr_ptr_ptr, [1])?
            }
        }
        1 => call!(sift_agg_group_next, bool_ptr_ptr_ptr, [0])?,
        2 => {
            let cb = join_cb(6)?;
            invoke::call!(
                sift_agg_order_run,
                ptr_ptr_ptr_ptr_ptr_ptr_ptr,
                a,
                b,
                g(0),
                0,
                p2u(cb),
                g(1)
            )?
        }
        3 => invoke::call!(sift_agg_order_next, bool_ptr_ptr, a, b)?,
        4 => invoke::call!(sift_agg_rel_open, ptr_ptr_ptr_ptr_bool, a, b, 0, g(0))?,
        5 => {
            if g(0) == 0 {
                invoke::call!(sift_agg_input_add_var, int_ptr_ptr, a, b)?
            } else {
                invoke::call!(sift_agg_input_add_value, int_ptr_ptr, a, b)?
            }
        }
        _ => {
            let mut ap = SiftApArgs::default();
            host_op!(ap, join_exec, u = [14], p = [u2p(a), u2p(b)])?;
            ap.u[0]
        }
    };
    Ok([value, 0, 0, 0])
}
pub fn parallel_join(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    bind_join!(a, b, g);
    let value = match c {
        0 => {
            let mut ap = SiftApArgs::default();
            ap.u[0] = 10;
            ap.u[1] = b;
            ap.p[0] = u2p(a);
            ap.p[1] = join_cb(4)?;
            ap.p[3] = join_cb(5)?;
            ap.p[2] = inp.as_ptr().cast_mut().cast();
            operations::join_exec(&mut ap)?;
            p2u(ap.p[0])
        }
        1 => call!(sift_gjoin_create, ptr_ptr_u32_u64_u64, [0, 1])?,
        2 => invoke::call!(sift_gjoin_probe_next, bool_ptr_ptr, a, b)?,
        3 => invoke::call!(sift_gjoin_next, bool_ptr_ptr, a, b)?,
        _ => invoke::call!(sift_gjoin_stats, ptr_ptr, a)?,
    };
    Ok([value, 0, 0, 0])
}
pub fn worker(a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    bind_join!(a, b, g);
    let value = match c {
        0 => invoke::call!(sift_jpar_worker_work_mem, u64_ptr, a)?,
        1 => call!(
            sift_jpar_buf_append,
            bool_ptr_ptr_u32_bool_ptr_u32,
            [0, 1, 2, 3]
        )?,
        2 => invoke::call!(sift_jpar_dsm_estimate, u64_u64_int, a, b)?,
        _ => invoke::call!(sift_jpar_worker_attach, ptr_ptr, a)?,
    };
    Ok([value, 0, 0, 0])
}
