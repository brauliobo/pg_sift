//! External Sift C-API leaf dispatch (`op 120..=156`) for `r3_ajsp_ffi::join_pg_ap`
//! routed through `ap_host::try_fn` (zero per-function C code!).

#![cfg(feature = "host-pg")]

mod tail;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{join_cb, p2u, u2p};
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_op, ap_q, fd_batch, fd_get, fd_set, fd_set_batch, mem_op, try_fn,
};

pub(super) use crate::agg_core::exec::cube_approx::sift_agg_has_numeric_paths;
pub(super) use crate::agg_core::plan::fuse_api::sift_agg_group_order_may_raise;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_agg_cost;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_aggs_row_cost;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_arm_refused_cat;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_arm_refused_rows;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_base_lead_att;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_cte_root;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_dim_cost;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_group_exprs_of;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_group_spill_cost;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_join_dim_always_read;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_join_dim_quals_raise;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_join_dim_raises;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_join_eclasses_raise;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_join_fact_probe_quals;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_join_key_share;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_join_memoize_params_may_raise;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_join_path_always_read_first;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_join_rel_raises;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_key_skew;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_lead_heap_att;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_lookup_keys_guess;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_lookups_guess;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_plan_base_relids;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_plan_fact_ok;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_plan_query_ok;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_quals_sel;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_read_cost;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_reads_other_score;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_series_quals;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_series_rte;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_series_seed;
pub(super) use crate::agg_core::plan::pb::exports::sift_agg_stat_int_span;
pub(super) use crate::agg_core::plan::pb::join_star::sift_agg_series_cost;
pub(super) use crate::agg_core::plan::pg_scope::sift_jpar_buf_append;
pub(super) use crate::agg_core::plan::pg_scope::sift_jpar_dsm_estimate;
pub(super) use crate::agg_core::plan::pg_scope::sift_jpar_dsm_init;
pub(super) use crate::agg_core::plan::pg_scope::sift_jpar_dsm_reinit;
pub(super) use crate::agg_core::plan::pg_scope::sift_jpar_finish_stats;
pub(super) use crate::agg_core::plan::pg_scope::sift_jpar_read_stats;
pub(super) use crate::agg_core::plan::pg_scope::sift_jpar_record_stats;
pub(super) use crate::agg_core::plan::pg_scope::sift_jpar_run_build;
pub(super) use crate::agg_core::plan::pg_scope::sift_jpar_worker_attach;
pub(super) use crate::agg_core::plan::pg_scope::sift_jpar_worker_work_mem;
pub(super) use crate::agg_core::plan::pg_shells::sift_asof_close;
pub(super) use crate::agg_core::plan::pg_shells_spill::sift_gjoin_build;
pub(super) use crate::agg_core::plan::pg_shells_spill::sift_gjoin_build_done;
pub(super) use crate::agg_core::plan::pg_shells_spill::sift_gjoin_create;
pub(super) use crate::agg_core::plan::pg_shells_spill::sift_gjoin_free;
pub(super) use crate::agg_core::plan::pg_shells_spill::sift_gjoin_next;
pub(super) use crate::agg_core::plan::pg_shells_spill::sift_gjoin_probe;
pub(super) use crate::agg_core::plan::pg_shells_spill::sift_gjoin_probe_next;
pub(super) use crate::agg_core::plan::pg_shells_spill::sift_gjoin_set_filter;
pub(super) use crate::agg_core::plan::pg_shells_spill::sift_gjoin_stats;
pub(super) use crate::agg_core::plan::plan_emit_cost::sift_agg_plan_rows_scan_price;
pub(super) use crate::agg_core::plan::plan_emit_cost::sift_agg_star_dim_bytes;
pub(super) use crate::agg_core::plan::plan_extract_grain::sift_agg_compile_fact;
pub(super) use crate::agg_core::plan::star_plan::sift_agg_dim_project_pexprs;
pub(super) use crate::agg_core::plan::star_plan::sift_agg_star_column;
pub(super) use crate::agg_core::plan::star_plan::sift_agg_star_upper_paths;
pub(super) use crate::agg_core::plan::star_run_exports::sift_agg_star_budget;
pub(super) use crate::agg_core_b_ffi::shells::sift_text_bytes_equal;
pub(super) use crate::agg_core_b_ffi::shells_vexpr::sift_distinct_collation_ok;
pub(super) use crate::agg_core_b_ffi::shells_vexpr::sift_distinct_row_key;
pub(super) use crate::agg_core_b_ffi::shells_vexpr::sift_dkey_null;
pub(super) use crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_route_attach;
pub(super) use crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_route_build;
pub(super) use crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_route_explain;
pub(super) use crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_route_price;
pub(super) use crate::agg_plan_pl_rest_ffi::ast_helpers::sift_agg_plain_var;
pub(super) use crate::agg_plan_pl_rest_ffi::part::sift_agg_fact_paths;
pub(super) use crate::agg_plan_pl_rest_ffi::part::sift_agg_partitioned_rel_ok;
pub(super) use crate::agg_plan_pl_rest_ffi::path_build::sift_agg_explain_count;
pub(super) use crate::agg_plan_pl_rest_ffi::path_build::sift_agg_explain_index;
pub(super) use crate::agg_plan_pl_rest_ffi::path_build::sift_agg_spec_collect_params;
pub(super) use crate::agg_plan_pl_rest_ffi::plan_core::sift_agg_add_join_path;
pub(super) use crate::agg_plan_pl_rest_ffi::plan_core::sift_agg_compile_on;
pub(super) use crate::agg_plan_pl_rest_ffi::plan_core::sift_agg_index_owned;
pub(super) use crate::agg_plan_pl_rest_ffi::qual_filter::sift_agg_doc_present_var;
pub(super) use crate::agg_plan_pl_rest_ffi::qual_filter::sift_agg_guarded_qual;
pub(super) use crate::agg_plan_pl_rest_ffi::tail_b_c::sift_agg_placeholder_below_join;
pub(super) use crate::agg_plan_pl_rest_ffi::tail_b_c::sift_agg_placeholder_strip;
pub(super) use crate::agg_plan_pl_rest_ffi::tail_d::sift_agg_order_push_paths;
pub(super) use crate::agg_plan_pl_rest_ffi::tail_e_lu::sift_agg_is_lateral_arm_case;
pub(super) use crate::agg_plan_pl_rest_ffi::tail_e_lu::sift_agg_short_mutator;
pub(super) use crate::agg_plan_pl_rest_ffi::topn_rows::sift_agg_rows_add;
pub(super) use crate::agg_plan_pl_rest_ffi::topn_rows::sift_agg_rows_compile;
pub(super) use crate::ile::bounds_exists::agg_interval_day_bounds;
pub(super) use crate::ile::call_raises_ops::agg_btree_pair_user_proc;
pub(super) use crate::ile::call_raises_ops::agg_type_user_compared;
pub(super) use crate::ile::dim_keys::sift_agg_dim_join_paths;
pub(super) use crate::ile::dim_keys::sift_agg_dim_keys_join;
pub(super) use crate::ile::dim_keys::sift_agg_dim_path;
pub(super) use crate::ile::exists_split::sift_agg_exists_collect_filter_dims;
pub(super) use crate::ile::exists_split::sift_agg_exists_in_stmt;
pub(super) use crate::ile::exists_split::sift_agg_exists_join;
pub(super) use crate::ile::exists_split::sift_agg_exists_join_clause;
pub(super) use crate::ile::exists_split::sift_agg_exists_main_unique;
pub(super) use crate::ile::exists_split::sift_agg_exists_split;
pub(super) use crate::ile::exists_split::sift_agg_exists_split_else;
pub(super) use crate::ile::exists_split::sift_agg_exists_subplan;
pub(super) use crate::ile::exists_split::sift_agg_exists_test_dim;
pub(super) use crate::ile::exists_split::sift_agg_exists_test_dim_of;
pub(super) use crate::ile::exists_split::sift_agg_exists_test_subplan;
pub(super) use crate::ile::host_spec::sift_agg_ext_new;
pub(super) use crate::ile::host_spec::sift_agg_spec_pack;
pub(super) use crate::ile::host_spec::sift_agg_spec_unpack;
pub(super) use crate::ile::jsonb::sift_agg_jsonb_expr_typeof_checked;
pub(super) use crate::ile::jsonb::sift_agg_strip_safe_json_casts;
pub(super) use crate::ile::jsonb_exact::sift_agg_test_dim_keys_exact_safe;
pub(super) use crate::ile::jsonb_exact::sift_agg_unnest_tests_exact_safe;
pub(super) use crate::ile::keys_src::sift_agg_plan_scan_quals;
pub(super) use crate::ile::keys_src::sift_agg_rel_scannable;
pub(super) use crate::ile::keys_src::sift_agg_rescan_child;
pub(super) use crate::ile::keys_src::sift_agg_source_enter;
pub(super) use crate::ile::keys_src::sift_agg_table_spec_cost;
pub(super) use crate::ile::lat_plan::sift_agg_lateral_join_dim;
pub(super) use crate::ile::safety::agg_planned_qual_may_raise;
pub(super) use crate::ile::safety::agg_planned_rinfos_may_raise;
pub(super) use crate::ile::safety::agg_query_has_rls;
pub(super) use crate::ile::safety::agg_query_sorts_raise;
pub(super) use crate::ile::safety::agg_rel_security_ok;
pub(super) use crate::ile::safety::agg_rinfos_may_raise;
pub(super) use crate::ile::safety::agg_rte_has_rls;
pub(super) use crate::ile::safety::agg_sort_raises;
pub(super) use crate::ile::safety_pred::agg_node_may_raise;
pub(super) use crate::ile::safety_pred::agg_node_nonstrict;
pub(super) use crate::ile::safety_pred::agg_node_null_on_null;
pub(super) use crate::ile::safety_pred::agg_planned_expr_may_raise;
pub(super) use crate::ile::safety_pred::agg_planned_expr_may_raise_after;
pub(super) use crate::ile::safety_pred::agg_planned_query_has_outer_refs;
pub(super) use crate::ile::safety_pred::agg_planned_support_call_may_raise;
pub(super) use crate::ile::safety_pred::agg_planned_virtual_expr_may_raise_after;
pub(super) use crate::ile::safety_pred::agg_query_aggs_may_raise;
pub(super) use crate::ile::safety_pred::agg_query_expr_may_raise;
pub(super) use crate::ile::safety_pred::initplan_of;
pub(super) use crate::ile::unique_key::sift_agg_att_not_null;
pub(super) use crate::ile::unique_key::sift_agg_rel_unique_on;
pub(super) use crate::ile::util::sift_agg_rel_open;
pub(super) use crate::ile::util::sift_agg_rel_ordered;
pub(super) use crate::ile::util::sift_agg_rel_owned;
pub(super) use crate::ile::util::sift_agg_rel_sorted_by;
pub(super) use crate::ile::util::sift_agg_session_dependent;
pub(super) use crate::planner_ir_ffi::pl_cte_exports::sift_agg_gen_raises;
pub(super) use crate::planner_ir_ffi::pl_cte_exports::sift_agg_pg_derived_col;
pub(super) use crate::planner_ir_ffi::pl_cte_exports::sift_agg_piped_keeps_fact;
pub(super) use crate::planner_ir_ffi::pl_cte_exports::sift_agg_plan_doc_column;
pub(super) use crate::planner_ir_ffi::pl_cte_exports::sift_agg_plan_json_vars;
pub(super) use crate::planner_ir_ffi::pl_cte_exports::sift_agg_plan_read_column;
pub(super) use crate::planner_ir_ffi::pl_cte_exports::sift_agg_plan_unnest_keys;
pub(super) use crate::planner_ir_ffi::pl_cte_exports::sift_agg_read_of;
pub(super) use crate::planner_ir_ffi::pl_cte_exports::sift_cte_fold_consts;
pub(super) use crate::planner_ir_ffi::pl_cte_exports::sift_cte_func_series_nonempty;
pub(super) use crate::planner_ir_ffi::pl_cte_exports::sift_cte_series_nonempty;
pub(super) use crate::r3_apv_ffi::core_a::datum::sift_agg_result_put;
pub(super) use crate::r3_apv_ffi::core_a::datum::sift_agg_result_vec_type;
pub(super) use crate::r3_apv_ffi::core_a::datum::sift_agg_type_native;
pub(super) use crate::r3_apv_ffi::core_a::datum::sift_agg_vec_datum;
pub(super) use crate::r3_apv_ffi::core_a::dim_cache::sift_dimcache_whole_table;
pub(super) use crate::r3_apv_ffi::core_a::explain::sift_agg_explain_join_names;
pub(super) use crate::r3_apv_ffi::core_a::group_node::sift_agg_group_finish;
pub(super) use crate::r3_apv_ffi::core_a::group_node::sift_agg_group_free;
pub(super) use crate::r3_apv_ffi::core_a::group_node::sift_agg_group_new;
pub(super) use crate::r3_apv_ffi::core_a::group_node::sift_agg_group_new_within;
pub(super) use crate::r3_apv_ffi::core_a::group_node::sift_agg_group_next;
pub(super) use crate::r3_apv_ffi::core_a::group_node::sift_agg_group_update;
pub(super) use crate::r3_apv_ffi::core_a::misc::sift_agg_exec_begin;
pub(super) use crate::r3_apv_ffi::core_a::misc::sift_agg_exec_reset;
pub(super) use crate::r3_apv_ffi::group_order_api::sift_agg_explain_groups;
pub(super) use crate::r3_apv_ffi::group_order_api::sift_agg_order_end;
pub(super) use crate::r3_apv_ffi::group_order_api::sift_agg_order_next;
pub(super) use crate::r3_apv_ffi::group_order_api::sift_agg_order_run;
pub(super) use crate::r3_apv_ffi::jsonb_order_ffi::sift_agg_json_cast_order_ok;
pub(super) use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_item;
pub(super) use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_plan_ok;
pub(super) use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_input_add_value;
pub(super) use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_input_add_var;
pub(super) use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_input_init_info;
pub(super) use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_input_init_rel;
pub(super) use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_input_init_table;
pub(super) use crate::sys::crt::host::runtime_ext::sift_mem_alloc;
pub(super) use crate::sys::crt::host::store_host::sift_store_ops_for_oid;
pub(super) use crate::sys::crt::host::store_host::sift_store_ops_require;
#[cfg(feature = "testing")]
pub(super) use crate::sys::crt::test_pg::mem_leak::sift_mem_assert_within;
pub(super) use crate::unnest_pg::cells_two_dead::sift_agg_two_dead_left_dim;
pub(super) use crate::unnest_pg::exists_plan::sift_agg_unnest_exists_seed;
pub(super) use crate::unnest_pg::exists_plan::sift_agg_unnest_split_flag;
pub(super) use crate::unnest_pg::exists_plan::sift_agg_unnest_test_info;
pub(super) use crate::unnest_pg::exists_plan::sift_agg_unnest_test_ri;
pub(super) use crate::unnest_pg::exists_plan::sift_agg_unnest_tests_beside;
pub(super) use crate::unnest_pg::exists_plan::sift_agg_unnest_tests_seed;
pub(super) use crate::unnest_pg::jsonb::sift_agg_unnest_rte_joined;
pub(super) use crate::unnest_pg::jsonb_seed::sift_agg_each_value_read;
pub(super) use crate::unnest_pg::jsonb_seed::sift_agg_unnest_column;
pub(super) use crate::unnest_pg::jsonb_seed::sift_agg_unnest_seed;
pub(super) use crate::unnest_pg::plan::sift_agg_quals_in_order;
pub(super) use crate::unnest_pg::plan::sift_agg_unnest_ready;
pub(super) use crate::unnest_pg::plan::sift_agg_unnest_where_order_unsafe;
pub(super) use crate::unnest_pg::plan_cost::sift_agg_unnest_pairs_cost;
pub(super) use crate::unnest_pg::test_dim_plan::sift_agg_unnest_seed_test_dims;
pub(super) use crate::unnest_pg::test_dim_plan::sift_agg_unnest_test_elem_col;

