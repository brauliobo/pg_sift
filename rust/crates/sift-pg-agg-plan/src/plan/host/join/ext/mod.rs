//! External Sift C-API leaf dispatch (`op 120..=156`) for `agg::plan::host::join`
//! routed through `ap_host::try_fn` (zero per-function C code!).

pub use crate::hooks::{sift_conn_probe_batch, sift_conn_probe_begin};
pub use crate::hooks::{sift_jrnl_changed, sift_jrnl_inserted_rows, sift_jrnl_vouches};
#[cfg(feature = "host-pg")]
pub mod tail;

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{join_cb, p2u, u2p};
use crate::plan::host::client::{
    SiftApArgs, ap_op, ap_q, fd_batch, fd_get, fd_set_batch, mem_op, try_fn,
};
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
    Ok(try_fn(
        178,
        sift_agg_short_mutator as *const () as *mut c_void,
        &[a[0], a[1], a[2], a[3], a[4]],
    )?[0])
}

pub fn detoast_range_datum(d: u64) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    ap.u[0] = 5;
    ap.u[1] = d;
    ap_op(108, &mut ap)?;
    Ok(p2u(ap.p[0]))
}

pub fn tupdesc_attr(td: u64, idx: u64) -> Result<[u64; 4], SiftError> {
    let mut ap = SiftApArgs::default();
    ap.u[0] = 15;
    ap.p[0] = u2p(td);
    ap.i[0] = idx as i64;
    ap_q(11, &mut ap);
    Ok([ap.u[0], ap.u[1], ap.u[2], ap.u[3]])
}

