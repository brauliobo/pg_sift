use crate::storage::leaf::F2AggLeafArgs;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_leaf_calls! {
    slots p: *mut c_void = [p_0, p_1, p_2, p_3, p_4, p_5, p_6, _p_7, _p_8, _p_9];
    slots u: u64 = [u_0, u_1, u_2, u_3, u_4, _u_5, _u_6, _u_7];
    slots i: i64 = [i_0, i_1, i_2, _i_3];
    slots w: u32 = [w_0, w_1, w_2, w_3, w_4, w_5];
    slots s: i32 = [s_0, s_1, s_2, s_3];
    slots f: f64 = [f_0, _f_1, _f_2, _f_3];
    slots b: bool = [b_0, b_1, b_2, b_3, b_4, b_5];
    fn invoke(op, a: F2AggLeafArgs, err) match (op, a.w[0], a.s[0]);
        (1, 0, _) => sift_pg_f2agg_mem_allocset_create(p_0 out, p_1),
        (1, 1, _) => sift_pg_f2agg_mem_allocset_exact_create(p_0 out, p_1),
        (1, 2, _) => sift_pg_f2agg_alloc_set_context_create_internal(p_0 out, p_1),
        (1, 3, _) => sift_pg_f2agg_cache_create_context(p_0 out, p_1),
        (1, _, _) => sift_pg_f2agg_cache_create_context_in(p_0 out, p_1),
        (3, 0, _) => sift_pg_f2agg_mem_init(p_0, p_1, p_2, s_0, s_1, s_2, b_0),
        (3, 1, _) => sift_pg_f2agg_mem_end(p_0),
        (3, 2, _) => sift_pg_f2agg_mem_would_exceed(p_0, u_0, b_0 out),
        (3, 3, _) => sift_pg_f2agg_mem_alloc(p_0 out, u_0),
        (3, 4, _) => sift_pg_f2agg_mem_pressure(p_0, w_0 out, b_0),
        (3, 5, _) => sift_pg_f2agg_mem_used(p_0, u_0 out),
        (3, 6, _) => sift_pg_f2agg_mem_budget_bytes(u_0 out, s_0, s_1, s_2),
        (3, 7, _) => sift_pg_f2agg_mem_init_sub(p_0, p_1, p_2, u_0, b_0),
        (3, 8, _) => sift_pg_f2agg_mem_init_3_8(p_0 out),
        (3, 9, _) => sift_pg_f2agg_mem_end_3_9(p_0),
        (3, _, _) => sift_pg_f2agg_mem_init_sub_3_10(p_0, p_1, p_2, u_0, b_0),
        (10, 0, _) => sift_pg_f2agg_list_length(p_0, s_0 out),
        (10, 1, _) => sift_pg_f2agg_list_nth(p_0 out, s_0),
        (10, 2, _) => sift_pg_f2agg_list_nth_int(p_0, s_0 out),
        (10, 3, _) => sift_pg_f2agg_list_nth_oid(p_0, w_0 out, s_0),
        (10, 4, _) => sift_pg_f2agg_list_free(p_0),
        (10, 5, _) => sift_pg_f2agg_lappend(p_0 out, p_1),
        (10, 6, _) => sift_pg_f2agg_lappend_oid(p_0 out, w_1),
        (10, 7, _) => sift_pg_f2agg_lappend_int(p_0 out, s_0),
        (10, 8, _) => sift_pg_f2agg_list_append_unique_ptr(p_0 out, p_1),
        (10, 9, _) => sift_pg_f2agg_list_append_unique_oid(p_0 out, w_1),
        (10, 10, _) => sift_pg_f2agg_list_concat_copy(p_0 out, p_1),
        (10, 11, _) => sift_pg_f2agg_list_member(p_0, p_1, b_0 out),
        (10, 12, _) => sift_pg_f2agg_oid_is_valid(p_0 out, w_1),
        (10, 13, _) => sift_pg_f2agg_list_make1(p_0 out, p_1, p_2, p_3, p_4, s_0),
        (10, _, _) => sift_pg_f2agg_lappend_int_10_14(p_0 out, i_0, i_1, s_0, s_1, s_2, s_3),
        (11, 0, _) => sift_pg_f2agg_bms_is_member(p_0, s_0, b_0 out),
        (11, 1, _) => sift_pg_f2agg_bms_free(p_0),
        (11, 2, _) => sift_pg_f2agg_bms_copy(p_0 out),
        (11, 3, _) => sift_pg_f2agg_bms_del_member(p_0 out, s_0),
        (11, 4, _) => sift_pg_f2agg_bms_equal(p_0, p_1, b_0 out),
        (11, 5, _) => sift_pg_f2agg_bms_next_member(p_0, s_0 out),
        (11, 6, _) => sift_pg_f2agg_bms_is_empty(p_0, b_0 out),
        (11, 7, _) => sift_pg_f2agg_bms_singleton_member(p_0, s_0 out),
        (11, 8, _) => sift_pg_f2agg_pull_varattnos(p_0 out, p_1, w_1),
        (11, _, _) => sift_pg_f2agg_pull_var_clause(p_0 out),
        (12, 0, _) => sift_pg_f2agg_str_val(p_0 out),
        (12, 1, _) => sift_pg_f2agg_int_val(p_0, s_0 out),
        (12, 2, _) => sift_pg_f2agg_pstrdup(p_0 out),
        (12, 3, _) => sift_pg_f2agg_make_string(p_0 out, b_0),
        (12, 4, _) => sift_pg_f2agg_copy_object(p_0 out),
        (12, 5, _) => sift_pg_f2agg_equal(p_0, p_1, b_0 out),
        (12, 6, _) => sift_pg_f2agg_pg_strcasecmp(p_0, p_1, s_0 out),
        (12, 7, _) => sift_pg_f2agg_make_bool_const(p_0 out, b_0, b_1),
        (12, 8, _) => sift_pg_f2agg_make_null_const(p_0 out, w_1),
        (12, 9, _) => sift_pg_f2agg_make_const(p_0 out, u_0, w_1, w_2, s_0, s_1, b_0, b_1),
        (12, 10, _) => sift_pg_f2agg_make_func_expr(p_0 out, w_1, w_2),
        (12, _, _) => sift_pg_f2agg_make_relabel_type(p_0 out, p_1),
        (20, 0, _) => sift_pg_f2agg_table_open(p_0 out, w_1, s_0),
        (20, 1, _) => sift_pg_f2agg_index_open(p_0 out, w_1, s_0),
        (20, 2, _) => sift_pg_f2agg_relation_open(p_0 out, w_1, s_0),
        (20, 3, _) => sift_pg_f2agg_try_relation_open(p_0 out, w_1, s_0),
        (20, 4, _) => sift_pg_f2agg_try_index_open(p_0 out, w_1, s_0),
        (20, 5, _) => sift_pg_f2agg_try_index_open_nowait(p_0 out, w_1, s_0, b_0 out),
        (20, 6, _) => sift_pg_f2agg_table_close(p_0, s_0),
        (20, 7, _) => sift_pg_f2agg_index_close(p_0, s_0),
        (20, 8, _) => sift_pg_f2agg_relation_close(p_0, s_0),
        (20, _, _) => sift_pg_f2agg_try_index_open_nowait_20_9(p_0 out, w_1, s_0, b_0 out),
        (21, 0, _) => sift_pg_f2agg_relation_get_descr(p_0 out, p_1 out, p_2 out, p_3 out, u_0 out, w_0 out, w_1 out, w_2 out, w_3 out, w_4 out, w_5 out, s_0 out, s_1 out, s_2 out, b_0 out, b_1 out, b_2 out, b_3 out, b_4 out, f_0 out),
        (21, 1, _) => sift_pg_f2agg_catalog(p_0 out, p_1 out, p_2 out, b_0 out, b_1 out, b_2 out),
        (21, 2, _) => sift_pg_f2agg_relation_get_descr_21_2(p_0, s_0, s_1 out),
        (21, 3, _) => sift_pg_f2agg_rd_index(p_0, s_0, s_1 out),
        (21, 4, _) => sift_pg_f2agg_get_rel_name(p_0 out, w_1),
        (21, 5, _) => sift_pg_f2agg_relid_relam(w_0 out, w_1),
        (21, 6, _) => sift_pg_f2agg_oid_is_valid_21_6(p_0, p_1, w_0 out),
        (21, 7, _) => sift_pg_f2agg_get_atttype(w_0 out, w_1, s_0),
        (21, 8, _) => sift_pg_f2agg_pgstat_count_index_scan(p_0),
        (21, 9, _) => sift_pg_f2agg_tuple_desc_attr(p_0 out, w_0 out, s_0 out, s_1 out, b_0 out, b_1 out, b_2 out),
        (21, _, _) => sift_pg_f2agg_relation_get_index_list(p_0 out),
        (22, 0, _) => sift_pg_f2agg_f2_store_open(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, p_6 out, w_0 out, s_0 out, s_1 out, b_0 out, b_1 out, b_2 out),
        (22, 1, _) => sift_pg_f2agg_f2_rel_has_embedded_preagg(p_0, b_0 out),
        (22, 2, _) => sift_pg_f2agg_f2_store_attr_leaves(p_0, s_0 out),
        (22, _, _) => sift_pg_f2agg_f2_store_open_22_3(p_0 out),
        (23, 0, _) => sift_pg_f2agg_catalog_23_0(u_0 out, u_1 out, u_2 out, u_3 out, u_4 out, w_0 out, w_1 out, w_2 out, w_3 out, w_4 out, w_5 out, s_0 out, b_0 out, b_1 out, b_2 out, b_3 out, b_4 out, b_5 out),
        (23, _, _) => sift_pg_f2agg_catalog_23_1(w_0 out, b_0 out, b_1 out),
        (24, 0, _) => sift_pg_f2agg_leaf_a_phase_visit(s_0),
        (24, 1, _) => sift_pg_f2agg_sift_el_add(u_0, s_0),
        (24, 2, _) => sift_pg_f2agg_sift_testing(s_0),
        (24, 3, _) => sift_pg_f2agg_stat_add(u_0, s_0),
        (24, 4, _) => sift_pg_f2agg_lengthof(u_0, s_0),
        (24, 5, _) => sift_pg_f2agg_sift_preagg_stat_add(u_0),
        (24, 6, 0) => sift_pg_f2agg_phase_inputs(w_0 out),
        (24, 6, _) => sift_pg_f2agg_value(w_0 out),
        (24, _, 0) => sift_pg_f2agg_pg_pp_note_stat_impl(s_0),
        (24, _, _) => sift_pg_f2agg_pg_pp_note_stat_impl_24_7(s_0),
        (25, 0, _) => sift_pg_f2agg_check_for_interrupts(),
        (25, 1, _) => sift_pg_f2agg_float_overflow_error(),
        (25, 2, _) => sift_pg_f2agg_sift_fail_corrupt(p_0),
        (25, 3, _) => sift_pg_f2agg_err_rethrow(p_0, p_1),
        (25, 4, _) => sift_pg_f2agg_ereport(p_0),
        (25, 5, _) => sift_pg_f2agg_ereport_25_5(),
        (25, _, _) => sift_pg_f2agg_sift_invariant(p_0),
        (30, 0, _) => sift_pg_f2agg_get_base_type(w_0 out, w_1),
        (30, 1, _) => sift_pg_f2agg_get_element_type(w_0 out, w_1),
        (30, 2, _) => sift_pg_f2agg_get_array_type(w_0 out, w_1),
        (30, 3, _) => sift_pg_f2agg_get_typlenbyval(w_1 out, s_0 out, s_1 out, b_0 out),
        (30, 4, _) => sift_pg_f2agg_get_typlenbyvalalign(w_1 out, s_0 out, s_1 out, b_0 out),
        (30, 5, _) => sift_pg_f2agg_lookup_type_cache(p_0 out, p_1 out, w_0 out, w_1 out, b_0 out),
        (30, 6, _) => sift_pg_f2agg_lookup_type_cache_30_6(p_0 out, w_0 out, w_1 out),
        (30, 7, _) => sift_pg_f2agg_default_btree_opfamily(w_0 out, w_1, b_0),
        (30, 8, _) => sift_pg_f2agg_get_commutator(w_0 out, w_1),
        (30, 9, _) => sift_pg_f2agg_get_opcode(w_0 out, w_1),
        (30, 10, _) => sift_pg_f2agg_agg_qual_private_strategy(w_0 out, w_1, w_2, s_0 out, b_0, b_1, b_2),
        (30, 11, _) => sift_pg_f2agg_agg_qual_private_strategy_30_11(w_0 out, w_1 out, w_2, s_0 out, b_0 out, b_1),
        (30, 12, _) => sift_pg_f2agg_op_strategies(p_0 out, w_1),
        (30, 13, _) => sift_pg_f2agg_oid_is_valid_30_13(p_0, p_1, w_0 out, w_1, s_0, s_1 out),
        (30, 14, _) => sift_pg_f2agg_get_opcode_30_14(p_0, w_0 out, w_1 out),
        (30, _, _) => sift_pg_f2agg_get_opcode_30_15(w_0 out, w_1),
        (31, 0, _) => sift_pg_f2agg_datum_get_size(u_0 out, u_1 out, s_0, b_0),
        (31, 1, _) => sift_pg_f2agg_datum_image_eq(u_0, u_1, s_0, b_0 out),
        (31, 2, _) => sift_pg_f2agg_cstring_to_text(p_0, u_0 out, s_0, b_0),
        (31, 3, _) => sift_pg_f2agg_pg_detoast_datum_packed(p_0 out, u_0 out, w_0 out),
        (31, 4, _) => sift_pg_f2agg_agg_json_text_unambiguous(p_0 out, u_0 out, w_0 out, b_0 out, b_1 out),
        (31, 5, _) => sift_pg_f2agg_datum_get_interval_p(i_0 out, u_0 out, s_0 out, s_1 out, b_0 out),
        (31, 6, _) => sift_pg_f2agg_vardata_any(p_0 out, w_0 out),
        (31, 7, _) => sift_pg_f2agg_datum_get_jsonb_p(p_0 out, u_0 out, w_0 out),
        (31, _, _) => sift_pg_f2agg_vardata_any_31_8(p_0 out, w_0 out),
        (32, 0, _) => sift_pg_f2agg_datum_get_array_type_p(p_0 out, p_1 out, u_0, w_0 out, s_0 out),
        (32, 1, _) => sift_pg_f2agg_store_deconstruct_array(p_0 out, p_1 out, u_0, w_1, s_0 out),
        (32, 2, _) => sift_pg_f2agg_get_typlenbyvalalign_32_2(p_0, u_0 out, w_1, s_0),
        (32, 3, _) => sift_pg_f2agg_array_get_nitems(u_0, s_0 out, b_0 out),
        (32, 4, _) => sift_pg_f2agg_array_create_iterator(p_0 out, u_0, w_1, s_0, s_1, b_0),
        (32, 5, _) => sift_pg_f2agg_array_iterate(p_0, u_0 out, b_0 out, b_1 out),
        (32, _, _) => sift_pg_f2agg_store_deconstruct_array_32_6(p_0 out, p_1 out, u_0, w_1, s_0 out),
        (33, 0, _) => sift_pg_f2agg_datum_get_uint32(p_0, u_0, w_0 out, w_1),
        (33, 1, _) => sift_pg_f2agg_datum_get_bool(p_0, u_0, u_1, w_1, b_0 out),
        (33, 2, _) => sift_pg_f2agg_datum_get_int32(p_0, u_0, u_1, w_1, s_0 out),
        (33, 3, _) => sift_pg_f2agg_cstring_to_text_with_len(p_0 out, u_0 out, w_1, w_2, s_0, b_0 out),
        (33, 4, 0) => sift_pg_f2agg_direct_function_call1(u_0 out, f_0),
        (33, 4, 1) => sift_pg_f2agg_f4_datum(u_0 out, f_0),
        (33, 4, 2) => sift_pg_f2agg_direct_function_call1_33_4(u_0 out, f_0),
        (33, 4, 3) => sift_pg_f2agg_direct_function_call2(i_1, u_0 out, f_0),
        (33, 4, 4) => sift_pg_f2agg_agg_scaled_numeric(i_0, u_0 out, s_1),
        (33, 4, 5) => sift_pg_f2agg_agg_scaled_numeric_33_4(i_0, i_1, u_0 out, s_1),
        (33, 4, 8) => sift_pg_f2agg_direct_function_call1_33_4_2(i_0, u_0 out),
        (33, 4, 9) => sift_pg_f2agg_direct_function_call1_33_4_3(i_0, i_1, u_0 out, s_1, s_2),
        (33, 4, 10) => sift_pg_f2agg_direct_function_call1_33_4_4(i_0, i_1, u_0 out, s_1, s_2),
        (33, 4, 11) => sift_pg_f2agg_direct_function_call2_33_4(i_0, i_1, u_0 out, s_1, s_2),
        (33, 4, 12) => sift_pg_f2agg_direct_function_call2_33_4_2(i_0, i_1, u_0 out, s_1, s_2),
        (33, 4, 13) => sift_pg_f2agg_direct_function_call1_33_4_5(u_0 out),
        (33, 4, _) => sift_pg_f2agg_direct_function_call2_33_4_3(i_0, i_1, u_0 out, s_1, s_2),
        (33, 5, 0) => sift_pg_f2agg_date_to_tz(i_0 out, s_0 out),
        (33, 5, 1) => sift_pg_f2agg_date_to_ts(i_0 out, s_0 out),
        (33, 5, 2) => sift_pg_f2agg_ts_to_tz(i_0 out, s_0 out),
        (33, 5, 3) => sift_pg_f2agg_datum_get_date_adt(i_0 out, s_0 out),
        (33, 5, 5) => sift_pg_f2agg_zone_open(i_0 out, i_1 out, i_2 out, s_0 out),
        (33, 5, _) => sift_pg_f2agg_agg_shift_ts_safe(i_0 out, i_1, i_2 out, s_0 out, s_1, s_2),
        (33, 6, _) => sift_pg_f2agg_calendar_unit_name(i_0, s_0, s_1, b_0 out),
        (33, 7, 1) => sift_pg_f2agg_datum_get_jsonb_p_33_7(p_0 out, w_0 out, b_0),
        (33, 7, 2) => sift_pg_f2agg_numeric_int8(p_0, p_1, i_0 out, w_1, b_0 out),
        (33, 7, _) => sift_pg_f2agg_datum_get_bool_33_7(p_0, p_1, b_0 out),
        (33, _, _) => sift_pg_f2agg_datum_get_bool_33_8(p_0, p_1, b_0 out),
        (34, 0, _) => sift_pg_f2agg_collation_deterministic(w_1, b_0 out),
        (34, 1, _) => sift_pg_f2agg_collate_is_c(w_1, b_0 out),
        (34, 2, _) => sift_pg_f2agg_ctype_is_c(w_1, b_0 out),
        (34, 3, _) => sift_pg_f2agg_collation_ascii_lower(w_1, b_0 out),
        (34, 4, _) => sift_pg_f2agg_str_tolower(p_0, p_1, w_1, w_2, w_3, b_0 out),
        (34, _, _) => sift_pg_f2agg_text_bytes_equal(w_1, b_0 out),
        (40, 0, _) => sift_pg_f2agg_is_orclause(p_0 out, b_0 out),
        (40, 1, _) => sift_pg_f2agg_is_orclause_40_1(p_0 out, b_0 out),
        (40, 2, _) => sift_pg_f2agg_leaf_a_strip_relabel(p_0 out),
        (40, 3, _) => sift_pg_f2agg_expr_type(p_0, w_0 out),
        (40, _, _) => sift_pg_f2agg_is_orclause_40_4(p_0 out, b_0 out),
        (41, 0, _) => sift_pg_f2agg_predicate_implied_by(p_0, p_1, b_0 out),
        (41, 1, _) => sift_pg_f2agg_eval_const_expressions(p_0 out, b_0),
        (41, 2, _) => sift_pg_f2agg_fix_opfuncids(p_0),
        (41, 3, 0) => sift_pg_f2agg_equal_41_3(p_0, p_1, b_0 out),
        (41, 3, 1) => sift_pg_f2agg_agg_node_quiet(p_0, b_0 out),
        (41, 3, 2) => sift_pg_f2agg_agg_node_may_raise(p_0, b_0 out),
        (41, 3, 3) => sift_pg_f2agg_agg_node_has_exec_param(p_0, b_0 out),
        (41, 3, 4) => sift_pg_f2agg_agg_node_alone(p_0, b_0 out),
        (41, 3, 5) => sift_pg_f2agg_agg_cells_pgexpr_ok(p_0, b_0 out),
        (41, 3, 6) => sift_pg_f2agg_contain_subplans(p_0, b_0 out),
        (41, 3, 7) => sift_pg_f2agg_contain_volatile_functions(p_0, b_0 out),
        (41, 3, 8) => sift_pg_f2agg_agg_coll_det(w_1, b_0 out),
        (41, 3, _) => sift_pg_f2agg_contain_var_clause(p_0, b_0 out),
        (41, 4, _) => sift_pg_f2agg_agg_date_in_range(p_0, i_0, i_1, b_0 out),
        (41, 5, _) => sift_pg_f2agg_get_tle_by_resno(p_0 out, s_0, b_0),
        (41, _, _) => sift_pg_f2agg_make_ands_implicit(p_0 out),
        (42, 0, _) => sift_pg_f2agg_search_sys_cache3(w_1, s_0, f_0 out),
        (42, _, _) => sift_pg_f2agg_tuple_desc_attr_42_1(p_0, p_1, s_0, b_0 out),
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
