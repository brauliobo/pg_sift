use super::F2AggLeafArgs;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
mod bindings_1;
use bindings_1::*;
mod bindings_2;
use bindings_2::*;
mod bindings_3;
use bindings_3::*;
sift_pg_base::pg_leaf_calls! {
    fn invoke(op, a: F2AggLeafArgs, err) match (op, a.w[0], a.s[0]);
        (1, 0, _) => sift_pg_f2agg_mem_allocset_create(p[0] out, p[1]),
        (1, 1, _) => sift_pg_f2agg_mem_allocset_exact_create(p[0] out, p[1]),
        (1, 2, _) => sift_pg_f2agg_alloc_set_context_create_internal(p[0] out, p[1]),
        (1, 3, _) => sift_pg_f2agg_cache_create_context(p[0] out, p[1]),
        (1, _, _) => sift_pg_f2agg_cache_create_context_in(p[0] out, p[1]),
        (3, 0, _) => sift_pg_f2agg_mem_init(p[0], p[1], p[2], s[0], s[1], s[2], b[0]),
        (3, 1, _) => sift_pg_f2agg_mem_end(p[0]),
        (3, 2, _) => sift_pg_f2agg_mem_would_exceed(p[0], u[0], b[0] out),
        (3, 3, _) => sift_pg_f2agg_mem_alloc(p[0] out, u[0]),
        (3, 4, _) => sift_pg_f2agg_mem_pressure(p[0], w[0] out, b[0]),
        (3, 5, _) => sift_pg_f2agg_mem_used(p[0], u[0] out),
        (3, 6, _) => sift_pg_f2agg_mem_budget_bytes(u[0] out, s[0], s[1], s[2]),
        (3, 7, _) => sift_pg_f2agg_mem_init_sub(p[0], p[1], p[2], u[0], b[0]),
        (3, 8, _) => sift_pg_f2agg_mem_init_3_8(p[0] out),
        (3, 9, _) => sift_pg_f2agg_mem_end_3_9(p[0]),
        (3, _, _) => sift_pg_f2agg_mem_init_sub_3_10(p[0], p[1], p[2], u[0], b[0]),
        (10, 0, _) => sift_pg_f2agg_list_length(p[0], s[0] out),
        (10, 1, _) => sift_pg_f2agg_list_nth(p[0] out, s[0]),
        (10, 2, _) => sift_pg_f2agg_list_nth_int(p[0], s[0] out),
        (10, 3, _) => sift_pg_f2agg_list_nth_oid(p[0], w[0] out, s[0]),
        (10, 4, _) => sift_pg_f2agg_list_free(p[0]),
        (10, 5, _) => sift_pg_f2agg_lappend(p[0] out, p[1]),
        (10, 6, _) => sift_pg_f2agg_lappend_oid(p[0] out, w[1]),
        (10, 7, _) => sift_pg_f2agg_lappend_int(p[0] out, s[0]),
        (10, 8, _) => sift_pg_f2agg_list_append_unique_ptr(p[0] out, p[1]),
        (10, 9, _) => sift_pg_f2agg_list_append_unique_oid(p[0] out, w[1]),
        (10, 10, _) => sift_pg_f2agg_list_concat_copy(p[0] out, p[1]),
        (10, 11, _) => sift_pg_f2agg_list_member(p[0], p[1], b[0] out),
        (10, 12, _) => sift_pg_f2agg_oid_is_valid(p[0] out, w[1]),
        (10, 13, _) => sift_pg_f2agg_list_make1(p[0] out, p[1], p[2], p[3], p[4], s[0]),
        (10, _, _) => sift_pg_f2agg_lappend_int_10_14(p[0] out, i[0], i[1], s[0], s[1], s[2], s[3]),
        (11, 0, _) => sift_pg_f2agg_bms_is_member(p[0], s[0], b[0] out),
        (11, 1, _) => sift_pg_f2agg_bms_free(p[0]),
        (11, 2, _) => sift_pg_f2agg_bms_copy(p[0] out),
        (11, 3, _) => sift_pg_f2agg_bms_del_member(p[0] out, s[0]),
        (11, 4, _) => sift_pg_f2agg_bms_equal(p[0], p[1], b[0] out),
        (11, 5, _) => sift_pg_f2agg_bms_next_member(p[0], s[0] out),
        (11, 6, _) => sift_pg_f2agg_bms_is_empty(p[0], b[0] out),
        (11, 7, _) => sift_pg_f2agg_bms_singleton_member(p[0], s[0] out),
        (11, 8, _) => sift_pg_f2agg_pull_varattnos(p[0] out, p[1], w[1]),
        (11, _, _) => sift_pg_f2agg_pull_var_clause(p[0] out),
        (12, 0, _) => sift_pg_f2agg_str_val(p[0] out),
        (12, 1, _) => sift_pg_f2agg_int_val(p[0], s[0] out),
        (12, 2, _) => sift_pg_f2agg_pstrdup(p[0] out),
        (12, 3, _) => sift_pg_f2agg_make_string(p[0] out, b[0]),
        (12, 4, _) => sift_pg_f2agg_copy_object(p[0] out),
        (12, 5, _) => sift_pg_f2agg_equal(p[0], p[1], b[0] out),
        (12, 6, _) => sift_pg_f2agg_pg_strcasecmp(p[0], p[1], s[0] out),
        (12, 7, _) => sift_pg_f2agg_make_bool_const(p[0] out, b[0], b[1]),
        (12, 8, _) => sift_pg_f2agg_make_null_const(p[0] out, w[1]),
        (12, 9, _) => sift_pg_f2agg_make_const(p[0] out, u[0], w[1], w[2], s[0], s[1], b[0], b[1]),
        (12, 10, _) => sift_pg_f2agg_make_func_expr(p[0] out, w[1], w[2]),
        (12, _, _) => sift_pg_f2agg_make_relabel_type(p[0] out, p[1]),
        (20, 0, _) => sift_pg_f2agg_table_open(p[0] out, w[1], s[0]),
        (20, 1, _) => sift_pg_f2agg_index_open(p[0] out, w[1], s[0]),
        (20, 2, _) => sift_pg_f2agg_relation_open(p[0] out, w[1], s[0]),
        (20, 3, _) => sift_pg_f2agg_try_relation_open(p[0] out, w[1], s[0]),
        (20, 4, _) => sift_pg_f2agg_try_index_open(p[0] out, w[1], s[0]),
        (20, 5, _) => sift_pg_f2agg_try_index_open_nowait(p[0] out, w[1], s[0], b[0] out),
        (20, 6, _) => sift_pg_f2agg_table_close(p[0], s[0]),
        (20, 7, _) => sift_pg_f2agg_index_close(p[0], s[0]),
        (20, 8, _) => sift_pg_f2agg_relation_close(p[0], s[0]),
        (20, _, _) => sift_pg_f2agg_try_index_open_nowait_20_9(p[0] out, w[1], s[0], b[0] out),
        (21, 0, _) => sift_pg_f2agg_relation_get_descr(p[0] out, p[1] out, p[2] out, p[3] out, u[0] out, w[0] out, w[1] out, w[2] out, w[3] out, w[4] out, w[5] out, s[0] out, s[1] out, s[2] out, b[0] out, b[1] out, b[2] out, b[3] out, b[4] out, f[0] out),
        (21, 1, _) => sift_pg_f2agg_catalog(p[0] out, p[1] out, p[2] out, b[0] out, b[1] out, b[2] out),
        (21, 2, _) => sift_pg_f2agg_relation_get_descr_21_2(p[0], s[0], s[1] out),
        (21, 3, _) => sift_pg_f2agg_rd_index(p[0], s[0], s[1] out),
        (21, 4, _) => sift_pg_f2agg_get_rel_name(p[0] out, w[1]),
        (21, 5, _) => sift_pg_f2agg_relid_relam(w[0] out, w[1]),
        (21, 6, _) => sift_pg_f2agg_oid_is_valid_21_6(p[0], p[1], w[0] out),
        (21, 7, _) => sift_pg_f2agg_get_atttype(w[0] out, w[1], s[0]),
        (21, 8, _) => sift_pg_f2agg_pgstat_count_index_scan(p[0]),
        (21, 9, _) => sift_pg_f2agg_tuple_desc_attr(p[0] out, w[0] out, s[0] out, s[1] out, b[0] out, b[1] out, b[2] out),
        (21, _, _) => sift_pg_f2agg_relation_get_index_list(p[0] out),
        (22, 0, _) => sift_pg_f2agg_f2_store_open(p[0] out, p[1] out, p[2] out, p[3] out, p[4] out, p[5] out, p[6] out, w[0] out, s[0] out, s[1] out, b[0] out, b[1] out, b[2] out),
        (22, 1, _) => sift_pg_f2agg_f2_rel_has_embedded_preagg(p[0], b[0] out),
        (22, 2, _) => sift_pg_f2agg_f2_store_attr_leaves(p[0], s[0] out),
        (22, _, _) => sift_pg_f2agg_f2_store_open_22_3(p[0] out),
        (23, 0, _) => sift_pg_f2agg_catalog_23_0(u[0] out, u[1] out, u[2] out, u[3] out, u[4] out, w[0] out, w[1] out, w[2] out, w[3] out, w[4] out, w[5] out, s[0] out, b[0] out, b[1] out, b[2] out, b[3] out, b[4] out, b[5] out),
        (23, _, _) => sift_pg_f2agg_catalog_23_1(w[0] out, b[0] out, b[1] out),
        (24, 0, _) => sift_pg_f2agg_leaf_a_phase_visit(s[0]),
        (24, 1, _) => sift_pg_f2agg_sift_el_add(u[0], s[0]),
        (24, 2, _) => sift_pg_f2agg_sift_testing(s[0]),
        (24, 3, _) => sift_pg_f2agg_stat_add(u[0], s[0]),
        (24, 4, _) => sift_pg_f2agg_lengthof(u[0], s[0]),
        (24, 5, _) => sift_pg_f2agg_sift_preagg_stat_add(u[0]),
        (24, 6, 0) => sift_pg_f2agg_phase_inputs(w[0] out),
        (24, 6, _) => sift_pg_f2agg_value(w[0] out),
        (24, _, 0) => sift_pg_f2agg_pg_pp_note_stat_impl(s[0]),
        (24, _, _) => sift_pg_f2agg_pg_pp_note_stat_impl_24_7(s[0]),
        (25, 0, _) => sift_pg_f2agg_check_for_interrupts(),
        (25, 1, _) => sift_pg_f2agg_float_overflow_error(),
        (25, 2, _) => sift_pg_f2agg_sift_fail_corrupt(p[0]),
        (25, 3, _) => sift_pg_f2agg_err_rethrow(p[0], p[1]),
        (25, 4, _) => sift_pg_f2agg_ereport(p[0]),
        (25, 5, _) => sift_pg_f2agg_ereport_25_5(),
        (25, _, _) => sift_pg_f2agg_sift_invariant(p[0]),
        (30, 0, _) => sift_pg_f2agg_get_base_type(w[0] out, w[1]),
        (30, 1, _) => sift_pg_f2agg_get_element_type(w[0] out, w[1]),
        (30, 2, _) => sift_pg_f2agg_get_array_type(w[0] out, w[1]),
        (30, 3, _) => sift_pg_f2agg_get_typlenbyval(w[1] out, s[0] out, s[1] out, b[0] out),
        (30, 4, _) => sift_pg_f2agg_get_typlenbyvalalign(w[1] out, s[0] out, s[1] out, b[0] out),
        (30, 5, _) => sift_pg_f2agg_lookup_type_cache(p[0] out, p[1] out, w[0] out, w[1] out, b[0] out),
        (30, 6, _) => sift_pg_f2agg_lookup_type_cache_30_6(p[0] out, w[0] out, w[1] out),
        (30, 7, _) => sift_pg_f2agg_default_btree_opfamily(w[0] out, w[1], b[0]),
        (30, 8, _) => sift_pg_f2agg_get_commutator(w[0] out, w[1]),
        (30, 9, _) => sift_pg_f2agg_get_opcode(w[0] out, w[1]),
        (30, 10, _) => sift_pg_f2agg_agg_qual_private_strategy(w[0] out, w[1], w[2], s[0] out, b[0], b[1], b[2]),
        (30, 11, _) => sift_pg_f2agg_agg_qual_private_strategy_30_11(w[0] out, w[1] out, w[2], s[0] out, b[0] out, b[1]),
        (30, 12, _) => sift_pg_f2agg_op_strategies(p[0] out, w[1]),
        (30, 13, _) => sift_pg_f2agg_oid_is_valid_30_13(p[0], p[1], w[0] out, w[1], s[0], s[1] out),
        (30, 14, _) => sift_pg_f2agg_get_opcode_30_14(p[0], w[0] out, w[1] out),
        (30, _, _) => sift_pg_f2agg_get_opcode_30_15(w[0] out, w[1]),
        (31, 0, _) => sift_pg_f2agg_datum_get_size(u[0] out, u[1] out, s[0], b[0]),
        (31, 1, _) => sift_pg_f2agg_datum_image_eq(u[0], u[1], s[0], b[0] out),
        (31, 2, _) => sift_pg_f2agg_cstring_to_text(p[0], u[0] out, s[0], b[0]),
        (31, 3, _) => sift_pg_f2agg_pg_detoast_datum_packed(p[0] out, u[0] out, w[0] out),
        (31, 4, _) => sift_pg_f2agg_agg_json_text_unambiguous(p[0] out, u[0] out, w[0] out, b[0] out, b[1] out),
        (31, 5, _) => sift_pg_f2agg_datum_get_interval_p(i[0] out, u[0] out, s[0] out, s[1] out, b[0] out),
        (31, 6, _) => sift_pg_f2agg_vardata_any(p[0] out, w[0] out),
        (31, 7, _) => sift_pg_f2agg_datum_get_jsonb_p(p[0] out, u[0] out, w[0] out),
        (31, _, _) => sift_pg_f2agg_vardata_any_31_8(p[0] out, w[0] out),
        (32, 0, _) => sift_pg_f2agg_datum_get_array_type_p(p[0] out, p[1] out, u[0], w[0] out, s[0] out),
        (32, 1, _) => sift_pg_f2agg_store_deconstruct_array(p[0] out, p[1] out, u[0], w[1], s[0] out),
        (32, 2, _) => sift_pg_f2agg_get_typlenbyvalalign_32_2(p[0], u[0] out, w[1], s[0]),
        (32, 3, _) => sift_pg_f2agg_array_get_nitems(u[0], s[0] out, b[0] out),
        (32, 4, _) => sift_pg_f2agg_array_create_iterator(p[0] out, u[0], w[1], s[0], s[1], b[0]),
        (32, 5, _) => sift_pg_f2agg_array_iterate(p[0], u[0] out, b[0] out, b[1] out),
        (32, _, _) => sift_pg_f2agg_store_deconstruct_array_32_6(p[0] out, p[1] out, u[0], w[1], s[0] out),
        (33, 0, _) => sift_pg_f2agg_datum_get_uint32(p[0], u[0], w[0] out, w[1]),
        (33, 1, _) => sift_pg_f2agg_datum_get_bool(p[0], u[0], u[1], w[1], b[0] out),
        (33, 2, _) => sift_pg_f2agg_datum_get_int32(p[0], u[0], u[1], w[1], s[0] out),
        (33, 3, _) => sift_pg_f2agg_cstring_to_text_with_len(p[0] out, u[0] out, w[1], w[2], s[0], b[0] out),
        (33, 4, 0) => sift_pg_f2agg_direct_function_call1(u[0] out, f[0]),
        (33, 4, 1) => sift_pg_f2agg_f4_datum(u[0] out, f[0]),
        (33, 4, 2) => sift_pg_f2agg_direct_function_call1_33_4(u[0] out, f[0]),
        (33, 4, 3) => sift_pg_f2agg_direct_function_call2(i[1], u[0] out, f[0]),
        (33, 4, 4) => sift_pg_f2agg_agg_scaled_numeric(i[0], u[0] out, s[1]),
        (33, 4, 5) => sift_pg_f2agg_agg_scaled_numeric_33_4(i[0], i[1], u[0] out, s[1]),
        (33, 4, 8) => sift_pg_f2agg_direct_function_call1_33_4_2(i[0], u[0] out),
        (33, 4, 9) => sift_pg_f2agg_direct_function_call1_33_4_3(i[0], i[1], u[0] out, s[1], s[2]),
        (33, 4, 10) => sift_pg_f2agg_direct_function_call1_33_4_4(i[0], i[1], u[0] out, s[1], s[2]),
        (33, 4, 11) => sift_pg_f2agg_direct_function_call2_33_4(i[0], i[1], u[0] out, s[1], s[2]),
        (33, 4, 12) => sift_pg_f2agg_direct_function_call2_33_4_2(i[0], i[1], u[0] out, s[1], s[2]),
        (33, 4, 13) => sift_pg_f2agg_direct_function_call1_33_4_5(u[0] out),
        (33, 4, _) => sift_pg_f2agg_direct_function_call2_33_4_3(i[0], i[1], u[0] out, s[1], s[2]),
        (33, 5, 0) => sift_pg_f2agg_date_to_tz(i[0] out, s[0] out),
        (33, 5, 1) => sift_pg_f2agg_date_to_ts(i[0] out, s[0] out),
        (33, 5, 2) => sift_pg_f2agg_ts_to_tz(i[0] out, s[0] out),
        (33, 5, 3) => sift_pg_f2agg_datum_get_date_adt(i[0] out, s[0] out),
        (33, 5, 5) => sift_pg_f2agg_zone_open(i[0] out, i[1] out, i[2] out, s[0] out),
        (33, 5, _) => sift_pg_f2agg_agg_shift_ts_safe(i[0] out, i[1], i[2] out, s[0] out, s[1], s[2]),
        (33, 6, _) => sift_pg_f2agg_calendar_unit_name(i[0], s[0], s[1], b[0] out),
        (33, 7, 1) => sift_pg_f2agg_datum_get_jsonb_p_33_7(p[0] out, w[0] out, b[0]),
        (33, 7, 2) => sift_pg_f2agg_numeric_int8(p[0], p[1], i[0] out, w[1], b[0] out),
        (33, 7, _) => sift_pg_f2agg_datum_get_bool_33_7(p[0], p[1], b[0] out),
        (33, _, _) => sift_pg_f2agg_datum_get_bool_33_8(p[0], p[1], b[0] out),
        (34, 0, _) => sift_pg_f2agg_collation_deterministic(w[1], b[0] out),
        (34, 1, _) => sift_pg_f2agg_collate_is_c(w[1], b[0] out),
        (34, 2, _) => sift_pg_f2agg_ctype_is_c(w[1], b[0] out),
        (34, 3, _) => sift_pg_f2agg_collation_ascii_lower(w[1], b[0] out),
        (34, 4, _) => sift_pg_f2agg_str_tolower(p[0], p[1], w[1], w[2], w[3], b[0] out),
        (34, _, _) => sift_pg_f2agg_text_bytes_equal(w[1], b[0] out),
        (40, 0, _) => sift_pg_f2agg_is_orclause(p[0] out, b[0] out),
        (40, 1, _) => sift_pg_f2agg_is_orclause_40_1(p[0] out, b[0] out),
        (40, 2, _) => sift_pg_f2agg_leaf_a_strip_relabel(p[0] out),
        (40, 3, _) => sift_pg_f2agg_expr_type(p[0], w[0] out),
        (40, _, _) => sift_pg_f2agg_is_orclause_40_4(p[0] out, b[0] out),
        (41, 0, _) => sift_pg_f2agg_predicate_implied_by(p[0], p[1], b[0] out),
        (41, 1, _) => sift_pg_f2agg_eval_const_expressions(p[0] out, b[0]),
        (41, 2, _) => sift_pg_f2agg_fix_opfuncids(p[0]),
        (41, 3, 0) => sift_pg_f2agg_equal_41_3(p[0], p[1], b[0] out),
        (41, 3, 1) => sift_pg_f2agg_agg_node_quiet(p[0], b[0] out),
        (41, 3, 2) => sift_pg_f2agg_agg_node_may_raise(p[0], b[0] out),
        (41, 3, 3) => sift_pg_f2agg_agg_node_has_exec_param(p[0], b[0] out),
        (41, 3, 4) => sift_pg_f2agg_agg_node_alone(p[0], b[0] out),
        (41, 3, 5) => sift_pg_f2agg_agg_cells_pgexpr_ok(p[0], b[0] out),
        (41, 3, 6) => sift_pg_f2agg_contain_subplans(p[0], b[0] out),
        (41, 3, 7) => sift_pg_f2agg_contain_volatile_functions(p[0], b[0] out),
        (41, 3, 8) => sift_pg_f2agg_agg_coll_det(w[1], b[0] out),
        (41, 3, _) => sift_pg_f2agg_contain_var_clause(p[0], b[0] out),
        (41, 4, _) => sift_pg_f2agg_agg_date_in_range(p[0], i[0], i[1], b[0] out),
        (41, 5, _) => sift_pg_f2agg_get_tle_by_resno(p[0] out, s[0], b[0]),
        (41, _, _) => sift_pg_f2agg_make_ands_implicit(p[0] out),
        (42, 0, _) => sift_pg_f2agg_search_sys_cache3(w[1], s[0], f[0] out),
        (42, _, _) => sift_pg_f2agg_tuple_desc_attr_42_1(p[0], p[1], s[0], b[0] out),
}
leaf_request!(AggJsonTextUnambiguous(oid0: u32, value0: u64, flag0: bool), sift_pg_f2agg_agg_json_text_unambiguous, out arg0: *mut c_void, out value0: u64, out oid0: u32, out flag0: bool, out flag1: bool);
leaf_request!(AggQualPrivateStrategy(oid0: u32, oid1: u32, oid2: u32, flag1: bool), sift_pg_f2agg_agg_qual_private_strategy, out oid0: u32, in oid1: u32, in oid2: u32, out index0: i32, in flag0: bool, in flag1: bool, in flag2: bool);
leaf_request!(AggQualPrivateStrategy3011(oid0: u32, oid1: u32, oid2: u32, flag1: bool), sift_pg_f2agg_agg_qual_private_strategy_30_11, out oid0: u32, out oid1: u32, in oid2: u32, out index0: i32, out flag0: bool, in flag1: bool);
leaf_request!(AllocSetContextCreateInternal(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2agg_alloc_set_context_create_internal, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(ArrayCreateIterator(oid1: u32, index0: i32, index1: i32, flag0: bool, value0: u64), sift_pg_f2agg_array_create_iterator, out arg0: *mut c_void, in value0: u64, in oid1: u32, in index0: i32, in index1: i32, in flag0: bool);
leaf_request!(ArrayGetNitems(value0: u64), sift_pg_f2agg_array_get_nitems, in value0: u64, out index0: i32, out flag0: bool);
leaf_request!(ArrayIterate(arg0: *mut c_void), sift_pg_f2agg_array_iterate, in arg0: *mut c_void, out value0: u64, out flag0: bool, out flag1: bool);
leaf_request!(BmsCopy(arg0: *mut c_void), sift_pg_f2agg_bms_copy, out arg0: *mut c_void);
leaf_request!(BmsDelMember(index0: i32, arg0: *mut c_void), sift_pg_f2agg_bms_del_member, out arg0: *mut c_void, in index0: i32);
leaf_request!(CacheCreateContext(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2agg_cache_create_context, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(CalendarUnitName(index0: i32, index1: i32, number0: i64), sift_pg_f2agg_calendar_unit_name, in number0: i64, in index0: i32, in index1: i32, out flag0: bool);
leaf_request!(Catalog(arg0: *mut c_void), sift_pg_f2agg_catalog, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out flag0: bool, out flag1: bool, out flag2: bool);
leaf_request!(Catalog231(oid0: u32), sift_pg_f2agg_catalog_23_1, out oid0: u32, out flag0: bool, out flag1: bool);
leaf_request!(CheckForInterrupts, sift_pg_f2agg_check_for_interrupts,);
leaf_request!(CstringToText(index0: i32, arg0: *mut c_void), sift_pg_f2agg_cstring_to_text, in arg0: *mut c_void, out value0: u64, in index0: i32, in flag0: bool);
leaf_request!(DatumGetInt32(oid1: u32, arg0: *mut c_void, value0: u64, value1: u64), sift_pg_f2agg_datum_get_int32, in arg0: *mut c_void, in value0: u64, in value1: u64, in oid1: u32, out index0: i32);
leaf_request!(DatumGetJsonbP(oid0: u32, value0: u64), sift_pg_f2agg_datum_get_jsonb_p, out arg0: *mut c_void, out value0: u64, out oid0: u32);
leaf_request!(DatumGetSize(value0: u64, flag0: bool, index0: i32), sift_pg_f2agg_datum_get_size, out value0: u64, out value1: u64, in index0: i32, in flag0: bool);
leaf_request!(DatumGetUint32(oid1: u32, arg0: *mut c_void, value0: u64), sift_pg_f2agg_datum_get_uint32, in arg0: *mut c_void, in value0: u64, out oid0: u32, in oid1: u32);
leaf_request!(DatumImageEq(index0: i32, value0: u64, value1: u64, flag0: bool), sift_pg_f2agg_datum_image_eq, in value0: u64, in value1: u64, in index0: i32, out flag0: bool);
leaf_request!(DefaultBtreeOpfamily(oid0: u32, oid1: u32, flag0: bool), sift_pg_f2agg_default_btree_opfamily, out oid0: u32, in oid1: u32, in flag0: bool);
leaf_request!(ErrRethrow(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2agg_err_rethrow, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(EvalConstExpressions(flag0: bool, arg0: *mut c_void), sift_pg_f2agg_eval_const_expressions, out arg0: *mut c_void, in flag0: bool);
leaf_request!(ExprType(oid0: u32, arg0: *mut c_void), sift_pg_f2agg_expr_type, in arg0: *mut c_void, out oid0: u32);
leaf_request!(F2StoreAttrLeaves(index0: i32, arg0: *mut c_void), sift_pg_f2agg_f2_store_attr_leaves, in arg0: *mut c_void, out index0: i32);
leaf_request!(F2StoreOpen(arg0: *mut c_void, flag0: bool), sift_pg_f2agg_f2_store_open, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, out arg6: *mut c_void, out oid0: u32, out index0: i32, out index1: i32, out flag0: bool, out flag1: bool, out flag2: bool);
leaf_request!(F2StoreOpen223(arg0: *mut c_void), sift_pg_f2agg_f2_store_open_22_3, out arg0: *mut c_void);
leaf_request!(FixOpfuncids(arg0: *mut c_void), sift_pg_f2agg_fix_opfuncids, in arg0: *mut c_void);
leaf_request!(FloatOverflowError, sift_pg_f2agg_float_overflow_error,);
leaf_request!(GetArrayType(oid0: u32, oid1: u32), sift_pg_f2agg_get_array_type, out oid0: u32, in oid1: u32);
leaf_request!(GetAtttype(oid0: u32, oid1: u32, index0: i32), sift_pg_f2agg_get_atttype, out oid0: u32, in oid1: u32, in index0: i32);
leaf_request!(GetBaseType(oid1: u32), sift_pg_f2agg_get_base_type, out oid0: u32, in oid1: u32);
leaf_request!(GetCommutator(oid0: u32, oid1: u32), sift_pg_f2agg_get_commutator, out oid0: u32, in oid1: u32);
leaf_request!(GetOpcode(oid0: u32, oid1: u32), sift_pg_f2agg_get_opcode, out oid0: u32, in oid1: u32);
leaf_request!(GetRelName, sift_pg_f2agg_get_rel_name, out arg0: *mut c_void, in oid1: u32);
leaf_request!(GetTleByResno(index0: i32, arg0: *mut c_void), sift_pg_f2agg_get_tle_by_resno, out arg0: *mut c_void, in index0: i32, in flag0: bool);
leaf_request!(GetTyplenbyval(oid1: u32), sift_pg_f2agg_get_typlenbyval, out oid1: u32, out index0: i32, out index1: i32, out flag0: bool);
leaf_request!(GetTyplenbyvalalign(oid1: u32), sift_pg_f2agg_get_typlenbyvalalign, out oid1: u32, out index0: i32, out index1: i32, out flag0: bool);
leaf_request!(IndexClose(index0: i32, arg0: *mut c_void), sift_pg_f2agg_index_close, in arg0: *mut c_void, in index0: i32);
leaf_request!(IntVal(arg0: *mut c_void), sift_pg_f2agg_int_val, in arg0: *mut c_void, out index0: i32);
leaf_request!(IsOrclause404(arg0: *mut c_void), sift_pg_f2agg_is_orclause_40_4, out arg0: *mut c_void, out flag0: bool);
leaf_request!(Lappend(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2agg_lappend, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(LappendInt(index0: i32, arg0: *mut c_void), sift_pg_f2agg_lappend_int, out arg0: *mut c_void, in index0: i32);
leaf_request!(LeafAStripRelabel(arg0: *mut c_void), sift_pg_f2agg_leaf_a_strip_relabel, out arg0: *mut c_void);
leaf_request!(ListConcatCopy(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2agg_list_concat_copy, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(ListMake1(index0: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2agg_list_make1, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in index0: i32);
leaf_request!(ListMember(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2agg_list_member, in arg0: *mut c_void, in arg1: *mut c_void, out flag0: bool);
leaf_request!(LookupTypeCache306(oid0: u32, oid1: u32), sift_pg_f2agg_lookup_type_cache_30_6, out arg0: *mut c_void, out oid0: u32, out oid1: u32);
leaf_request!(MakeAndsImplicit(arg0: *mut c_void), sift_pg_f2agg_make_ands_implicit, out arg0: *mut c_void);
leaf_request!(MakeBoolConst(flag0: bool), sift_pg_f2agg_make_bool_const, out arg0: *mut c_void, in flag0: bool, in flag1: bool);
leaf_request!(MakeConst(oid1: u32, oid2: u32, index0: i32, index1: i32, value0: u64, flag1: bool), sift_pg_f2agg_make_const, out arg0: *mut c_void, in value0: u64, in oid1: u32, in oid2: u32, in index0: i32, in index1: i32, in flag0: bool, in flag1: bool);
leaf_request!(MakeFuncExpr(oid1: u32, oid2: u32, arg0: *mut c_void), sift_pg_f2agg_make_func_expr, out arg0: *mut c_void, in oid1: u32, in oid2: u32);
leaf_request!(MakeNullConst(oid1: u32), sift_pg_f2agg_make_null_const, out arg0: *mut c_void, in oid1: u32);
leaf_request!(MakeRelabelType(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2agg_make_relabel_type, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(MakeString(flag0: bool, arg0: *mut c_void), sift_pg_f2agg_make_string, out arg0: *mut c_void, in flag0: bool);
leaf_request!(MemAlloc(arg0: *mut c_void, value0: u64), sift_pg_f2agg_mem_alloc, out arg0: *mut c_void, in value0: u64);
leaf_request!(MemAllocsetCreate(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2agg_mem_allocset_create, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(MemAllocsetExactCreate(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2agg_mem_allocset_exact_create, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(MemBudgetBytes(index0: i32, index1: i32, index2: i32), sift_pg_f2agg_mem_budget_bytes, out value0: u64, in index0: i32, in index1: i32, in index2: i32);
leaf_request!(MemInit(arg0: *mut c_void, arg1: *mut c_void, flag0: bool, index0: i32, index1: i32, index2: i32), sift_pg_f2agg_mem_init, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in index0: i32, in index1: i32, in index2: i32, in flag0: bool);
leaf_request!(MemInit38, sift_pg_f2agg_mem_init_3_8, out arg0: *mut c_void);
leaf_request!(MemInitSub(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value0: u64), sift_pg_f2agg_mem_init_sub, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in value0: u64, in flag0: bool);
leaf_request!(MemUsed(arg0: *mut c_void), sift_pg_f2agg_mem_used, in arg0: *mut c_void, out value0: u64);
leaf_request!(MemWouldExceed(arg0: *mut c_void, value0: u64), sift_pg_f2agg_mem_would_exceed, in arg0: *mut c_void, in value0: u64, out flag0: bool);
leaf_request!(OidIsValid(oid1: u32, arg0: *mut c_void), sift_pg_f2agg_oid_is_valid, out arg0: *mut c_void, in oid1: u32);
leaf_request!(OidIsValid216(oid0: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2agg_oid_is_valid_21_6, in arg0: *mut c_void, in arg1: *mut c_void, out oid0: u32);
leaf_request!(OidIsValid3013(oid0: u32, oid1: u32, index0: i32, arg0: *mut c_void), sift_pg_f2agg_oid_is_valid_30_13, in arg0: *mut c_void, in arg1: *mut c_void, out oid0: u32, in oid1: u32, in index0: i32, out index1: i32);
leaf_request!(PgDetoastDatumPacked(oid0: u32, value0: u64), sift_pg_f2agg_pg_detoast_datum_packed, out arg0: *mut c_void, out value0: u64, out oid0: u32);
leaf_request!(PredicateImpliedBy(flag0: bool, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2agg_predicate_implied_by, in arg0: *mut c_void, in arg1: *mut c_void, out flag0: bool);
leaf_request!(PullVarClause(arg0: *mut c_void), sift_pg_f2agg_pull_var_clause, out arg0: *mut c_void);
leaf_request!(PullVarattnos(oid1: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2agg_pull_varattnos, out arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32);
leaf_request!(RdIndex(index0: i32, arg0: *mut c_void), sift_pg_f2agg_rd_index, in arg0: *mut c_void, in index0: i32, out index1: i32);
leaf_request!(RelationClose(arg0: *mut c_void), sift_pg_f2agg_relation_close, in arg0: *mut c_void, in index0: i32);
leaf_request!(RelationGetDescr(arg0: *mut c_void), sift_pg_f2agg_relation_get_descr, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out value0: u64, out oid0: u32, out oid1: u32, out oid2: u32, out oid3: u32, out oid4: u32, out oid5: u32, out index0: i32, out index1: i32, out index2: i32, out flag0: bool, out flag1: bool, out flag2: bool, out flag3: bool, out flag4: bool, out cost0: f64);
leaf_request!(RelationGetDescr212(index0: i32, arg0: *mut c_void), sift_pg_f2agg_relation_get_descr_21_2, in arg0: *mut c_void, in index0: i32, out index1: i32);
leaf_request!(RelationOpen(oid1: u32, index0: i32), sift_pg_f2agg_relation_open, out arg0: *mut c_void, in oid1: u32, in index0: i32);
leaf_request!(SearchSysCache3(oid1: u32, index0: i32), sift_pg_f2agg_search_sys_cache3, in oid1: u32, in index0: i32, out cost0: f64);
leaf_request!(SiftInvariant, sift_pg_f2agg_sift_invariant, in arg0: *mut c_void);
leaf_request!(StatAdd(index0: i32, value0: u64), sift_pg_f2agg_stat_add, in value0: u64, in index0: i32);
leaf_request!(StoreDeconstructArray(oid1: u32, value0: u64), sift_pg_f2agg_store_deconstruct_array, out arg0: *mut c_void, out arg1: *mut c_void, in value0: u64, in oid1: u32, out index0: i32);
leaf_request!(StrVal(arg0: *mut c_void), sift_pg_f2agg_str_val, out arg0: *mut c_void);
leaf_request!(TableOpen(oid1: u32, index0: i32), sift_pg_f2agg_table_open, out arg0: *mut c_void, in oid1: u32, in index0: i32);
leaf_request!(TupleDescAttr(oid0: u32, index0: i32, arg0: *mut c_void), sift_pg_f2agg_tuple_desc_attr, out arg0: *mut c_void, out oid0: u32, out index0: i32, out index1: i32, out flag0: bool, out flag1: bool, out flag2: bool);
leaf_request!(AggDateInRange(arg0: *mut c_void, number0: i64, number1: i64), sift_pg_f2agg_agg_date_in_range, in arg0: *mut c_void, in number0: i64, in number1: i64, out flag0: bool);
leaf_request!(BmsEqual(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2agg_bms_equal, in arg0: *mut c_void, in arg1: *mut c_void, out flag0: bool);
leaf_request!(BmsNextMember(index0: i32, arg0: *mut c_void), sift_pg_f2agg_bms_next_member, in arg0: *mut c_void, out index0: i32);
leaf_request!(Catalog230, sift_pg_f2agg_catalog_23_0, out value0: u64, out value1: u64, out value2: u64, out value3: u64, out value4: u64, out oid0: u32, out oid1: u32, out oid2: u32, out oid3: u32, out oid4: u32, out oid5: u32, out index0: i32, out flag0: bool, out flag1: bool, out flag2: bool, out flag3: bool, out flag4: bool, out flag5: bool);
leaf_request!(F2RelHasEmbeddedPreagg(arg0: *mut c_void), sift_pg_f2agg_f2_rel_has_embedded_preagg, in arg0: *mut c_void, out flag0: bool);
leaf_request!(GetElementType(oid0: u32, oid1: u32), sift_pg_f2agg_get_element_type, out oid0: u32, in oid1: u32);
leaf_request!(GetOpcode3014(oid0: u32, arg0: *mut c_void), sift_pg_f2agg_get_opcode_30_14, in arg0: *mut c_void, out oid0: u32, out oid1: u32);
leaf_request!(IndexOpen(oid1: u32, index0: i32), sift_pg_f2agg_index_open, out arg0: *mut c_void, in oid1: u32, in index0: i32);
leaf_request!(LeafAPhaseVisit(index0: i32), sift_pg_f2agg_leaf_a_phase_visit, in index0: i32);
leaf_request!(Lengthof(index0: i32, value0: u64), sift_pg_f2agg_lengthof, in value0: u64, in index0: i32);
leaf_request!(ListNthOid(oid0: u32, index0: i32, arg0: *mut c_void), sift_pg_f2agg_list_nth_oid, in arg0: *mut c_void, out oid0: u32, in index0: i32);
leaf_request!(LookupTypeCache(oid0: u32, oid1: u32), sift_pg_f2agg_lookup_type_cache, out arg0: *mut c_void, out arg1: *mut c_void, out oid0: u32, out oid1: u32, out flag0: bool);
leaf_request!(MemEnd(arg0: *mut c_void), sift_pg_f2agg_mem_end, in arg0: *mut c_void);
leaf_request!(MemEnd39(arg0: *mut c_void), sift_pg_f2agg_mem_end_3_9, in arg0: *mut c_void);
leaf_request!(MemPressure(oid0: u32, arg0: *mut c_void, flag0: bool), sift_pg_f2agg_mem_pressure, in arg0: *mut c_void, out oid0: u32, in flag0: bool);
leaf_request!(SiftPreaggStatAdd(value0: u64), sift_pg_f2agg_sift_preagg_stat_add, in value0: u64);
leaf_request!(TableClose(arg0: *mut c_void), sift_pg_f2agg_table_close, in arg0: *mut c_void, in index0: i32);
