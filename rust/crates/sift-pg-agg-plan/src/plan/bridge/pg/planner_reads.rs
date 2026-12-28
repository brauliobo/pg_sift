use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use sift_pg_base::pg::externs;
use sift_pg_base::pg::mcxt;
unsafe extern "C" {
    fn sift_pg_plan_read_arg(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_clause(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_str_val(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_es_query_cxt(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_func_expr(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_f64_u64(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_f64_u64_1_7(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_bms_membership(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_linitial(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_spec(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_planner_rt_fetch(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_col_def_arrlen_head(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_keymap_type(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_maxalign() -> u64;
    fn sift_pg_plan_read_offsetof() -> u64;
    fn sift_pg_plan_read_datum_get_bool(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_funcid(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_opno(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_varno(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_paramtype(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_arg_2_5(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_boolop(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_aggdistinct(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_args(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_sub_link_type(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_maxalign_3_0(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_pg_atomic_compare_exchange_u32(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_pg_write_barrier(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_pg_atomic_read_u32(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_pg_write_barrier_3_4(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_pg_read_barrier(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_maxalign_3_6(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_pg_atomic_fetch_add_u32(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_pg_atomic_read_u64(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_pg_atomic_fetch_add_u32_3_9(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_stat_add(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_row_marks(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_lateral(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_expr(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_parse(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_f64_u64_4_4(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_max(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_tle_sort_group_ref(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_bms_u64(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_pg_path_disabled_nodes(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_f64_u64_5_0(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_lefttree(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_righttree(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_subplan(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_plan_tree(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_plan_tree_5_5(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_group_clause(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_plan_disabled(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_list_nth_cell(p0: *const c_void, p1: *const c_void, i0: i64) -> u64;
    fn sift_pg_plan_read_f64_u64_6_0(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_min(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_batch_ok(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_agg_two_input_states(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_table(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_scope_spec(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_agg_part_prune_at_start(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_heap_vet_rows(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_agg_key_bin(p0: *const c_void, p1: *const c_void, i0: i64) -> u64;
    fn sift_pg_plan_read_agg_spec_part_oid(p0: *const c_void, p1: *const c_void, i0: i64) -> u64;
    pub(crate) fn sift_pg_plan_read_spec_part_info(spec: *const c_void, k: i32) -> u64;
    fn sift_pg_plan_read_foreach_ptr(p0: *const c_void, p1: *const c_void, i0: i64) -> u64;
}
pub(crate) fn current_context() -> u64 {
    unsafe { u64_p(mcxt::mcxt_current()) }
}
pub(crate) fn relabel_arg(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_arg(p0.cast()) }
}
pub(crate) fn arm_has_marker(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_spec(p0.cast()) }
}
pub(crate) fn rte_inherits(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_planner_rt_fetch(p0.cast(), p1.cast()) }
}
pub(crate) fn column_has_array_length(
    p0: *const sift_abi::PgNode,
    p1: *const sift_abi::PgNode,
) -> u64 {
    unsafe { sift_pg_plan_read_col_def_arrlen_head(p0.cast(), p1.cast()) }
}
pub(crate) fn column_is_keymap_type(
    p0: *const sift_abi::PgNode,
    p1: *const sift_abi::PgNode,
) -> u64 {
    unsafe { sift_pg_plan_read_keymap_type(p0.cast(), p1.cast()) }
}
pub(crate) fn join_dsm_bytes() -> u64 {
    unsafe { sift_pg_plan_read_maxalign() }
}
pub(crate) fn fuse_cohort_arms_offset() -> u64 {
    unsafe { sift_pg_plan_read_offsetof() }
}
pub(crate) fn restrict_clause(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_clause(p0.cast()) }
}
pub(crate) fn string_value(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_str_val(p0.cast()) }
}
pub(crate) fn estate_query_context(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_es_query_cxt(p0.cast()) }
}
pub(crate) fn expression_kind(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_func_expr(p0.cast()) }
}
pub(crate) fn relation_tuples_or_operator_cost(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_f64_u64(p0.cast()) }
}
pub(crate) fn page_cost_or_alignment(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_f64_u64_1_7(p0.cast()) }
}
pub(crate) fn has_many_members(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_bms_membership(p0.cast()) }
}
pub(crate) fn starts_with_const(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_linitial(p0.cast()) }
}
pub(crate) fn const_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_datum_get_bool(p0.cast(), p1.cast()) }
}
pub(crate) fn func_expr_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_funcid(p0.cast(), p1.cast()) }
}
pub(crate) fn op_expr_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_opno(p0.cast(), p1.cast()) }
}
pub(crate) fn var_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_varno(p0.cast(), p1.cast()) }
}
pub(crate) fn param_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_paramtype(p0.cast(), p1.cast()) }
}
pub(crate) fn null_test_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_arg_2_5(p0.cast(), p1.cast()) }
}
pub(crate) fn bool_expr_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_boolop(p0.cast(), p1.cast()) }
}
pub(crate) fn aggref_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_aggdistinct(p0.cast(), p1.cast()) }
}
pub(crate) fn array_op_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_args(p0.cast(), p1.cast()) }
}
pub(crate) fn sublink_is_any_or_exists(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_sub_link_type(p0.cast()) }
}
pub(crate) fn join_dsm_init(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_maxalign_3_0(p0.cast(), p1.cast()) }
}
pub(crate) fn join_dsm_claim_build(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_pg_atomic_compare_exchange_u32(p0.cast()) }
}
pub(crate) fn in_parallel_worker() -> u64 {
    unsafe { u64::from(externs::sift_pg_is_parallel_worker()) }
}
pub(crate) fn add_statistic(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_stat_add(p0.cast(), p1.cast()) }
}
pub(crate) fn join_dsm_set_error(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_pg_write_barrier(p0.cast(), p1.cast()) }
}
pub(crate) fn join_dsm_has_error(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_pg_atomic_read_u32(p0.cast()) }
}
pub(crate) fn join_dsm_publish(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_pg_write_barrier_3_4(p0.cast(), p1.cast()) }
}
pub(crate) fn join_dsm_is_shared(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_pg_read_barrier(p0.cast()) }
}
pub(crate) fn join_dsm_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_maxalign_3_6(p0.cast(), p1.cast()) }
}
pub(crate) fn join_dsm_add_stats(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_pg_atomic_fetch_add_u32(p0.cast(), p1.cast()) }
}
pub(crate) fn join_dsm_read_stats(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_pg_atomic_read_u64(p0.cast(), p1.cast()) }
}
pub(crate) fn join_dsm_add_worker(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_pg_atomic_fetch_add_u32_3_9(p0.cast()) }
}
pub(crate) fn query_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_row_marks(p0.cast(), p1.cast()) }
}
pub(crate) fn range_table_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_lateral(p0.cast(), p1.cast()) }
}
pub(crate) fn target_entry_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_expr(p0.cast(), p1.cast()) }
}
pub(crate) fn planner_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_parse(p0.cast(), p1.cast()) }
}
pub(crate) fn relation_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_f64_u64_4_4(p0.cast(), p1.cast()) }
}
pub(crate) fn cte_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_max(p0.cast(), p1.cast()) }
}
pub(crate) fn sort_group_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_tle_sort_group_ref(p0.cast(), p1.cast()) }
}
pub(crate) fn restrict_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_bms_u64(p0.cast(), p1.cast()) }
}
pub(crate) fn path_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_pg_path_disabled_nodes(p0.cast(), p1.cast()) }
}
pub(crate) fn set_list_item(
    p0: *const sift_abi::PgNode,
    p1: *const sift_abi::PgNode,
    i0: i64,
) -> u64 {
    unsafe { sift_pg_plan_read_list_nth_cell(p0.cast(), p1.cast(), i0) }
}
pub(crate) fn plan_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_f64_u64_5_0(p0.cast(), p1.cast()) }
}
pub(crate) fn set_left_plan(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_lefttree(p0.cast(), p1.cast()) }
}
pub(crate) fn set_right_plan(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_righttree(p0.cast(), p1.cast()) }
}
pub(crate) fn set_subquery_plan(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_subplan(p0.cast(), p1.cast()) }
}
pub(crate) fn planned_statement_fields(
    p0: *const sift_abi::PgNode,
    p1: *const sift_abi::PgNode,
) -> u64 {
    unsafe { sift_pg_plan_read_plan_tree(p0.cast(), p1.cast()) }
}
pub(crate) fn set_plan_tree(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_plan_tree_5_5(p0.cast(), p1.cast()) }
}
pub(crate) fn group_by_distinct(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_group_clause(p0.cast(), p1.cast()) }
}
pub(crate) fn plan_disabled_cost(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_plan_disabled(p0.cast(), p1.cast()) }
}
pub(crate) fn bin_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode, i0: i64) -> u64 {
    unsafe { sift_pg_plan_read_agg_key_bin(p0.cast(), p1.cast(), i0) }
}
pub(crate) fn agg_plan_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_f64_u64_6_0(p0.cast(), p1.cast()) }
}
pub(crate) fn agg_plan_seed_fields(
    p0: *const sift_abi::PgNode,
    p1: *const sift_abi::PgNode,
) -> u64 {
    unsafe { sift_pg_plan_read_min(p0.cast(), p1.cast()) }
}
pub(crate) fn allow_batches(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_batch_ok(p0.cast()) }
}
pub(crate) fn two_input_states(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_agg_two_input_states(p0.cast(), p1.cast()) }
}
pub(crate) fn bind_relation_leaves(
    p0: *const sift_abi::PgNode,
    p1: *const sift_abi::PgNode,
) -> u64 {
    unsafe { sift_pg_plan_read_table(p0.cast(), p1.cast()) }
}
pub(crate) fn scope_show_fields(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_scope_spec(p0.cast(), p1.cast()) }
}
pub(crate) fn prunes_partitions_at_start(p0: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_agg_part_prune_at_start(p0.cast()) }
}
pub(crate) fn heap_vet_stats(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_heap_vet_rows(p0.cast(), p1.cast()) }
}
pub(crate) fn spec_part_source(
    p0: *const sift_abi::PgNode,
    p1: *const sift_abi::PgNode,
    i0: i64,
) -> u64 {
    unsafe { sift_pg_plan_read_agg_spec_part_oid(p0.cast(), p1.cast(), i0) }
}
pub(crate) fn index_key_at(
    p0: *const sift_abi::PgNode,
    p1: *const sift_abi::PgNode,
    i0: i64,
) -> u64 {
    unsafe { sift_pg_plan_read_foreach_ptr(p0.cast(), p1.cast(), i0) }
}
