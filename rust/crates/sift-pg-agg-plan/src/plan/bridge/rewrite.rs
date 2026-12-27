//! `SIFT_HOST_TRY`-safe FFI wrappers around `src/host_pg/agg_plan_pg_pl_rest.c`
//! and external C planner function pointers (never invoked directly from Rust!).

#![cfg(feature = "host-pg")]

pub use crate::hooks::sift_agg_pgexpr_item;
pub use crate::hooks::sift_agg_preagg_has_elem_distinct;
pub use crate::hooks::sift_agg_price_preagg;
pub use crate::hooks::sift_agg_threads_price;
pub use crate::hooks::sift_is_score_expr;
pub use crate::hooks::sift_scope_journal_managed;
pub use crate::hooks::xtime_bound;
pub use crate::hooks::{sift_agg_col_order_ok, sift_text_bytes_equal};
pub use crate::hooks::{sift_agg_gen_compile, sift_agg_gen_fits};
pub use crate::hooks::{sift_agg_has_numeric_paths, sift_agg_spec_path_avgs};
pub use crate::hooks::{
    sift_agg_in_target, sift_agg_join_cut_rels, sift_agg_join_has_custom_path,
    sift_agg_placeholder_is_expr, sift_agg_rels_have_index, sift_agg_spec_ext,
};
pub use crate::hooks::{
    sift_agg_join_parallel_safe, sift_agg_par_add_path, sift_agg_par_add_rows,
    sift_agg_par_rows_serial_why,
};
pub use crate::hooks::{sift_agg_part_prune_at_start, sift_agg_part_prune_plan};
pub use crate::hooks::{sift_agg_topn_bound, sift_agg_topn_desc, sift_agg_topn_explain};
pub use crate::hooks::{sift_default_btree_opclass, sift_explain_index};
pub use crate::hooks::{
    sift_store_caps_intersect, sift_store_ops_for_oid, sift_store_order_ops,
    sift_store_table_operand_exact,
};
pub use crate::ile::call_raises::agg_rte_raises_itself;
pub use crate::ile::call_raises_ops::agg_inner_quals;
pub use crate::ile::dim_keys::{sift_agg_dim_keys_filter, sift_agg_dim_keys_plan};
pub use crate::ile::host_spec::{
    sift_agg_ext_resolve, sift_agg_spec_pack, sift_agg_spec_renames, sift_agg_spec_unpack,
};
pub use crate::ile::jsonb::{sift_agg_fact_numeric_paths, sift_agg_strip_safe_json_casts};
pub use crate::ile::jsonb_exact::sift_agg_rel_exact_bounded;
pub use crate::ile::keys_src::{
    sift_agg_base_rel_ok, sift_agg_plan_bind, sift_agg_rel_scannable, sift_agg_rel_sources_alloc,
    sift_agg_source_scan_price, sift_agg_table_qual_cost,
};
pub use crate::ile::lat_plan::sift_agg_lateral_adopt;
pub use crate::ile::periodic_text::{
    sift_agg_search_key_first, sift_agg_text_clause, sift_agg_text_match,
};
pub use crate::ile::safety::{
    agg_planned_qual_may_raise, agg_query_has_rls, agg_query_reads_rls, agg_query_rte_has_rls,
    agg_query_sorts_raise, agg_rel_security_ok, agg_relid_has_rls, agg_rte_has_rls,
};
pub use crate::ile::safety_pred::{
    agg_cte_body_expr_may_raise_stack, agg_index_complete, agg_node_has_extern_param,
    agg_node_has_param, agg_node_may_raise, agg_node_nonstrict, agg_node_null_on_null,
    agg_op_strategy, agg_planned_expr_may_raise, agg_planned_virtual_expr_may_raise,
    agg_query_aggs_may_raise, agg_query_expr_may_raise, agg_query_qual_may_raise,
    agg_type_equal_image, initplan_ok,
};
pub use crate::ile::unique_key::{
    sift_agg_att_not_null, sift_agg_unique_key, sift_agg_unique_key_under,
};
pub use crate::ile::util::{
    sift_agg_force_price, sift_agg_rel_owned, sift_agg_rel_row_frac, sift_agg_rel_sorted_by,
    sift_list_hash, sift_node_hash,
};
pub use crate::plan::bridge::shells_spill::sift_agg_unnest_length_vars;
pub use crate::plan::cte::exports::{
    sift_agg_derived_col, sift_agg_doc_nulls_as_presence, sift_agg_gen_raises,
    sift_agg_lateral_raising_ok, sift_agg_pg_derived_col, sift_agg_plan_column,
    sift_agg_plan_expr_column, sift_agg_plan_index, sift_agg_plan_json_test,
    sift_agg_plan_json_vars, sift_agg_plan_opfamily, sift_agg_plan_rows_notnull,
    sift_agg_plan_table, sift_agg_plan_unnest_keys, sift_agg_read_numeric_path, sift_agg_read_of,
    sift_agg_single_refused, sift_agg_window_isolates_key, sift_cte_cols_read,
    sift_cte_join_needs_deferred_fence,
};
pub use crate::plan::fuse::api::{sift_agg_fuse_plan_ok, sift_agg_fuse_plan_paths};
pub use crate::plan::fuse::show::sift_agg_json_length_qual;
pub use crate::plan::ir::emit_cost::{
    sift_agg_partition_rows_cost, sift_agg_plan_bound_scan, sift_agg_plan_scan_cost,
    sift_agg_star_pass_cost,
};
pub use crate::plan::ir::extract_grain::{
    sift_agg_date_trunc_source, sift_agg_date_trunc_unit, sift_agg_distinct_paths,
};
pub use crate::plan::join::plan::lookup::{sift_agg_join_rows_paths, sift_agg_lookup_paths};
pub use crate::plan::join::push::sift_agg_join_push_paths;
pub use crate::plan::node::datum::{sift_agg_key_generic, sift_agg_type_native};
pub use crate::plan::node::explain::sift_agg_deparse_planning;
pub use crate::plan::node::misc::sift_agg_numeric_paths;
pub use crate::plan::order::jsonb::sift_agg_json_cast_order_ok;
pub use crate::plan::order::latest::{sift_agg_grouped_topk, sift_agg_topk_limit};
pub use crate::plan::pb::core::sift_agg_cold_share;
pub use crate::plan::pb::cost_scan::{sift_agg_scan_cost, sift_agg_topk_offset_cost};
pub use crate::plan::pb::exports::card::sift_agg_aggs_row_cost;
pub use crate::plan::pb::exports::card::sift_agg_clause_prune;
pub use crate::plan::pb::exports::card::sift_agg_compile_text;
pub use crate::plan::pb::exports::card::sift_agg_distinct_sort_cost;
pub use crate::plan::pb::exports::card::sift_agg_open_cost;
pub use crate::plan::pb::exports::card::sift_agg_quals_sel;
pub use crate::plan::pb::exports::card::sift_agg_reads_other_score;
pub use crate::plan::pb::exports::card::sift_agg_reported_groups;
pub use crate::plan::pb::exports::card::sift_agg_scan_price;
pub use crate::plan::pb::exports::card::sift_agg_score_col;
pub use crate::plan::pb::exports::card::sift_agg_sets_groups;
pub use crate::plan::pb::exports::card::sift_agg_source_group_path;
pub use crate::plan::pb::exports::card::sift_agg_spec_ncols_read;
pub use crate::plan::pb::exports::card::sift_agg_text_qual;
pub use crate::plan::pb::exports::join::sift_agg_marker_joins;
pub use crate::plan::pb::exports::join::sift_agg_marker_take;
pub use crate::plan::pb::exports::join::sift_agg_tests_contains_quals;
pub use crate::plan::pb::exports::{
    sift_agg_agg_kind, sift_agg_agg_kind_with_constant, sift_agg_arm_plan_note,
    sift_agg_arm_priced_spill, sift_agg_arm_refused_by, sift_agg_arm_refused_rows,
    sift_agg_arm_used, sift_agg_const_grouping_ok, sift_agg_const_key_groupings,
    sift_agg_const_keys_as_written, sift_agg_const_keys_output, sift_agg_cut_find,
    sift_agg_group_exprs_of, sift_agg_group_spill_cost, sift_agg_kind_takes,
    sift_agg_kind_takes_col, sift_agg_make_date_pli, sift_agg_normal_cost, sift_agg_note_normal,
    sift_agg_plan_fact_ok, sift_agg_plan_shape, sift_agg_refuse, sift_agg_slice_cuts,
    sift_agg_tid_qual, sift_agg_union_day_shifts, sift_shared_flatten_join_vars,
};
pub use crate::plan::pb::misc_plan::sift_is_agg_scan_excl_join_filter;
pub use crate::plan::pb::read::sift_agg_fetch_cost;
pub use crate::plan::pb::refuse::sift_agg_arms_noted;
pub use crate::plan::pb::rules_cte::sift_agg_const_keys_number;
pub use crate::plan::qual::exports::{
    sift_agg_contains_quals, sift_agg_json_doc_att, sift_agg_json_group, sift_agg_json_presence,
    sift_agg_json_qual, sift_agg_json_text_qual, sift_agg_json_type_clash,
    sift_agg_qual_like_exact, sift_agg_qual_private_strategy, sift_agg_rel_leaves,
    sift_agg_values_exact,
};
pub use crate::plan::s1::exports::{
    sift_agg_filter_fold, sift_agg_pgexpr_vars, sift_agg_strip_zero_interval, sift_vn_bind_agg,
    sift_vn_derive_of, sift_vn_filter_to_case, sift_vn_rewrite_aggs_opts,
    sift_vn_rewrite_target_opts, sift_vn_rewrite_tlist_opts,
};
pub use crate::plan::scope::plan_path::emit::{
    sift_agg_scope_detach_summary_paths, sift_agg_scope_out_has_summary_path,
    sift_agg_scope_reattach_summary_paths, sift_agg_scope_restore_skip_preagg,
};
pub use crate::plan::scope::route_plan::plan::sift_agg_scope_route_attach;
pub use crate::plan::spill::ht::sift_genkey_supported;
pub use crate::plan::star::plan::{
    sift_agg_compile_restore, sift_agg_group_key_resno, sift_agg_star_column,
    sift_agg_star_rows_paths,
};
pub use crate::plan::unnest::elements_quals::sift_agg_unnest_elem_qual;
pub use crate::plan::unnest::exists::inits::sift_agg_exists_adopt_inits;
pub use crate::plan::unnest::exists::plan::{
    sift_agg_unnest_exists_cost, sift_agg_unnest_exists_paths, sift_agg_unnest_exists_seed,
    sift_agg_unnest_test_qual, sift_agg_unnest_test_ri,
};
pub use crate::plan::unnest::plan::{
    sift_agg_quals_in_order, sift_agg_unnest_filter_as_case, sift_agg_unnest_ready,
};
pub use crate::plan::unnest::plan_cost::{
    sift_agg_unnest_floor_groups, sift_agg_unnest_native_wins, sift_agg_unnest_rows,
    sift_agg_unnest_upper_paths,
};

pub use crate::pg::p2u;

#[inline]
pub fn u2p<T>(u: u64) -> *mut T {
    u as usize as *mut T
}

pub use crate::plan::host::rewrite::node_get;
pub use crate::plan::host::rewrite::node_set::node_set;
pub use crate::plan::host::rewrite::throwing::pg_try;

pub use crate::plan::bridge::pg::*;