unsafe extern "C" {
    pub(super) fn sift_jrnl_vouches(
        a: *mut c_void,
        b: *mut c_void,
        s: *const c_void,
        sn: *mut c_void,
    ) -> u32;
    pub(super) fn sift_jrnl_inserted_rows(
        a: *mut c_void,
        b: *mut c_void,
        s: *const c_void,
        sn: *mut c_void,
    ) -> u64;
    pub(super) fn sift_jrnl_changed(
        a: *mut c_void,
        b: *mut c_void,
        s: *const c_void,
        sn: *mut c_void,
        m: u32,
        f: bool,
        k: *mut c_void,
    ) -> u32;
    pub(super) fn sift_conn_probe_begin(
        cx: *mut c_void,
        r: *mut c_void,
        a: i16,
        sn: *mut c_void,
    ) -> *mut c_void;
    pub(super) fn sift_conn_probe_batch(
        p: *mut c_void,
        k: *const i64,
        z: *mut c_void,
        n: u32,
        o: *mut bool,
    );
}

pub(super) fn call_short_mutator(a: &mut [u64; 5]) -> Result<u64, SiftError> {
    Ok(try_fn(
        113,
        sift_agg_short_mutator as *const () as *mut c_void,
        &[a[0], a[1], a[2], a[3], a[4], 0],
    )?[0])
}

