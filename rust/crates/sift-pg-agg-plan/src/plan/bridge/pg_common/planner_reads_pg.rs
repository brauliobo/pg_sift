use core::ffi::c_void;
unsafe extern "C" {
    fn sift_pg_plan_read_uintptr_t() -> u64;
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
    fn sift_pg_plan_read_sizeof() -> u64;
    fn sift_pg_plan_read_offsetof() -> u64;
    fn sift_pg_plan_read_sizeof_1_17() -> u64;
    fn sift_pg_plan_read_sizeof_1_18() -> u64;
    fn sift_pg_plan_read_sizeof_1_19() -> u64;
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
    fn sift_pg_plan_read_is_parallel_worker() -> u64;
    fn sift_pg_plan_read_stat_add(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_is_parallel_worker_3_12() -> u64;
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
    fn sift_pg_plan_read_spec_6_5(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_spec_6_6(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_spec_6_7(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_agg_part_prune_at_start(p0: *const c_void) -> u64;
    fn sift_pg_plan_read_heap_vet_rows(p0: *const c_void, p1: *const c_void) -> u64;
    fn sift_pg_plan_read_agg_key_bin(p0: *const c_void, p1: *const c_void, i0: i64) -> u64;
    fn sift_pg_plan_read_agg_spec_part_oid(p0: *const c_void, p1: *const c_void, i0: i64) -> u64;
    fn sift_pg_plan_read_agg_spec_part_oid_7_1000(p0: *const c_void, i0: i64) -> u64;
    fn sift_pg_plan_read_foreach_ptr(p0: *const c_void, p1: *const c_void, i0: i64) -> u64;
}
#[inline]
pub(super) unsafe fn invoke(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    // SAFETY: each host call borrows only the indicated fields for its duration.
    unsafe {
        match op {
            1 => match i0 {
                0 => sift_pg_plan_read_uintptr_t(),
                1 => sift_pg_plan_read_arg(p0),
                2 => sift_pg_plan_read_clause(p0),
                3 => sift_pg_plan_read_str_val(p0),
                4 => sift_pg_plan_read_es_query_cxt(p0),
                5 => sift_pg_plan_read_func_expr(p0),
                6 => sift_pg_plan_read_f64_u64(p0),
                7 => sift_pg_plan_read_f64_u64_1_7(p0),
                8 => sift_pg_plan_read_bms_membership(p0),
                9 => sift_pg_plan_read_linitial(p0),
                10 => sift_pg_plan_read_spec(p0),
                11 => sift_pg_plan_read_planner_rt_fetch(p0, p1),
                12 => sift_pg_plan_read_col_def_arrlen_head(p0, p1),
                13 => sift_pg_plan_read_keymap_type(p0, p1),
                14 => sift_pg_plan_read_maxalign(),
                15 => sift_pg_plan_read_sizeof(),
                16 => sift_pg_plan_read_offsetof(),
                17 => sift_pg_plan_read_sizeof_1_17(),
                18 => sift_pg_plan_read_sizeof_1_18(),
                _ => sift_pg_plan_read_sizeof_1_19(),
            },
            2 => match i0 {
                0 => sift_pg_plan_read_datum_get_bool(p0, p1),
                1 => sift_pg_plan_read_funcid(p0, p1),
                2 => sift_pg_plan_read_opno(p0, p1),
                3 => sift_pg_plan_read_varno(p0, p1),
                4 => sift_pg_plan_read_paramtype(p0, p1),
                5 => sift_pg_plan_read_arg_2_5(p0, p1),
                6 => sift_pg_plan_read_boolop(p0, p1),
                7 => sift_pg_plan_read_aggdistinct(p0, p1),
                8 => sift_pg_plan_read_args(p0, p1),
                _ => sift_pg_plan_read_sub_link_type(p0),
            },
            3 => match i0 {
                0 => sift_pg_plan_read_maxalign_3_0(p0, p1),
                1 => sift_pg_plan_read_pg_atomic_compare_exchange_u32(p0),
                2 => sift_pg_plan_read_pg_write_barrier(p0, p1),
                3 => sift_pg_plan_read_pg_atomic_read_u32(p0),
                4 => sift_pg_plan_read_pg_write_barrier_3_4(p0, p1),
                5 => sift_pg_plan_read_pg_read_barrier(p0),
                6 => sift_pg_plan_read_maxalign_3_6(p0, p1),
                7 => sift_pg_plan_read_pg_atomic_fetch_add_u32(p0, p1),
                8 => sift_pg_plan_read_pg_atomic_read_u64(p0, p1),
                9 => sift_pg_plan_read_pg_atomic_fetch_add_u32_3_9(p0),
                10 => sift_pg_plan_read_is_parallel_worker(),
                11 => sift_pg_plan_read_stat_add(p0, p1),
                _ => sift_pg_plan_read_is_parallel_worker_3_12(),
            },
            4 => match i0 {
                0 => sift_pg_plan_read_row_marks(p0, p1),
                1 => sift_pg_plan_read_lateral(p0, p1),
                2 => sift_pg_plan_read_expr(p0, p1),
                3 => sift_pg_plan_read_parse(p0, p1),
                4 => sift_pg_plan_read_f64_u64_4_4(p0, p1),
                5 => sift_pg_plan_read_max(p0, p1),
                6 => sift_pg_plan_read_tle_sort_group_ref(p0, p1),
                7 => sift_pg_plan_read_bms_u64(p0, p1),
                _ => sift_pg_plan_read_pg_path_disabled_nodes(p0, p1),
            },
            5 => match i0 {
                0 => sift_pg_plan_read_f64_u64_5_0(p0, p1),
                1 => sift_pg_plan_read_lefttree(p0, p1),
                2 => sift_pg_plan_read_righttree(p0, p1),
                3 => sift_pg_plan_read_subplan(p0, p1),
                4 => sift_pg_plan_read_plan_tree(p0, p1),
                5 => sift_pg_plan_read_plan_tree_5_5(p0, p1),
                6 => sift_pg_plan_read_group_clause(p0, p1),
                7 => sift_pg_plan_read_plan_disabled(p0, p1),
                _ => sift_pg_plan_read_list_nth_cell(p0, p1, i0),
            },
            6 => match i0 {
                0 => sift_pg_plan_read_f64_u64_6_0(p0, p1),
                1 => sift_pg_plan_read_min(p0, p1),
                2 => sift_pg_plan_read_batch_ok(p0),
                3 => sift_pg_plan_read_agg_two_input_states(p0, p1),
                4 => sift_pg_plan_read_table(p0, p1),
                5 => sift_pg_plan_read_spec_6_5(p0, p1),
                6 => sift_pg_plan_read_spec_6_6(p0, p1),
                7 => sift_pg_plan_read_spec_6_7(p0, p1),
                8 => sift_pg_plan_read_agg_part_prune_at_start(p0),
                9 => sift_pg_plan_read_heap_vet_rows(p0, p1),
                _ => sift_pg_plan_read_agg_key_bin(p0, p1, i0),
            },
            7 => {
                if i0 >= 1000 {
                    sift_pg_plan_read_agg_spec_part_oid_7_1000(p0, i0)
                } else {
                    sift_pg_plan_read_agg_spec_part_oid(p0, p1, i0)
                }
            }
            8 => sift_pg_plan_read_foreach_ptr(p0, p1, i0),
            _ => 0,
        }
    }
}
