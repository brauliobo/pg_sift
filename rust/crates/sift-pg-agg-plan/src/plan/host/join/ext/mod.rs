//! External Sift C-API leaf dispatch (`op 120..=156`) for `agg::plan::host::join`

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
pub use crate::plan::node::datum::sift_agg_vec_datum;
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
pub use crate::plan::pb::exports::sift_agg_plan_base_relids;
pub use crate::plan::pb::exports::sift_agg_plan_fact_ok;
pub use crate::plan::pb::exports::sift_agg_plan_query_ok;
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

pub fn jpg_ext(op: u32, a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    macro_rules! join_call {
        ($target:path, $sig:ident, $($index:literal),+) => {
            invoke::call!($target, $sig, a, b, $(g($index)),+)
        };
    }
    let value = match (op, c) {
        (120, 0) => invoke::call!(agg_planned_qual_may_raise, bool_ptr_ptr, a, b)?,
        (120, 1) => invoke::call!(agg_planned_expr_may_raise, bool_ptr_ptr, a, b)?,
        (120, 2) => invoke::call!(agg_planned_rinfos_may_raise, bool_ptr_ptr, a, b)?,
        (120, 3) => join_call!(agg_planned_expr_may_raise_after, bool_ptr_ptr_ptr, 0)?,
        (120, 4) => join_call!(
            agg_planned_virtual_expr_may_raise_after,
            bool_ptr_ptr_ptr,
            0
        )?,
        (120, _) => join_call!(
            agg_planned_support_call_may_raise,
            bool_ptr_u32_ptr_u32_u32,
            0,
            1,
            2
        )?,
        (121, 0) => invoke::call!(agg_node_may_raise, bool_ptr, a)?,
        (121, 1) => invoke::call!(agg_node_nonstrict, bool_ptr, a)?,
        (121, 2) => invoke::call!(agg_node_null_on_null, bool_ptr, a)?,
        (121, 3) => invoke::call!(agg_rinfos_may_raise, bool_ptr, a)?,
        (121, 4) => invoke::call!(agg_query_has_rls, bool_ptr, a)?,
        (121, 5) => invoke::call!(agg_rte_has_rls, bool_ptr_ptr, a, b)?,
        (121, _) => invoke::call!(agg_rel_security_ok, bool_ptr_ptr, a, b)?,
        (122, 0) => invoke::call!(agg_query_sorts_raise, bool_ptr, a)?,
        (122, 1) => invoke::call!(agg_query_aggs_may_raise, bool_ptr, a)?,
        (122, 2) => invoke::call!(agg_sort_raises, bool_ptr_ptr, a, b)?,
        (122, 3) => invoke::call!(agg_query_expr_may_raise, bool_ptr_ptr, a, b)?,
        (122, 4) => invoke::call!(agg_planned_query_has_outer_refs, bool_ptr, a)?,
        (122, 5) => invoke::call!(agg_type_user_compared, bool_u32, a)?,
        (122, 6) => join_call!(agg_btree_pair_user_proc, bool_u32_u32_u32, 0)?,
        (122, 7) => u64::from(crate::plan::host::inlines::agg_coll_det(a)?),
        (122, _) => u64::from(crate::plan::host::inlines::agg_refused_at(
            u2p(a),
            b,
            u2p(g(0)),
        )),
        (123, 0) => invoke::call!(sift_agg_plain_var, ptr_ptr, a)?,
        (123, 1) => crate::plan::host::inlines::sift_strip_relabel_const(u2p(a)) as usize as u64,
        (123, 2) => invoke::call!(sift_agg_pgexpr_plan_ok, bool_ptr_ptr, a, b)?,
        (123, 3) => invoke::call!(sift_agg_session_dependent, bool_ptr, a)?,
        (123, 4) => invoke::call!(sift_agg_piped_keeps_fact, bool_ptr, a)?,
        (123, 5) => invoke::call!(sift_agg_ext_new, ptr)?,
        (123, 6) => invoke::call!(sift_agg_spec_pack, ptr_ptr, a)?,
        (123, 7) => invoke::call!(sift_agg_spec_unpack, ptr_ptr_ptr, a, b)?,
        (123, _) => invoke::call!(sift_agg_has_numeric_paths, bool_ptr, a)?,
        (124, _) => {
            if c == 0 {
                return Ok([
                    crate::plan::host::inlines::sift_agg_class(a),
                    0,
                    invoke::call!(sift_agg_type_native, bool_u32, a)?,
                    0,
                ]);
            } else {
                return Ok([
                    0,
                    invoke::call!(sift_text_bytes_equal, bool_u32, a)?,
                    0,
                    invoke::call!(sift_distinct_collation_ok, bool_u32, a)?,
                ]);
            }
        }
        (125, _) => {
            return Ok([
                if a != 0 {
                    invoke::call!(sift_agg_result_vec_type, u32_u32, a)?
                } else {
                    0
                },
                crate::plan::host::inlines::sift_vec_cell_size(b),
                if c != 0 {
                    invoke::call!(sift_agg_placeholder_strip, ptr_ptr, c)?
                } else {
                    0
                },
                if c != 0 {
                    invoke::call!(sift_agg_placeholder_below_join, bool_ptr, c)?
                } else {
                    0
                },
            ]);
        }
        (126, _) => {
            return Ok([
                if a != 0 {
                    invoke::call!(sift_agg_gen_raises, bool_ptr, a)?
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
        (127, _) => {
            let ap = scalar_op(operations::join_exec, &[18])?;
            return Ok([ap.u[0], ap.u[1], ap.u[2], ap.u[3]]);
        }
        (128, _) => {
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
        (129, 0) => crate::plan::host::inlines::sift_vn_rewrite_tlist(u2p(a))? as usize as u64,
        (129, 1) => crate::plan::host::inlines::sift_vn_rewrite_aggs(u2p(a))? as usize as u64,
        (129, 2) => crate::plan::host::inlines::sift_op_strategies(a)? as usize as u64,
        (129, 3) => crate::plan::host::inlines::sift_int_key(a, b) as u64,
        (129, 4) => crate::plan::host::inlines::sift_int_key_datum(a, b as i64),
        (129, _) => invoke::call!(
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
        (130, 0) => invoke::call!(sift_agg_rel_owned, bool_u32_bool, a, b)?,
        (130, 1) => invoke::call!(sift_agg_index_owned, bool_ptr, a)?,
        (130, 2) => u64::from(crate::plan::host::inlines::sift_agg_rte_stored(u2p(a))),
        (130, 3) => invoke::call!(sift_agg_rel_scannable, bool_u32, a)?,
        (130, 4) => invoke::call!(sift_agg_rel_ordered, bool_u32_bool, a, b)?,
        (130, 5) => join_call!(sift_agg_rel_sorted_by, bool_u32_bool_ptr_int, 0, 1)?,
        (130, 6) => join_call!(sift_agg_rel_unique_on, bool_ptr_u32_ptr, 0)?,
        (130, _) => invoke::call!(sift_agg_cte_root, ptr_ptr_ptr, a, b)?,
        (131, _) => {
            return Ok([
                invoke::call!(sift_agg_att_not_null, bool_u32_int, a, b)?,
                u64::from(crate::plan::host::inlines::sift_att_notnull_validated(
                    a, b as i64,
                )?),
                0,
                0,
            ]);
        }
        (132, 0) => join_call!(
            sift_agg_lookups_guess,
            f64_ptr_ptr_ptr_ptr_int_f64,
            0,
            1,
            2,
            3
        )?,
        (132, 1) => join_call!(sift_agg_lookup_keys_guess, f64_ptr_ptr_i16_ptr, 0, 1)?,
        (132, 2) => join_call!(sift_agg_key_skew, f64_ptr_ptr_i16, 0)?,
        (132, 3) => join_call!(sift_agg_dim_cost, f64_ptr_ptr_ptr, 0)?,
        (132, _) => join_call!(sift_agg_read_cost, f64_ptr_ptr_ptr, 0)?,
        (133, 0) => join_call!(sift_agg_dim_join_paths, ptr_ptr_ptr_ptr_ptr_bool, 0, 1, 2)?,
        (133, 1) => join_call!(
            sift_agg_dim_path,
            ptr_ptr_ptr_ptr_u32_int_ptr_ptr,
            0,
            1,
            2,
            3,
            4
        )?,
        (133, 2) => join_call!(sift_agg_dim_project_pexprs, ptr_ptr_int_ptr_ptr, 0, 1)?,
        (133, 3) => invoke::call!(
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
        (133, _) => invoke::call!(sift_agg_is_lateral_arm_case, bool_ptr_ptr, a, b)?,
        (134, 0) => invoke::call!(sift_agg_quals_in_order, ptr_ptr_ptr, a, b)?,
        (134, 1) => join_call!(sift_agg_quals_sel, f64_ptr_ptr_int, 0)?,
        (134, 2) => join_call!(sift_agg_guarded_qual, ptr_ptr_ptr_ptr, 0)?,
        (134, 3) => invoke::call!(sift_agg_strip_safe_json_casts, ptr_ptr_ptr, a, b)?,
        (134, 4) => invoke::call!(sift_agg_group_exprs_of, ptr_ptr, a)?,
        (134, 5) => invoke::call!(sift_agg_reads_other_score, bool_ptr_u32, a, b)?,
        (134, 6) => invoke::call!(sift_agg_two_dead_left_dim, int_ptr, a)?,
        (134, 7) => invoke::call!(sift_agg_json_cast_order_ok, bool_ptr, a)?,
        (134, _) => join_call!(
            sift_agg_jsonb_expr_typeof_checked,
            bool_ptr_ptr_u32_ptr_ptr,
            0,
            1,
            2
        )?,
        (135, 0) => join_call!(sift_agg_exists_join_clause, bool_ptr_ptr_ptr, 0)?,
        (135, 1) => join_call!(sift_agg_exists_test_subplan, ptr_ptr_ptr_ptr, 0)?,
        (135, 2) => join_call!(sift_agg_exists_join, bool_ptr_ptr_ptr, 0)?,
        (135, 3) => join_call!(sift_agg_exists_test_dim, bool_ptr_ptr_ptr, 0)?,
        (135, 4) => invoke::call!(sift_agg_exists_subplan, ptr_ptr, a)?,
        (135, 5) => join_call!(sift_agg_exists_split, bool_ptr_ptr_ptr, 0)?,
        (135, 6) => invoke::call!(sift_agg_exists_split_else, ptr_ptr, a)?,
        (135, 7) => invoke::call!(sift_agg_exists_main_unique, bool_ptr_ptr, a, b)?,
        (135, 8) => invoke::call!(sift_agg_exists_test_dim_of, ptr_ptr_ptr, a, b)?,
        (135, _) => join_call!(sift_agg_exists_in_stmt, bool_ptr_ptr_ptr, 0)?,
        (136, 0) => join_call!(sift_agg_unnest_rte_joined, bool_ptr_ptr_ptr_ptr, 0, 1)?,
        (136, 1) => join_call!(sift_agg_series_rte, bool_ptr_ptr_ptr_ptr, 0, 1)?,
        (136, 2) => invoke::call!(sift_agg_series_quals, bool_ptr, a)?,
        (136, 3) => invoke::call!(sift_agg_series_cost, f64_f64, a)?,
        (136, 4) => invoke::call!(sift_agg_unnest_pairs_cost, f64_ptr_ptr, a, b)?,
        (136, 5) => join_call!(sift_agg_series_seed, bool_ptr_ptr_ptr_bool, 0, 1)?,
        (136, 6) => join_call!(sift_agg_unnest_seed, bool_ptr_ptr_ptr_bool, 0, 1)?,
        (136, 7) => join_call!(sift_agg_unnest_tests_seed, bool_ptr_ptr_ptr, 0)?,
        (136, _) => invoke::call!(sift_agg_unnest_seed_test_dims, bool_ptr_ptr, a, b)?,
        (137, 0) => invoke::call!(sift_agg_unnest_ready, bool_ptr, a)?,
        (137, 1) => invoke::call!(sift_agg_unnest_test_ri, bool_ptr_ptr, a, b)?,
        (137, 2) => invoke::call!(sift_agg_unnest_tests_exact_safe, bool_ptr, a)?,
        (137, 3) => invoke::call!(sift_agg_unnest_where_order_unsafe, bool_ptr_ptr, a, b)?,
        (137, 4) => invoke::call!(sift_agg_test_dim_keys_exact_safe, bool_ptr, a)?,
        (137, 5) => join_call!(sift_agg_unnest_split_flag, int_ptr_ptr_ptr, 0)?,
        (137, 6) => join_call!(sift_agg_unnest_column, bool_ptr_ptr_ptr, 0)?,
        (137, 7) => join_call!(sift_agg_unnest_test_elem_col, bool_ptr_int_ptr_ptr, 0, 1)?,
        (137, _) => invoke::call!(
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
        (138, 0) => join_call!(sift_agg_plan_read_column, bool_ptr_ptr_bool_ptr, 0, 1)?,
        (138, 1) => join_call!(sift_agg_plan_doc_column, bool_ptr_ptr_ptr, 0)?,
        (138, 2) => join_call!(sift_agg_star_column, bool_ptr_ptr_ptr, 0)?,
        (138, 3) => invoke::call!(
            sift_agg_pg_derived_col,
            bool_ptr_ptr_bool_ptr,
            a,
            b,
            0,
            g(0)
        )?,
        (138, 4) => invoke::call!(sift_agg_read_of, bool_ptr_ptr_bool_ptr, a, b, 0, g(0))?,
        (138, 5) => invoke::call!(sift_agg_each_value_read, bool_ptr_ptr, a, b)?,
        (138, 6) => invoke::call!(sift_agg_plan_unnest_keys, bool_ptr, a)?,
        (138, _) => invoke::call!(sift_agg_plan_json_vars, ptr_ptr_ptr_bool, a, b, 0)?,
        (139, 0) => invoke::call!(sift_agg_plan_base_relids, ptr_ptr_ptr, a, b)?,
        (139, 1) => invoke::call!(sift_agg_plan_fact_ok, bool_ptr_ptr, a, b)?,
        (139, 2) => invoke::call!(sift_agg_partitioned_rel_ok, bool_ptr_ptr, a, b)?,
        (139, 3) => invoke::call!(sift_agg_plan_query_ok, bool_ptr_ptr, a, b)?,
        (139, 4) => join_call!(sift_agg_compile_on, bool_ptr_ptr_ptr, 0)?,
        (139, 5) => invoke::call!(sift_agg_rows_compile, bool_ptr_u32, a, b)?,
        (139, 6) => join_call!(
            sift_agg_compile_fact,
            bool_ptr_ptr_ptr_ptr_ptr_ptr_ptr,
            0,
            1,
            2,
            3,
            4
        )?,
        (139, _) => invoke::call!(sift_agg_aggs_row_cost, f64_ptr_ptr, a, b)?,
        (140, 0) => invoke::call!(sift_cte_series_nonempty, bool_ptr_ptr, a, 0)?,
        (140, 1) => invoke::call!(sift_cte_func_series_nonempty, bool_ptr, a)?,
        (140, _) => join_call!(sift_agg_plan_scan_quals, bool_ptr_ptr_ptr, 0)?,
        (141, 0) => {
            if g(0) != 0 {
                join_call!(sift_agg_group_new_within, ptr_ptr_ptr_ptr_u64, 1, 2)?
            } else {
                join_call!(sift_agg_group_new, ptr_ptr_ptr_ptr, 1)?
            }
        }
        (141, 1) => join_call!(sift_agg_group_next, bool_ptr_ptr_ptr, 0)?,
        (141, 2) => {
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
        (141, 3) => invoke::call!(sift_agg_order_next, bool_ptr_ptr, a, b)?,
        (141, 4) => invoke::call!(sift_agg_rel_open, ptr_ptr_ptr_ptr_bool, a, b, 0, g(0))?,
        (141, 5) => {
            if g(0) == 0 {
                invoke::call!(sift_agg_input_add_var, int_ptr_ptr, a, b)?
            } else {
                invoke::call!(sift_agg_input_add_value, int_ptr_ptr, a, b)?
            }
        }
        (141, _) => {
            let mut ap = SiftApArgs::default();
            host_op!(ap, join_exec, u = [14], p = [u2p(a), u2p(b)])?;
            ap.u[0]
        }
        (142, 0) => {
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
        (142, 1) => join_call!(sift_gjoin_create, ptr_ptr_u32_u64_u64, 0, 1)?,
        (142, 2) => invoke::call!(sift_gjoin_probe_next, bool_ptr_ptr, a, b)?,
        (142, 3) => invoke::call!(sift_gjoin_next, bool_ptr_ptr, a, b)?,
        (142, _) => invoke::call!(sift_gjoin_stats, ptr_ptr, a)?,
        (143, 0) => invoke::call!(sift_jpar_worker_work_mem, u64_ptr, a)?,
        (143, 1) => join_call!(
            sift_jpar_buf_append,
            bool_ptr_ptr_u32_bool_ptr_u32,
            0,
            1,
            2,
            3
        )?,
        (143, 2) => invoke::call!(sift_jpar_dsm_estimate, u64_u64_int, a, b)?,
        (143, _) => invoke::call!(sift_jpar_worker_attach, ptr_ptr, a)?,
        _ => return tail::jpg_ext_part(op, a, b, c, inp),
    };
    Ok([value, 0, 0, 0])
}