pub(super) fn detoast_range_datum(d: u64) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    ap.u[0] = 5;
    ap.u[1] = d;
    ap_op(108, &mut ap)?;
    Ok(p2u(ap.p[0]))
}

pub(super) fn tupdesc_attr(td: u64, idx: u64) -> Result<[u64; 4], SiftError> {
    let mut ap = SiftApArgs::default();
    ap.u[0] = 15;
    ap.p[0] = u2p(td);
    ap.i[0] = idx as i64;
    ap_q(11, &mut ap);
    Ok([ap.u[0], ap.u[1], ap.u[2], ap.u[3]])
}

pub(super) fn jpg_ext(op: u32, a: u64, b: u64, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    macro_rules! tf {
        ($sig:expr, $fn:expr, $($arg:expr),*) => {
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
                7 => u64::from(crate::agg_plan_ffi::ap_inlines::agg_coll_det(a)?),
                _ => u64::from(crate::agg_plan_ffi::ap_inlines::agg_refused_at(
                    u2p(a),
                    b,
                    u2p(g(0)),
                )),
            }
        }
        123 => {
            out[0] = match c {
                0 => tf!(21, sift_agg_plain_var, a),
                1 => crate::agg_plan_ffi::ap_inlines::sift_strip_relabel_const(u2p(a)) as usize
                    as u64,
                2 => tf!(1, sift_agg_pgexpr_plan_ok, a, b),
                3 => tf!(0, sift_agg_session_dependent, a),
                4 => tf!(0, sift_agg_piped_keeps_fact, a),
                5 => tf!(69, sift_agg_ext_new, 0),
                6 => tf!(21, sift_agg_spec_pack, a),
                7 => tf!(22, sift_agg_spec_unpack, a, b),
                _ => tf!(0, sift_agg_has_numeric_paths, a),
            }
        }
        124 => {
            if c == 0 {
                out = [
                    crate::agg_plan_ffi::ap_inlines::sift_agg_class(a),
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
                crate::agg_plan_ffi::ap_inlines::sift_vec_cell_size(b),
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
                    u64::from(crate::agg_plan_ffi::ap_inlines::sift_agg_ext_piped(u2p(c)))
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
                crate::agg_plan_ffi::ap_inlines::sift_hash_budget()?,
                crate::agg_plan_ffi::ap_inlines::sift_work_budget(),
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
                0 => {
                    crate::agg_plan_ffi::ap_inlines::sift_vn_rewrite_tlist(u2p(a))? as usize as u64
                }
                1 => crate::agg_plan_ffi::ap_inlines::sift_vn_rewrite_aggs(u2p(a))? as usize as u64,
                2 => crate::agg_plan_ffi::ap_inlines::sift_op_strategies(a)? as usize as u64,
                3 => crate::agg_plan_ffi::ap_inlines::sift_int_key(a, b) as u64,
                4 => crate::agg_plan_ffi::ap_inlines::sift_int_key_datum(a, b as i64),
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
                2 => u64::from(crate::agg_plan_ffi::ap_inlines::sift_agg_rte_stored(u2p(a))),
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
                u64::from(crate::agg_plan_ffi::ap_inlines::sift_att_notnull_validated(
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
