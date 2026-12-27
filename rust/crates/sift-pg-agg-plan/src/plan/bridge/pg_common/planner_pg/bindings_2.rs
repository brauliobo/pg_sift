use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_pg_plan_sift_damage_other_data(
        p_0: *mut c_void,
        i_1: i64,
        u_0: u64,
        u_1: u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_keystore_need(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_scope_specs(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_scope_relation(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut *mut c_void,
        i_1: i64,
        i_2: *mut i64,
        i_3: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_keystore_ensure_all(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_table_close(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_list_free_deep(p_0: *mut c_void, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(super) fn sift_pg_plan_cte_plan_query(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_cte_prepare_cte_variant(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_5: *mut *mut c_void,
        u_0: *mut u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_cte_plan_dimension_alternative(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        p_7: *mut c_void,
        p_8: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_cte_plan_union_buckets_alternative(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_3: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_cte_plan_plain_in(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_6: *mut c_void,
        u_0: *mut u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_cte_plan_cte_alternative(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        p_6: *mut c_void,
        p_8: *mut c_void,
        p_9: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_cte_plan_lateral_share_alternative(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        p_6: *mut c_void,
        p_7: *mut c_void,
        p_9: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_cte_scan_memo_table(
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_cte_mark_join_origins(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_copy_object(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_prune_grouping_sets(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_normalize_or_membership(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_json_build_object_swap(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_cte_discover_scans(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_hash_destroy(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_drop_unused_laterals(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_plain_grouping_sets(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_cte_restore_join_origins(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_sift_plan_count(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_top_attno_of(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_spec_of_source(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        i_1: i64,
        i_2: i64,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_part_prune_start_share(
        p_0: *mut c_void,
        i_1: i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_agg_price(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_scope_plan_route_share(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_rows_source_scan_price(
        p_0: *mut c_void,
        u_0: *mut u64,
        u_1: *mut u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_text_cost(
        p_0: *mut c_void,
        u_0: *mut u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_strip_disable_cost(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_text_cost_21_8(
        p_0: *mut c_void,
        u_0: *mut u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_get_tle_by_resno(
        p_0: *mut c_void,
        i_1: i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_prepare_sort_support_from_ordering_op(
        u_0: u64,
        u_1: u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_make_node(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_expression_tree_walker(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_expression_tree_walker_23_1(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_query_tree_walker(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_contain_volatile_functions_23_3(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_check_stack_depth(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_datum_get_uint64(
        u_0: *mut u64,
        u_3: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_group_exprs_of(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_plan_table(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_compile_on(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_plan_shape(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_plan_index(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_source_open(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut *mut c_void,
        p_6: *mut *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_stage_target(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_lappend_23_13(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_lookup_paths(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_partition_paths(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_scan_paths(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_memory_context_alloc_zero(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_memory_context_switch_to_24_1(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_equal(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_may_union(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_fuse_gates_fit(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_arm_mask(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        i_1: i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_index_open(u_0: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_psprintf(
        p_0: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_deparse_expression(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_4: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_consume(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        i_1: i64,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_explain_property_text(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_explain_property_integer(
        p_0: *mut c_void,
        p_2: *mut c_void,
        i_1: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_explain_property_uinteger(
        p_0: *mut c_void,
        p_2: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_explain_heap_checks(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_index_close(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_scope_runtime_stable_expr(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: *mut i64,
        u_0: u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_scope_scalar_dim(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: *mut i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_scope_add_dim_filter(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i_1: i64,
        u_0: *mut u64,
        u_1: u64,
        u_2: u64,
        u_3: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_get_element_type_25_3(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        i_1: *mut i64,
        i_2: *mut i64,
        u_0: *mut u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_datum_is_equal(
        i_1: i64,
        u_0: *mut u64,
        u_1: u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