pub fn jpg_ext(op: u32, a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    macro_rules! tf {
        ($sig:expr, $fn:expr $(, $arg:expr)*) => {
            try_fn($sig, $fn as *const () as *mut c_void, &[$($arg),*])?[0]
        };
    }
    match op {
        120 => {
            out[0] = match c {
                0 => tf!(1, agg_planned_qual_may_raise, a, b),
                1 => tf!(1, agg_planned_expr_may_raise, a, b),
                2 => tf!(1, agg_planned_rinfos_may_raise, a, b),
                3 => tf!(3, agg_planned_expr_may_raise_after, a, b, g(0)),
                4 => tf!(3, agg_planned_virtual_expr_may_raise_after, a, b, g(0)),
                _ => tf!(
                    133,
                    agg_planned_support_call_may_raise,
                    a,
                    b,
                    g(0),
                    g(1),
                    g(2)
                ),
            }
        }
        121 => {
            out[0] = match c {
                0 => tf!(0, agg_node_may_raise, a),
                1 => tf!(0, agg_node_nonstrict, a),
                2 => tf!(0, agg_node_null_on_null, a),
                3 => tf!(0, agg_rinfos_may_raise, a),
                4 => tf!(0, agg_query_has_rls, a),
                5 => tf!(1, agg_rte_has_rls, a, b),
                _ => tf!(1, agg_rel_security_ok, a, b),
            }
        }
        122 => {
            out[0] = match c {
                0 => tf!(0, agg_query_sorts_raise, a),
                1 => tf!(0, agg_query_aggs_may_raise, a),
                2 => tf!(1, agg_sort_raises, a, b),
                3 => tf!(1, agg_query_expr_may_raise, a, b),
                4 => tf!(0, agg_planned_query_has_outer_refs, a),
                5 => tf!(5, agg_type_user_compared, a),
                6 => tf!(134, agg_btree_pair_user_proc, a, b, g(0)),
                7 => u64::from(crate::plan::host::inlines::agg_coll_det(a)?),
                _ => u64::from(crate::plan::host::inlines::agg_refused_at(
                    u2p(a),
                    b,
                    u2p(g(0)),
                )),
            }
        }
        123 => {
            out[0] = match c {
                0 => tf!(21, sift_agg_plain_var, a),
                1 => crate::plan::host::inlines::sift_strip_relabel_const(u2p(a)) as usize as u64,
                2 => tf!(1, sift_agg_pgexpr_plan_ok, a, b),
                3 => tf!(0, sift_agg_session_dependent, a),
                4 => tf!(0, sift_agg_piped_keeps_fact, a),
                5 => tf!(69, sift_agg_ext_new),
                6 => tf!(21, sift_agg_spec_pack, a),
                7 => tf!(22, sift_agg_spec_unpack, a, b),
                _ => tf!(0, sift_agg_has_numeric_paths, a),
            }
        }
        124 => {
            if c == 0 {
                out = [
                    crate::plan::host::inlines::sift_agg_class(a),
                    0,
                    tf!(5, sift_agg_type_native, a),
                    0,
                ];
            } else {
                out = [
                    0,
                    tf!(5, sift_text_bytes_equal, a),
                    0,
                    tf!(5, sift_distinct_collation_ok, a),
                ];
            }
        }
        125 => {
            out = [
                if a != 0 {
                    tf!(60, sift_agg_result_vec_type, a)
                } else {
                    0
                },
                crate::plan::host::inlines::sift_vec_cell_size(b),
                if c != 0 {
                    tf!(21, sift_agg_placeholder_strip, c)
                } else {
                    0
                },
                if c != 0 {
                    tf!(0, sift_agg_placeholder_below_join, c)
                } else {
                    0
                },
            ];
        }
        126 => {
            out = [
                if a != 0 {
                    tf!(0, sift_agg_gen_raises, a)
                } else {
                    0
                },
                if b != 0 {
                    tf!(0, sift_agg_group_order_may_raise, b)
                } else {
                    0
                },
                if c != 0 {
                    u64::from(crate::plan::host::inlines::sift_agg_ext_piped(u2p(c)))
                } else {
                    0
                },
                0,
            ];
        }
        127 => {
            let mut ap = SiftApArgs::default();
            ap.u[0] = 18;
            ap_op(406, &mut ap)?;
            out = [ap.u[0], ap.u[1], ap.u[2], ap.u[3]];
        }
        128 => {
            out = [
                crate::plan::host::inlines::sift_hash_budget()?,
                crate::plan::host::inlines::sift_work_budget(),
                if a != 0 {
                    tf!(126, sift_agg_star_budget, a)
                } else {
                    0
                },
                0,
            ];
        }
        129 => {
            out[0] = match c {
                0 => crate::plan::host::inlines::sift_vn_rewrite_tlist(u2p(a))? as usize as u64,
                1 => crate::plan::host::inlines::sift_vn_rewrite_aggs(u2p(a))? as usize as u64,
                2 => crate::plan::host::inlines::sift_op_strategies(a)? as usize as u64,
                3 => crate::plan::host::inlines::sift_int_key(a, b) as u64,
                4 => crate::plan::host::inlines::sift_int_key_datum(a, b as i64),
                _ => tf!(
                    100,
                    sift_agg_star_dim_bytes,
                    a,
                    b,
                    g(0),
                    g(1),
                    g(2),
                    g(3),
                    g(4),
                    g(5)
                ),
            }
        }
        130 => {
            out[0] = match c {
                0 => tf!(7, sift_agg_rel_owned, a, b),
                1 => tf!(0, sift_agg_index_owned, a),
                2 => u64::from(crate::plan::host::inlines::sift_agg_rte_stored(u2p(a))),
                3 => tf!(5, sift_agg_rel_scannable, a),
                4 => tf!(7, sift_agg_rel_ordered, a, b),
                5 => tf!(17, sift_agg_rel_sorted_by, a, b, g(0), g(1)),
                6 => tf!(15, sift_agg_rel_unique_on, a, b, g(0)),
                _ => tf!(22, sift_agg_cte_root, a, b),
            }
        }
        131 => {
            out = [
                tf!(8, sift_agg_att_not_null, a, b),
                u64::from(crate::plan::host::inlines::sift_att_notnull_validated(
                    a, b as i64,
                )?),
                0,
                0,
            ];
        }
        132 => {
            out[0] = match c {
                0 => tf!(116, sift_agg_lookups_guess, a, b, g(0), g(1), g(2), g(3)),
                1 => tf!(140, sift_agg_lookup_keys_guess, a, b, g(0), g(1)),
                2 => tf!(46, sift_agg_key_skew, a, b, g(0)),
                3 => tf!(141, sift_agg_dim_cost, a, b, g(0)),
                _ => tf!(141, sift_agg_read_cost, a, b, g(0)),
            }
        }
        133 => {
            out[0] = match c {
                0 => tf!(117, sift_agg_dim_join_paths, a, b, g(0), g(1), g(2)),
                1 => tf!(101, sift_agg_dim_path, a, b, g(0), g(1), g(2), g(3), g(4)),
                2 => tf!(142, sift_agg_dim_project_pexprs, a, b, g(0), g(1)),
                3 => tf!(102, sift_agg_lateral_join_dim, a, a, 0, b, g(0), g(1), g(2)),
                _ => tf!(1, sift_agg_is_lateral_arm_case, a, b),
            }
        }
        134 => {
            out[0] = match c {
                0 => tf!(22, sift_agg_quals_in_order, a, b),
                1 => tf!(45, sift_agg_quals_sel, a, b, g(0)),
                2 => tf!(25, sift_agg_guarded_qual, a, b, g(0)),
                3 => tf!(22, sift_agg_strip_safe_json_casts, a, b),
                4 => tf!(21, sift_agg_group_exprs_of, a),
                5 => tf!(9, sift_agg_reads_other_score, a, b),
                6 => tf!(56, sift_agg_two_dead_left_dim, a),
                7 => tf!(0, sift_agg_json_cast_order_ok, a),
                _ => tf!(
                    79,
                    sift_agg_jsonb_expr_typeof_checked,
                    a,
                    b,
                    g(0),
                    g(1),
                    g(2)
                ),
            }
        }
        135 => {
            out[0] = match c {
                0 => tf!(3, sift_agg_exists_join_clause, a, b, g(0)),
                1 => tf!(25, sift_agg_exists_test_subplan, a, b, g(0)),
                2 => tf!(3, sift_agg_exists_join, a, b, g(0)),
                3 => tf!(3, sift_agg_exists_test_dim, a, b, g(0)),
                4 => tf!(21, sift_agg_exists_subplan, a),
                5 => tf!(3, sift_agg_exists_split, a, b, g(0)),
                6 => tf!(21, sift_agg_exists_split_else, a),
                7 => tf!(1, sift_agg_exists_main_unique, a, b),
                8 => tf!(22, sift_agg_exists_test_dim_of, a, b),
                _ => tf!(3, sift_agg_exists_in_stmt, a, b, g(0)),
            }
        }
        136 => {
            out[0] = match c {
                0 => tf!(149, sift_agg_unnest_rte_joined, a, b, g(0), g(1)),
                1 => tf!(149, sift_agg_series_rte, a, b, g(0), g(1)),
                2 => tf!(0, sift_agg_series_quals, a),
                3 => tf!(50, sift_agg_series_cost, a),
                4 => tf!(42, sift_agg_unnest_pairs_cost, a, b),
                5 => tf!(143, sift_agg_series_seed, a, b, g(0), g(1)),
                6 => tf!(143, sift_agg_unnest_seed, a, b, g(0), g(1)),
                7 => tf!(3, sift_agg_unnest_tests_seed, a, b, g(0)),
                _ => tf!(1, sift_agg_unnest_seed_test_dims, a, b),
            }
        }
        137 => {
            out[0] = match c {
                0 => tf!(0, sift_agg_unnest_ready, a),
                1 => tf!(1, sift_agg_unnest_test_ri, a, b),
                2 => tf!(0, sift_agg_unnest_tests_exact_safe, a),
                3 => tf!(1, sift_agg_unnest_where_order_unsafe, a, b),
                4 => tf!(0, sift_agg_test_dim_keys_exact_safe, a),
                5 => tf!(144, sift_agg_unnest_split_flag, a, b, g(0)),
                6 => tf!(3, sift_agg_unnest_column, a, b, g(0)),
                7 => tf!(64, sift_agg_unnest_test_elem_col, a, b, g(0), g(1)),
                _ => tf!(
                    103,
                    sift_agg_unnest_test_info,
                    a,
                    b,
                    1,
                    g(0),
                    g(1),
                    g(2),
                    0,
                    0
                ),
            }
        }
        138 => {
            out[0] = match c {
                0 => tf!(4, sift_agg_plan_read_column, a, b, g(0), g(1)),
                1 => tf!(3, sift_agg_plan_doc_column, a, b, g(0)),
                2 => tf!(3, sift_agg_star_column, a, b, g(0)),
                3 => tf!(4, sift_agg_pg_derived_col, a, b, 0, g(0)),
                4 => tf!(4, sift_agg_read_of, a, b, 0, g(0)),
                5 => tf!(1, sift_agg_each_value_read, a, b),
                6 => tf!(0, sift_agg_plan_unnest_keys, a),
                _ => tf!(24, sift_agg_plan_json_vars, a, b, 0),
            }
        }
        139 => {
            out[0] = match c {
                0 => tf!(22, sift_agg_plan_base_relids, a, b),
                1 => tf!(1, sift_agg_plan_fact_ok, a, b),
                2 => tf!(1, sift_agg_partitioned_rel_ok, a, b),
                3 => tf!(1, sift_agg_plan_query_ok, a, b),
                4 => tf!(3, sift_agg_compile_on, a, b, g(0)),
                5 => tf!(9, sift_agg_rows_compile, a, b),
                6 => tf!(
                    104,
                    sift_agg_compile_fact,
                    a,
                    b,
                    g(0),
                    g(1),
                    g(2),
                    g(3),
                    g(4)
                ),
                _ => tf!(42, sift_agg_aggs_row_cost, a, b),
            }
        }
        140 => {
            out[0] = match c {
                0 => tf!(1, sift_cte_series_nonempty, a, 0),
                1 => tf!(0, sift_cte_func_series_nonempty, a),
                _ => tf!(3, sift_agg_plan_scan_quals, a, b, g(0)),
            }
        }
        141 => {
            out[0] = match c {
                0 => {
                    if g(0) != 0 {
                        tf!(112, sift_agg_group_new_within, a, b, g(1), g(2))
                    } else {
                        tf!(25, sift_agg_group_new, a, b, g(1))
                    }
                }
                1 => tf!(3, sift_agg_group_next, a, b, g(0)),
                2 => {
                    let cb = join_cb(6)?;
                    tf!(113, sift_agg_order_run, a, b, g(0), 0, p2u(cb), g(1))
                }
                3 => tf!(1, sift_agg_order_next, a, b),
                4 => tf!(123, sift_agg_rel_open, a, b, 0, g(0)),
                5 => {
                    if g(0) == 0 {
                        tf!(58, sift_agg_input_add_var, a, b)
                    } else {
                        tf!(58, sift_agg_input_add_value, a, b)
                    }
                }
                _ => {
                    let mut ap = SiftApArgs::default();
                    ap.u[0] = 14;
                    ap.p[0] = u2p(a);
                    ap.p[1] = u2p(b);
                    ap_op(406, &mut ap)?;
                    ap.u[0]
                }
            }
        }
        142 => {
            out[0] = match c {
                0 => {
                    let mut ap = SiftApArgs::default();
                    ap.u[0] = 10;
                    ap.u[1] = b;
                    ap.p[0] = u2p(a);
                    ap.p[1] = join_cb(4)?;
                    ap.p[3] = join_cb(5)?;
                    ap.p[2] = inp.as_ptr().cast_mut().cast();
                    ap_op(406, &mut ap)?;
                    p2u(ap.p[0])
                }
                1 => tf!(114, sift_gjoin_create, a, b, g(0), g(1)),
                2 => tf!(1, sift_gjoin_probe_next, a, b),
                3 => tf!(1, sift_gjoin_next, a, b),
                _ => tf!(21, sift_gjoin_stats, a),
            }
        }
        143 => {
            out[0] = match c {
                0 => tf!(62, sift_jpar_worker_work_mem, a),
                1 => tf!(111, sift_jpar_buf_append, a, b, g(0), g(1), g(2), g(3)),
                2 => tf!(124, sift_jpar_dsm_estimate, a, b),
                _ => tf!(21, sift_jpar_worker_attach, a),
            }
        }
        _ => return tail::jpg_ext_part(op, a, b, c, inp),
    }
    Ok(out)
}
