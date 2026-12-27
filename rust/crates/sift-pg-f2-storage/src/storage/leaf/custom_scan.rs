use crate::storage::leaf::F2AggLeafArgs;
use core::ffi::c_void;
use shared::sift_pg_f2exec_agg_bq_filter;
use shared::sift_pg_f2scan_agg_pgexpr_item;
use shared::sift_pg_f2scan_agg_vet_begin;
use shared::sift_pg_index_endscan;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::pg::externs as shared;
sift_pg_base::pg_leaf_calls! {
    slots p: *mut c_void = [p_0, p_1, p_2, p_3, p_4, p_5, p_6, p_7, p_8, p_9];
    slots u: u64 = [u_0, u_1, _u_2, _u_3, _u_4, _u_5, _u_6, _u_7];
    slots i: i64 = [i_0, i_1, i_2, _i_3];
    slots w: u32 = [w_0, w_1, w_2, w_3, w_4, _w_5];
    slots s: i32 = [s_0, s_1, s_2, s_3];
    slots f: f64 = [f_0, f_1, f_2, f_3];
    slots b: bool = [b_0, b_1, b_2, b_3, b_4, _b_5];
    fn invoke(op, a: F2AggLeafArgs, err) match (op, a.w[0], a.s[0]);
        (200, 0, _) => sift_pg_f2exec_limit_or(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, u_0 out, w_0 out, w_1 out, w_2 out, w_3 out, w_4 out, s_0 out, b_0 out, b_1 out, b_2 out, b_3 out, b_4 out, f_0 out, f_1 out, f_2 out, f_3 out),
        (200, 1, _) => sift_pg_f2exec_pathkey_sortop(p_0 out, p_1 out, p_2 out, w_0 out, w_1 out, w_2 out, s_0 out, b_0 out, b_1 out, b_2 out),
        (200, 2, _) => sift_pg_f2exec_make_node(p_0, p_1, p_2, f_0, f_1, f_2),
        (200, 3, _) => sift_pg_f2exec_scan_key_entry_initialize(p_0, u_0, w_1, w_2, w_3, s_0, s_1, s_2),
        (200, 4, _) => sift_pg_f2exec_clauselist_selectivity(p_0, p_1, p_2, f_0 out),
        (200, 5, _) => sift_pg_f2exec_min(p_0, p_1, p_2, f_0 out, f_1 out),
        (200, 6, _) => sift_pg_f2exec_contain_volatile_functions(p_0 out, b_0 out),
        (200, 7, _) => sift_pg_f2exec_planner_rt_fetch(p_0 out, p_1 out, p_2 out, p_3 out, w_0 out, s_0 out, b_0 out),
        (200, 8, _) => sift_pg_f2exec_custom_private(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, p_6 out, p_7 out, p_8 out),
        (200, 9, 0) => sift_pg_f2exec_table_beginscan(p_0 out, p_1),
        (200, 9, 1) => sift_pg_f2exec_table_scan_getnextslot(p_0, p_1, b_0 out),
        (200, 9, 2) => sift_pg_f2exec_table_endscan(p_0),
        (200, 9, 3) => sift_pg_f2exec_table_index_fetch_begin(p_0 out),
        (200, 9, 4) => sift_pg_f2exec_table_index_fetch_end(p_0),
        (200, 9, 5) => sift_pg_f2exec_agg_vet_fetch_tid(p_0, p_1, p_2, u_0, b_0 out),
        (200, 9, 6) => sift_pg_f2exec_agg_source_enter(p_0, p_1, b_0),
        (200, 9, 7) => sift_pg_f2exec_cscan_rescan(p_0),
        (200, 9, 8) => sift_pg_f2exec_tuplesort_begin_heap(p_0 out, p_1, p_2, p_3, p_4, s_1, s_2),
        (200, 9, 9) => sift_pg_f2exec_tuplesort_set_bound(p_0, i_0),
        (200, 9, 10) => sift_pg_f2exec_tuplesort_puttupleslot(p_0, p_1),
        (200, 9, 11) => sift_pg_tuplesort_perform(p_0),
        (200, 9, 12) => sift_pg_f2exec_tuplesort_gettupleslot(p_0, p_1, b_0 out),
        (200, 9, 13) => sift_pg_tuplesort_end(p_0),
        (200, 9, 14) => sift_pg_f2exec_table_slot_create(p_0 out),
        (200, 9, 15) => sift_pg_f2exec_make_single_tuple_table_slot(p_0 out, b_0),
        (200, 9, 16) => sift_pg_exec_drop_slot(p_0),
        (200, 9, 17) => sift_pg_f2exec_exec_copy_slot(p_0, p_1, b_0),
        (200, 9, 18) => sift_pg_f2exec_tts_ops_eq(p_0, p_1, b_0 out),
        (200, 9, 19) => sift_pg_f2exec_exec_qual(p_0, p_1, b_0 out),
        (200, 9, 20) => sift_pg_f2exec_reset_expr_context(p_0),
        (200, 9, 21) => sift_pg_f2exec_ecxt_scantuple(p_0, p_1),
        (200, 9, 22) => sift_pg_exec_clear_tuple(p_0),
        (200, 9, 23) => sift_pg_f2exec_exec_store_virtual_tuple(p_0 out),
        (200, 9, 24) => sift_pg_f2exec_exec_store_all_null_tuple(p_0 out),
        (200, 9, 25) => sift_pg_f2exec_buffer_is_valid(s_1),
        (200, 9, _) => sift_pg_f2exec_agg_proj_am_explain(p_0, p_1, s_1),
        (200, 10, 0) => sift_pg_f2exec_explain_property_text(p_0, p_1, p_2),
        (200, 10, 1) => sift_pg_f2exec_explain_property_bool(p_0, p_1, b_0),
        (200, 10, 2) => sift_pg_f2exec_explain_property_integer(p_0, p_1, i_0),
        (200, 10, 3) => sift_pg_f2exec_explain_property_uinteger(p_0, p_1, u_0),
        (200, 10, _) => sift_pg_f2exec_analyze(p_0, b_0 out),
        (200, _, _) => sift_pg_f2exec_custom_private_200_11(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, p_6 out, p_7 out, p_8 out),
        (201, 0, _) => sift_pg_f2exec_spec(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, p_6 out, p_7 out, p_8 out, p_9 out, u_0 out, u_1 out, s_0 out, s_1 out, b_0 out),
        (201, 1, _) => sift_pg_f2exec_entity(p_0, p_1, p_2 out, p_3),
        (201, 2, 0) => sift_pg_f2exec_pg_try(p_0 out, p_1, s_1, b_0),
        (201, 2, 1) => sift_pg_f2exec_exec_proc_node(p_0 out, b_0 out),
        (201, 2, 2) => sift_pg_f2exec_exec_re_scan(p_0),
        (201, 2, 3) => sift_pg_f2exec_exec_end_node(p_0),
        (201, 2, 4) => sift_pg_f2exec_exec_init_expr(p_0 out, p_1),
        (201, 2, 5) => sift_pg_f2exec_exec_eval_expr_switch_context(p_0, p_1, p_2, u_0 out, b_0 out),
        (201, 2, 6) => sift_pg_f2exec_exec_get_result_type(p_0 out, s_1 out),
        (201, 2, 7) => sift_pg_f2exec_slot_getattr(p_0, p_1 out, u_0 out, s_1, b_0 out),
        (201, 2, 8) => sift_pg_f2exec_slot_getallattrs(p_0),
        (201, 2, 9) => sift_pg_f2exec_create_template_tuple_desc(p_0 out, s_1),
        (201, 2, 10) => sift_pg_f2exec_tuple_desc_init_entry(p_0, p_1, w_1, s_1, s_2),
        (201, 2, 11) => sift_pg_f2exec_tuple_desc_init_entry_collation(p_0, w_1, s_1),
        (201, 2, 12) => sift_pg_f2exec_tupdesc_finalize(p_0),
        (201, 2, 13) => sift_pg_f2exec_free_tuple_desc(p_0),
        (201, 2, 14) => sift_pg_f2exec_create_standalone_expr_context(p_0 out, b_0),
        (201, 2, 15) => sift_pg_f2exec_free_expr_context(p_0),
        (201, 2, 16) => sift_pg_f2exec_tuplestore_begin_heap(p_0 out),
        (201, 2, 17) => sift_pg_f2exec_tuplestore_putvalues(p_0, p_1, p_2, p_3),
        (201, 2, 18) => sift_pg_f2exec_tuplestore_gettupleslot(p_0, p_1, b_0 out),
        (201, 2, 19) => sift_pg_f2exec_tuplestore_end(p_0),
        (201, 2, 20) => sift_pg_f2exec_exec_scan(p_0 out, p_1),
        (201, 2, _) => sift_pg_f2exec_tts_values(p_0 out, p_1 out, p_2 out, s_0 out),
        (201, 3, 0) => sift_pg_f2exec_agg_scope_parts_kept(p_0 out, p_1, s_1),
        (201, 3, 1) => sift_pg_f2exec_agg_scope_spec_unpack(p_0 out),
        (201, 3, 2) => sift_pg_f2exec_agg_scope_expr_grain(p_0, w_0 out),
        (201, 3, 3) => sift_pg_f2exec_agg_scope_input_layout(p_0, p_1, s_1, s_2),
        (201, 3, 4) => sift_pg_f2exec_agg_spec_unpack(p_0 out, p_1),
        (201, 3, 5) => sift_pg_f2exec_f2_scope_plan_keymap(p_0 out, w_1, s_1),
        (201, 3, 6) => sift_pg_f2exec_keymap_type(w_1, b_0 out),
        (201, 3, 7) => sift_pg_f2exec_keymap_forget(p_0),
        (201, 3, 8) => sift_pg_f2exec_scope_xs_count(p_0, p_1),
        (201, 3, 9) => sift_pg_f2exec_scope_xs_explain(p_0, p_1),
        (201, 3, 10) => sift_pg_f2exec_agg_scope_show(p_0, p_1, p_2, p_3),
        (201, 3, 11) => sift_pg_f2exec_agg_scope_repair_reason(p_0 out, b_0, b_1),
        (201, 3, 12) => sift_pg_f2exec_agg_scope_const_lists_equal(p_0, p_1, b_0 out),
        (201, 3, 13) => sift_pg_f2exec_scope_key_code(p_0, i_0 out, u_0, w_1),
        (201, 3, 14) => sift_pg_f2exec_scope_key_datum(p_0, i_0, u_0 out, w_1),
        (201, 3, 15) => sift_pg_f2exec_es_snapshot(p_0, b_0 out),
        (201, 3, 16) => sift_pg_f2exec_f2s_find_var_walk(p_0, p_1),
        (201, 3, _) => sift_pg_f2exec_custom_ps(p_0, p_1),
        (201, 4, 0) => sift_pg_f2exec_members_cubes(p_0, p_1, p_2, p_3, i_1, i_2, w_1, b_0, b_1),
        (201, 4, 1) => sift_pg_f2exec_member_cube(p_0, p_1, i_0, i_1, i_2, b_0 out, b_1),
        (201, 4, 2) => sift_pg_f2exec_added_cube(p_0, p_1, i_0, i_1, i_2, b_0 out, b_1),
        (201, 4, 3) => sift_pg_f2exec_part_dirty(p_0, i_0, b_0 out),
        (201, 4, 4) => sift_pg_f2exec_dead_count(p_0, p_1, w_0 out, w_1),
        (201, 4, 5) => sift_pg_f2exec_dead_rows(p_0, p_1, p_2, w_1),
        (201, 4, 6) => sift_pg_f2exec_f2s_key_runs(p_0 out, i_0, w_0 out),
        (201, 4, 7) => sift_pg_f2exec_f2s_rowset_member_sink(p_0, p_1, i_0, i_1, i_2, w_1, b_0, b_1),
        (201, 4, 8) => sift_pg_f2exec_slc_read_header(p_0, p_1, p_2, b_0 out),
        (201, 4, 9) => sift_pg_f2exec_slc_read_dict(p_0, p_1, p_2, p_3),
        (201, 4, 10) => sift_pg_f2exec_slc_read_key(p_0, p_1, p_2, i_0, w_0 out, b_0 out),
        (201, 4, 11) => sift_pg_f2exec_scope_bytes_read(p_0, p_1, i_0, w_1),
        (201, 4, 12) => sift_pg_f2exec_f2_scope_close(p_0),
        (201, 4, 13) => sift_pg_f2exec_f2_scope_need(p_0, p_1 out),
        (201, 4, 14) => sift_pg_f2exec_f2_scope_rings(p_0, i_0, w_0 out, b_0 out),
        (201, 4, 15) => sift_pg_f2exec_scope_legs(p_1, p_2, p_3, i_0, b_0 out),
        (201, 4, 16) => sift_pg_f2exec_agg_route_keys(p_1, p_2, p_3, i_0, w_0 out, w_1),
        (201, 4, 17) => sift_pg_f2exec_f2_scope_open_plan(p_0 out, p_1, p_2, i_0, i_1, i_2, w_1, b_0, b_1),
        (201, 4, _) => sift_pg_f2exec_f2_scope_open_storage(p_0 out, p_1, p_2, i_0, w_1),
        (201, _, 0) => sift_pg_f2exec_f2s_readiness(p_0, p_1, i_0 out),
        (201, _, 1) => sift_pg_f2exec_f2s_storage_cfg(p_0, p_1, p_2, p_3, s_1),
        (201, _, 2) => sift_pg_f2exec_f2s_lists_possible(p_0, p_1, b_0 out),
        (201, _, 3) => sift_pg_f2exec_f2s_list_value_leaf(p_0, s_1, b_0 out),
        (201, _, 4) => sift_pg_f2exec_f2_scope_excl_ok(p_0, s_1, s_2, b_0 out),
        (201, _, 5) => sift_pg_f2exec_two_payload_equal(p_0, i_0, s_1, s_2, b_0 out),
        (201, _, 6) => sift_pg_f2exec_f2s_key_members(p_0, p_1, i_0 out),
        (201, _, 7) => sift_pg_f2exec_horizon_vacuum_read_begin(p_0, p_1, p_2, s_1, s_2, b_0 out),
        (201, _, 8) => sift_pg_f2exec_two_hash_probe(p_0 out, p_1, s_1),
        (201, _, 9) => sift_pg_f2exec_agg_group_update_dist_cells(p_0, p_1, p_2, p_3, s_1, b_0),
        (201, _, 10) => sift_pg_f2exec_agg_vec_put_datum(p_0, p_1, p_2, p_3, u_0 out, w_1, s_1, b_0 out),
        (201, _, 11) => sift_pg_f2exec_make_attrmap(p_0 out, p_1, p_2),
        (201, _, 12) => sift_pg_f2exec_f2s_fresh_snapshot(p_0 out, b_0),
        (201, _, 13) => sift_pg_f2exec_scope_specs(p_0 out, s_1),
        (201, _, 14) => sift_pg_f2exec_f2s_read_members(p_0, p_1, p_2, p_3, p_4, p_5),
        (201, _, 15) => sift_pg_f2exec_spool_budget(p_0 out, p_1, u_0, s_1),
        (201, _, 16) => sift_pg_f2exec_scan_key_init(p_0, p_1, u_0, w_1, b_0 out),
        (201, _, 17) => sift_pg_f2exec_index_beginscan(p_0 out, p_1, p_2, s_1),
        (201, _, _) => shared::sift_pg_index_endscan(p_0),
        (202, 0, 0) => sift_pg_f2exec_agg_range_join_periods(p_0, p_1, p_2, p_3, b_0 out, f_0 out, f_1 out),
        (202, 0, 1) => sift_pg_f2exec_agg_input_init_rel(p_0, p_1, b_0),
        (202, 0, 2) => sift_pg_f2exec_agg_bounds_of(p_0, p_1, p_2, w_1, s_1 out),
        (202, 0, 3) => sift_pg_f2exec_agg_or_ranges_of(p_0, p_1, p_2, w_1, b_0 out),
        (202, 0, 4) => sift_pg_f2exec_agg_input_attno(p_0, s_1 out),
        (202, 0, 5) => sift_pg_f2exec_preagg_cost_synopsis_read_meta(p_0, p_1 out, p_2, b_0 out),
        (202, 0, 6) => sift_pg_f2exec_list_lookup_predicate(p_0, p_1, p_2, p_3 out, b_0 out),
        (202, 0, 7) => sift_pg_f2exec_list_lookup_simplify_notnull_coalesce(p_0 out, p_1),
        (202, 0, 8) => sift_pg_f2exec_list_lookup_notnull_tautology(p_0, p_1, b_0 out),
        (202, 0, 9) => sift_pg_f2exec_list_lookup_option(p_0 out),
        (202, 0, 10) => sift_pg_f2exec_derived_cache_open(p_0 out, p_1, p_2, p_3, p_4, p_5, p_6),
        (202, 0, 11) => sift_pg_f2exec_derived_cache_close(p_0),
        (202, 0, 12) => sift_pg_f2exec_derived_list_matches_view(p_0, p_1, w_1, b_0 out),
        (202, 0, 13) => sift_pg_f2exec_two_preagg_sort_stored(p_0),
        (202, 0, 14) => sift_pg_f2exec_par_pool_wait(),
        (202, 0, 15) => sift_pg_f2exec_preagg_stored_open_shared(p_0 out, p_1, p_2, p_3, s_1, s_2),
        (202, 0, 16) => sift_pg_f2exec_preagg_stored_can_open(p_0, p_1, p_2, p_3, s_1, b_0 out),
        (202, 0, 18) => sift_pg_open_derived_list(p_0 out, p_1),
        (202, 0, 19) => sift_pg_f2exec_preagg_gran_nulls_read(p_0, p_1, p_2, w_1, s_1, b_0 out),
        (202, 0, 20) => sift_pg_f2exec_preagg_dist_span_read(p_0 out, p_1, u_0, u_1),
        (202, 0, 21) => sift_pg_f2exec_preagg_gran_read_projected_owned(p_0, p_1, p_2, p_3, w_1, s_1),
        (202, 0, 22) => sift_pg_f2exec_preagg_stored_close(p_0),
        (202, 0, 23) => sift_pg_f2exec_preagg_stored_close_list(p_0),
        (202, 0, 24) => sift_pg_f2exec_derived_list_close(p_0),
        (202, 0, 25) => sift_pg_f2exec_derived_list_unlock(p_0),
        (202, 0, 26) => sift_pg_f2exec_derived_list_release(p_0),
        (202, 0, 27) => sift_pg_f2exec_derived_list_load_deps(p_0),
        (202, 0, 28) => sift_pg_f2exec_derived_list_mvcc_bypass(p_0, p_1, b_0 out),
        (202, 0, 29) => sift_pg_f2exec_agg_star_open_raw(p_0, p_1),
        (202, 0, 30) => sift_pg_f2exec_agg_star_next_raw(p_0, b_0 out),
        (202, 0, _) => sift_pg_f2exec_agg_star_attach(p_0, p_1),
        (202, 1, 0) => sift_pg_f2exec_outer_plan_state(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, p_6 out, p_7 out, p_8 out, p_9 out, w_0 out, w_1 out, w_2 out, w_3 out, s_0 out, s_1 out),
        (202, 1, 1) => sift_pg_f2exec_exec_rt_fetch(p_0 out, w_0 out, w_1 out, b_0 out),
        (202, 1, 2) => sift_pg_f2exec_paramno(p_0 out, s_0 out, s_1 out, s_2 out, b_0 out),
        (202, 1, 3) => sift_pg_f2exec_int_key(p_0 out, i_0 out, u_0 out, w_0 out, s_1 out, b_0 out),
        (202, 1, _) => sift_pg_f2exec_int_key_202_1(i_0 out, u_0, w_1),
        (202, _, 0) => sift_pg_f2exec_agg_pgexpr_exec(p_0, b_0 out),
        (202, _, 1) => shared::sift_pg_f2scan_agg_pgexpr_item(p_0, p_1, p_2),
        (202, _, 2) => sift_pg_f2exec_agg_pgexpr_reset_cache(p_0),
        (202, _, 3) => sift_pg_f2exec_agg_pgexpr_open(p_0 out, p_1, p_2, p_3, p_4, s_1),
        (202, _, 4) => sift_pg_f2exec_agg_pgexpr_eval_one(p_0, p_1),
        (202, _, 5) => sift_pg_f2exec_agg_folds_overflow(p_0 out, w_0 out, w_1 out, b_0 out, b_1 out, b_2 out),
        (202, _, _) => sift_pg_f2exec_set_covers_i64(p_0, i_0, i_1, w_1, b_0 out),
        (203, 0, 0) => sift_pg_f2exec_agg_star_scan_keys(p_0 out, p_1, p_2, s_1, s_2, s_3 out),
        (203, 0, 1) => sift_pg_f2exec_sink(p_0, p_1),
        (203, 0, 2) => shared::sift_pg_f2scan_agg_vet_begin(p_0, p_1, p_2, p_3),
        (203, 0, 3) => sift_pg_f2exec_agg_bq_open(p_0 out, p_1, p_2, p_3),
        (203, 0, 4) => shared::sift_pg_f2exec_agg_bq_filter(p_0, p_1),
        (203, 0, 5) => sift_pg_f2exec_agg_elem_eval(p_0, p_1, p_2, p_3, w_1, w_2),
        (203, 0, 6) => sift_pg_f2exec_agg_elem_col_vec(p_0, p_1, p_2, p_3, p_4 out, w_1, w_2, s_1),
        (203, 0, 7) => sift_pg_f2exec_f2_agg_zone_tests(p_0 out, p_1, p_2, p_3, s_1 out),
        (203, 0, 8) => sift_pg_f2exec_un_setup(p_0, p_1, p_2, p_3),
        (203, 0, 9) => sift_pg_f2exec_un_emit_pairs(p_0, p_1, p_2, w_1),
        (203, 0, 10) => sift_pg_f2exec_un_pair_buf_flush(p_0, p_1, p_2),
        (203, 0, 11) => sift_pg_f2exec_un_pair_buf_push(p_0, p_1, p_2, p_3, w_1, w_2),
        (203, 0, 12) => sift_pg_f2exec_un_emit_chunk_batched(p_0, p_1, p_2, p_3, p_4, p_5, w_0 out, w_1, w_2),
        (203, 0, 13) => sift_pg_f2exec_un_month_column(p_0, p_1, p_2, p_3, p_4 out, w_1, s_1),
        (203, 0, 14) => sift_pg_f2exec_un_pairs_new(p_0 out, w_1, s_1, s_2),
        (203, 0, 15) => sift_pg_f2exec_create_executor_state(p_0 out),
        (203, 0, 16) => sift_pg_f2exec_free_executor_state(p_0),
        (203, 0, 17) => sift_pg_f2exec_agg_exec_context(p_0 out),
        (203, 0, 18) => sift_pg_f2exec_agg_recfn_new(p_0 out, p_1),
        (203, 0, 19) => sift_pg_f2exec_exec_prepare_expr(p_0 out, p_1),
        (203, 0, 20) => sift_pg_f2exec_agg_late_probe_open(p_0 out, p_1, p_2, p_3),
        (203, 0, 21) => sift_pg_f2exec_agg_recfn_free(p_0),
        (203, 0, 22) => sift_pg_f2exec_agg_row_tests_open_exec(p_0, p_1, p_2),
        (203, 0, 23) => sift_pg_f2exec_agg_row_tests_eval_mask(p_0, p_1, w_1),
        (203, 0, 24) => sift_pg_f2exec_vx_out_init(p_0, p_1),
        (203, 0, 25) => sift_pg_f2exec_pdel_lookup(p_0 out, p_1),
        (203, 0, 26) => sift_pg_f2exec_agg_spec_vatt_col(p_0, p_1 out, w_1, s_1, s_2),
        (203, 0, 28) => sift_pg_f2exec_f2_agg_doc_cache_get(p_0 out, p_1, u_0, s_1),
        (203, 0, 29) => sift_pg_f2exec_agg_json_payload_member(p_0, p_1, p_2, p_3 out, w_1, w_2 out, b_0 out),
        (203, 0, 30) => sift_pg_f2exec_agg_json_array_length(p_0, p_1, i_0 out, w_1, b_0 out),
        (203, 0, 31) => sift_pg_f2exec_agg_json_array_length_raise(p_0, p_1, w_1),
        (203, 0, 33) => sift_pg_f2exec_agg_recfn_open(p_0, p_1, p_2, u_0),
        (203, 0, 34) => sift_pg_f2exec_agg_recfn_next(p_0, p_1, p_2, w_0 out),
        (203, 0, 35) => sift_pg_f2exec_agg_late_keep(p_0 out, p_1, p_2, w_1),
        (203, 0, 36) => sift_pg_f2exec_un_emit_late_row(p_0, p_1, p_2, p_3, p_4, w_1, s_1, s_2),
        (203, 0, 37) => sift_pg_f2exec_agg_recfn_values(p_0, p_1, p_2, p_3, w_1),
        (203, 0, 38) => sift_pg_f2exec_agg_row_test_one(p_0, p_1, p_2, p_3, p_4, p_5, w_1, w_2, s_1, b_0 out),
        (203, 0, 39) => sift_pg_f2exec_key_value(p_0, u_0),
        (203, 0, 40) => sift_pg_f2exec_agg_elem_leaf_pred(p_0, p_1, p_2, p_3, s_1 out),
        (203, 0, 41) => sift_pg_f2exec_agg_star_elem_pushes(p_0 out, p_1, p_2, p_3, p_4, p_5, s_1 out, b_0 out),
        (203, 0, 42) => sift_pg_f2exec_par_unnest_new(p_0 out, p_1, p_2, w_1, s_1, s_2, s_3, b_0),
        (203, 0, 43) => sift_pg_f2exec_agg_gsink_new(p_0 out, p_1, u_0, s_1),
        (203, 0, 44) => sift_pg_f2exec_par_arenas_create(p_0 out, u_0, s_1),
        (203, 0, 45) => sift_pg_f2exec_agg_gsink_full(p_0, p_1, p_2, b_0 out),
        (203, 0, _) => sift_pg_f2exec_f2_scan_set_scope_router(p_0, p_1, p_2, p_3, p_4, u_0),
        (203, 1, _) => sift_pg_f2exec_agg_pipe_gated(p_0, p_1, p_2, p_3, p_4, b_0),
        (203, 2, _) => sift_pg_f2exec_exec_eval_expr(p_0, p_1, u_0 out, w_0 out, b_0 out, b_1 out),
        (203, 3, 1) => sift_pg_f2exec_agg_json_exception_raise(p_0, p_1, w_1, w_2, b_0),
        (203, 3, 2) => sift_pg_f2exec_agg_json_float_int(i_0 out, w_1, s_1 out, f_0),
        (203, 3, 3) => sift_pg_f2exec_agg_json_float_int_203_3(w_1, s_1 out, f_0),
        (203, 3, _) => sift_pg_f2exec_agg_json_exception_read(p_0, p_1, p_2 out, i_0 out, w_1, w_2, w_3 out, s_1 out, s_2, b_0, f_0 out),
        (203, _, _) => sift_pg_f2exec_agg_member_path(p_0 out, p_1 out, s_0 out, b_0 out),
        (204, 0, _) => sift_pg_f2exec_leaf_c_expr_mut(p_0 out, p_1 out, p_2, p_3, p_4, s_0, b_0 out, b_1 out),
        (204, 1, _) => sift_pg_f2exec_list_nth(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, w_0 out, w_1 out, w_2 out, w_3 out, s_0 out, b_0 out, b_1 out),
        (204, 2, _) => sift_pg_f2exec_strcmp(p_0 out, p_1 out, p_2 out, b_0 out, b_1 out),
        (204, 3, _) => sift_pg_f2exec_css(p_0 out, p_1 out, s_0 out, b_0 out),
        (204, _, 0) => sift_pg_f2exec_agg_unique_column(w_1, w_2, s_1, b_0 out),
        (204, _, 1) => sift_pg_f2exec_two_fold_direct_inputs(p_0 out, s_1),
        (204, _, 2) => sift_pg_f2exec_two_fold_new(p_0 out, p_1, p_2, p_3, p_4),
        (204, _, 3) => sift_pg_f2exec_agg_genkeys_new(p_0 out, p_1),
        (204, _, 4) => sift_pg_f2exec_agg_genkeys_intern(p_0, i_0 out, u_0, s_1),
        (204, _, 5) => sift_pg_f2exec_batch_iter_init(p_0 out, p_1, p_2, p_3, p_4, u_0, b_0 out),
        (204, _, _) => sift_pg_f2exec_agg_star_open(p_0, b_0 out),
        (205, _, _) => sift_pg_f2exec_pg_capture_error(p_0, p_1 out, p_2, w_0, s_0),
}
leaf_request!(AggBoundsOf(index1: i32, oid1: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_agg_bounds_of, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in oid1: u32, out index1: i32);
leaf_request!(AggBqFilter(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_agg_bq_filter, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(AggBqOpen(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_agg_bq_open, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void);
leaf_request!(AggElemColVec, sift_pg_f2exec_agg_elem_col_vec, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, out arg4: *mut c_void, in oid1: u32, in oid2: u32, in index1: i32);
leaf_request!(AggElemEval(oid1: u32, oid2: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_agg_elem_eval, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in oid1: u32, in oid2: u32);
leaf_request!(AggElemLeafPred(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_agg_elem_leaf_pred, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, out index1: i32);
leaf_request!(AggExecContext(arg0: *mut c_void), sift_pg_f2exec_agg_exec_context, out arg0: *mut c_void);
leaf_request!(AggGenkeysIntern(index1: i32, value0: u64, arg0: *mut c_void), sift_pg_f2exec_agg_genkeys_intern, in arg0: *mut c_void, out number0: i64, in value0: u64, in index1: i32);
leaf_request!(AggGenkeysNew(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_agg_genkeys_new, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(AggGroupUpdateDistCells(index1: i32, flag0: bool, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_agg_group_update_dist_cells, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in index1: i32, in flag0: bool);
leaf_request!(AggGsinkFull(flag0: bool, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_agg_gsink_full, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out flag0: bool);
leaf_request!(AggInputAttno(index1: i32, arg0: *mut c_void), sift_pg_f2exec_agg_input_attno, in arg0: *mut c_void, out index1: i32);
leaf_request!(AggInputInitRel(flag0: bool, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_agg_input_init_rel, in arg0: *mut c_void, in arg1: *mut c_void, in flag0: bool);
leaf_request!(AggJsonArrayLength(oid1: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_agg_json_array_length, in arg0: *mut c_void, in arg1: *mut c_void, out number0: i64, in oid1: u32, out flag0: bool);
leaf_request!(AggJsonArrayLengthRaise(oid1: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_agg_json_array_length_raise, in arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32);
leaf_request!(AggJsonExceptionRaise(oid1: u32, oid2: u32, flag0: bool, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_agg_json_exception_raise, in arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32, in oid2: u32, in flag0: bool);
leaf_request!(AggJsonPayloadMember(oid1: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_agg_json_payload_member, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out arg3: *mut c_void, in oid1: u32, out oid2: u32, out flag0: bool);
leaf_request!(AggLateKeep(oid1: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_agg_late_keep, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in oid1: u32);
leaf_request!(AggOrRangesOf(oid1: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_agg_or_ranges_of, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in oid1: u32, out flag0: bool);
leaf_request!(AggPgexprEvalOne(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_agg_pgexpr_eval_one, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(AggPgexprExec(arg0: *mut c_void), sift_pg_f2exec_agg_pgexpr_exec, in arg0: *mut c_void, out flag0: bool);
leaf_request!(AggPgexprItem(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2scan_agg_pgexpr_item, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void);
leaf_request!(AggPgexprOpen(index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void), sift_pg_f2exec_agg_pgexpr_open, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in index1: i32);
leaf_request!(AggPgexprResetCache(arg0: *mut c_void), sift_pg_f2exec_agg_pgexpr_reset_cache, in arg0: *mut c_void);
leaf_request!(AggPipeGated(flag0: bool, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void), sift_pg_f2exec_agg_pipe_gated, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in flag0: bool);
leaf_request!(AggProjAmExplain(index1: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_agg_proj_am_explain, in arg0: *mut c_void, in arg1: *mut c_void, in index1: i32);
leaf_request!(AggRangeJoinPeriods(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_agg_range_join_periods, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, out flag0: bool, out cost0: f64, out cost1: f64);
leaf_request!(AggRecfnNext(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_agg_recfn_next, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out oid0: u32);
leaf_request!(AggRecfnOpen(value0: u64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_agg_recfn_open, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in value0: u64);
leaf_request!(AggRecfnValues(oid1: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_agg_recfn_values, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in oid1: u32);
leaf_request!(AggRowTestOne, sift_pg_f2exec_agg_row_test_one, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void, in oid1: u32, in oid2: u32, in index1: i32, out flag0: bool);
leaf_request!(AggRowTestsEvalMask(oid1: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_agg_row_tests_eval_mask, in arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32);
leaf_request!(AggRowTestsOpenExec(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_agg_row_tests_open_exec, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void);
leaf_request!(AggScopeRepairReason(flag0: bool, flag1: bool), sift_pg_f2exec_agg_scope_repair_reason, out arg0: *mut c_void, in flag0: bool, in flag1: bool);
leaf_request!(AggSourceEnter(arg0: *mut c_void, arg1: *mut c_void, flag0: bool), sift_pg_f2exec_agg_source_enter, in arg0: *mut c_void, in arg1: *mut c_void, in flag0: bool);
leaf_request!(AggSpecVattCol(index1: i32, index2: i32, oid1: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_agg_spec_vatt_col, in arg0: *mut c_void, out arg1: *mut c_void, in oid1: u32, in index1: i32, in index2: i32);
leaf_request!(AggStarElemPushes(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void), sift_pg_f2exec_agg_star_elem_pushes, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void, out index1: i32, out flag0: bool);
leaf_request!(AggStarOpen(arg0: *mut c_void), sift_pg_f2exec_agg_star_open, in arg0: *mut c_void, out flag0: bool);
leaf_request!(AggStarScanKeys(index1: i32, index2: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_agg_star_scan_keys, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in index1: i32, in index2: i32, out index3: i32);
leaf_request!(AggVecPutDatum(oid1: u32, index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_agg_vec_put_datum, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, out value0: u64, in oid1: u32, in index1: i32, out flag0: bool);
leaf_request!(AggVetBegin(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2scan_agg_vet_begin, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void);
leaf_request!(AggVetFetchTid(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value0: u64), sift_pg_f2exec_agg_vet_fetch_tid, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in value0: u64, out flag0: bool);
leaf_request!(Analyze(arg0: *mut c_void), sift_pg_f2exec_analyze, in arg0: *mut c_void, out flag0: bool);
leaf_request!(BatchIterInit(value0: u64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void), sift_pg_f2exec_batch_iter_init, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in value0: u64, out flag0: bool);
leaf_request!(ClauselistSelectivity(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_clauselist_selectivity, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out cost0: f64);
leaf_request!(ContainVolatileFunctions(arg0: *mut c_void), sift_pg_f2exec_contain_volatile_functions, out arg0: *mut c_void, out flag0: bool);
leaf_request!(CreateExecutorState, sift_pg_f2exec_create_executor_state, out arg0: *mut c_void);
leaf_request!(CreateStandaloneExprContext(flag0: bool), sift_pg_f2exec_create_standalone_expr_context, out arg0: *mut c_void, in flag0: bool);
leaf_request!(CreateTemplateTupleDesc(index1: i32), sift_pg_f2exec_create_template_tuple_desc, out arg0: *mut c_void, in index1: i32);
leaf_request!(CustomPrivate(arg0: *mut c_void), sift_pg_f2exec_custom_private, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, out arg6: *mut c_void, out arg7: *mut c_void, out arg8: *mut c_void);
leaf_request!(DerivedCacheClose(arg0: *mut c_void), sift_pg_f2exec_derived_cache_close, in arg0: *mut c_void);
leaf_request!(DerivedCacheOpen(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void, arg6: *mut c_void), sift_pg_f2exec_derived_cache_open, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void, in arg6: *mut c_void);
leaf_request!(DerivedListMatchesView(oid1: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_derived_list_matches_view, in arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32, out flag0: bool);
leaf_request!(DerivedListOpenQuery(arg0: *mut c_void, arg1: *mut c_void), sift_pg_open_derived_list, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(EcxtScantuple(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_ecxt_scantuple, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(ExecClearTuple(arg0: *mut c_void), sift_pg_exec_clear_tuple, in arg0: *mut c_void);
leaf_request!(ExecDropSingleTupleTableSlot(arg0: *mut c_void), sift_pg_exec_drop_slot, in arg0: *mut c_void);
leaf_request!(ExecEvalExpr(oid0: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_exec_eval_expr, in arg0: *mut c_void, in arg1: *mut c_void, out value0: u64, out oid0: u32, out flag0: bool, out flag1: bool);
leaf_request!(ExecEvalExprSwitchContext(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_exec_eval_expr_switch_context, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out value0: u64, out flag0: bool);
leaf_request!(ExecInitExpr(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_exec_init_expr, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(ExecReScan(arg0: *mut c_void), sift_pg_f2exec_exec_re_scan, in arg0: *mut c_void);
leaf_request!(ExecRtFetch(oid0: u32, oid1: u32, arg0: *mut c_void), sift_pg_f2exec_exec_rt_fetch, out arg0: *mut c_void, out oid0: u32, out oid1: u32, out flag0: bool);
leaf_request!(ExecScan(arg0: *mut c_void), sift_pg_f2exec_exec_scan, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(ExecStoreAllNullTuple(arg0: *mut c_void), sift_pg_f2exec_exec_store_all_null_tuple, out arg0: *mut c_void);
leaf_request!(ExecStoreVirtualTuple(arg0: *mut c_void), sift_pg_f2exec_exec_store_virtual_tuple, out arg0: *mut c_void);
leaf_request!(ExplainPropertyBool(flag0: bool, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_explain_property_bool, in arg0: *mut c_void, in arg1: *mut c_void, in flag0: bool);
leaf_request!(ExplainPropertyInteger(number0: i64, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_explain_property_integer, in arg0: *mut c_void, in arg1: *mut c_void, in number0: i64);
leaf_request!(F2AggDocCacheGet(index1: i32, value0: u64, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_f2_agg_doc_cache_get, out arg0: *mut c_void, in arg1: *mut c_void, in value0: u64, in index1: i32);
leaf_request!(F2AggZoneTests(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_f2_agg_zone_tests, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, out index1: i32);
leaf_request!(F2ScanSetScopeRouter(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_f2_scan_set_scope_router, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in value0: u64);
leaf_request!(F2ScopePlanKeymap(oid1: u32, index1: i32, arg0: *mut c_void), sift_pg_f2exec_f2_scope_plan_keymap, out arg0: *mut c_void, in oid1: u32, in index1: i32);
leaf_request!(F2SFindVarWalk(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_f2s_find_var_walk, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(F2SFreshSnapshot(flag0: bool), sift_pg_f2exec_f2s_fresh_snapshot, out arg0: *mut c_void, in flag0: bool);
leaf_request!(F2SReadMembers(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void), sift_pg_f2exec_f2s_read_members, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void);
leaf_request!(FreeExprContext(arg0: *mut c_void), sift_pg_f2exec_free_expr_context, in arg0: *mut c_void);
leaf_request!(HorizonVacuumReadBegin(index1: i32, index2: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_horizon_vacuum_read_begin, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in index1: i32, in index2: i32, out flag0: bool);
leaf_request!(IndexBeginscan(index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_index_beginscan, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in index1: i32);
leaf_request!(IndexEndscan(arg0: *mut c_void), sift_pg_index_endscan, in arg0: *mut c_void);
leaf_request!(IntKey(oid0: u32, index1: i32, arg0: *mut c_void), sift_pg_f2exec_int_key, out arg0: *mut c_void, out number0: i64, out value0: u64, out oid0: u32, out index1: i32, out flag0: bool);
leaf_request!(IntKey2021(oid1: u32, value0: u64), sift_pg_f2exec_int_key_202_1, out number0: i64, in value0: u64, in oid1: u32);
leaf_request!(KeyValue(value0: u64, arg0: *mut c_void), sift_pg_f2exec_key_value, in arg0: *mut c_void, in value0: u64);
leaf_request!(ListLookupNotnullTautology(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_list_lookup_notnull_tautology, in arg0: *mut c_void, in arg1: *mut c_void, out flag0: bool);
leaf_request!(ListLookupOption(arg0: *mut c_void), sift_pg_f2exec_list_lookup_option, out arg0: *mut c_void);
leaf_request!(ListLookupPredicate(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_list_lookup_predicate, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out arg3: *mut c_void, out flag0: bool);
leaf_request!(ListLookupSimplifyNotnullCoalesce(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_list_lookup_simplify_notnull_coalesce, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(MakeAttrmap(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_make_attrmap, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void);
leaf_request!(MakeNode(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_make_node, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in cost0: f64, in cost1: f64, in cost2: f64);
leaf_request!(MakeSingleTupleTableSlot(arg0: *mut c_void), sift_pg_f2exec_make_single_tuple_table_slot, out arg0: *mut c_void, in flag0: bool);
leaf_request!(Min(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, cost0: f64), sift_pg_f2exec_min, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out cost0: f64, out cost1: f64);
leaf_request!(OuterPlanState(oid0: u32, arg0: *mut c_void), sift_pg_f2exec_outer_plan_state, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, out arg6: *mut c_void, out arg7: *mut c_void, out arg8: *mut c_void, out arg9: *mut c_void, out oid0: u32, out oid1: u32, out oid2: u32, out oid3: u32, out index0: i32, out index1: i32);
leaf_request!(ParPoolWait, sift_pg_f2exec_par_pool_wait,);
leaf_request!(Paramno(index0: i32, arg0: *mut c_void), sift_pg_f2exec_paramno, out arg0: *mut c_void, out index0: i32, out index1: i32, out index2: i32, out flag0: bool);
leaf_request!(PathkeySortop(oid0: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_pathkey_sortop, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out oid0: u32, out oid1: u32, out oid2: u32, out index0: i32, out flag0: bool, out flag1: bool, out flag2: bool);
leaf_request!(PdelLookup(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_pdel_lookup, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(PgCaptureError(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, index0: i32, oid0: u32), sift_pg_f2exec_pg_capture_error, in arg0: *mut c_void, out arg1: *mut c_void, in arg2: *mut c_void, in oid0: u32, in index0: i32);
leaf_request!(PlannerRtFetch(oid0: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_planner_rt_fetch, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out oid0: u32, out index0: i32, out flag0: bool);
leaf_request!(PreaggCostSynopsisReadMeta(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_preagg_cost_synopsis_read_meta, in arg0: *mut c_void, out arg1: *mut c_void, in arg2: *mut c_void, out flag0: bool);
leaf_request!(PreaggDistSpanRead(value0: u64, value1: u64, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_preagg_dist_span_read, out arg0: *mut c_void, in arg1: *mut c_void, in value0: u64, in value1: u64);
leaf_request!(PreaggGranNullsRead(index1: i32, oid1: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_preagg_gran_nulls_read, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in oid1: u32, in index1: i32, out flag0: bool);
leaf_request!(PreaggStoredCanOpen(index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_preagg_stored_can_open, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in index1: i32, out flag0: bool);
leaf_request!(PreaggStoredOpenShared(index1: i32, index2: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_preagg_stored_open_shared, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in index1: i32, in index2: i32);
leaf_request!(ResetExprContext(arg0: *mut c_void), sift_pg_f2exec_reset_expr_context, in arg0: *mut c_void);
leaf_request!(ScanKeyEntryInitialize, sift_pg_f2exec_scan_key_entry_initialize, in arg0: *mut c_void, in value0: u64, in oid1: u32, in oid2: u32, in oid3: u32, in index0: i32, in index1: i32, in index2: i32);
leaf_request!(ScanKeyInit(oid1: u32, value0: u64, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_scan_key_init, in arg0: *mut c_void, in arg1: *mut c_void, in value0: u64, in oid1: u32, out flag0: bool);
leaf_request!(ScopeKeyCode(oid1: u32, arg0: *mut c_void, value0: u64), sift_pg_f2exec_scope_key_code, in arg0: *mut c_void, out number0: i64, in value0: u64, in oid1: u32);
leaf_request!(ScopeKeyDatum(oid1: u32, arg0: *mut c_void, number0: i64), sift_pg_f2exec_scope_key_datum, in arg0: *mut c_void, in number0: i64, out value0: u64, in oid1: u32);
leaf_request!(ScopeSpecs(index1: i32, arg0: *mut c_void), sift_pg_f2exec_scope_specs, out arg0: *mut c_void, in index1: i32);
leaf_request!(Sink(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_sink, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(SlotGetallattrs(arg0: *mut c_void), sift_pg_f2exec_slot_getallattrs, in arg0: *mut c_void);
leaf_request!(SlotGetattr(index1: i32, arg0: *mut c_void), sift_pg_f2exec_slot_getattr, in arg0: *mut c_void, out arg1: *mut c_void, out value0: u64, in index1: i32, out flag0: bool);
leaf_request!(Spec(arg0: *mut c_void), sift_pg_f2exec_spec, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, out arg6: *mut c_void, out arg7: *mut c_void, out arg8: *mut c_void, out arg9: *mut c_void, out value0: u64, out value1: u64, out index0: i32, out index1: i32, out flag0: bool);
leaf_request!(SpoolBudget(index1: i32, arg0: *mut c_void, arg1: *mut c_void, value0: u64), sift_pg_f2exec_spool_budget, out arg0: *mut c_void, in arg1: *mut c_void, in value0: u64, in index1: i32);
leaf_request!(TableBeginscan(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_table_beginscan, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(TableEndscan(arg0: *mut c_void), sift_pg_f2exec_table_endscan, in arg0: *mut c_void);
leaf_request!(TableIndexFetchBegin(arg0: *mut c_void), sift_pg_f2exec_table_index_fetch_begin, out arg0: *mut c_void);
leaf_request!(TableScanGetnextslot(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_table_scan_getnextslot, in arg0: *mut c_void, in arg1: *mut c_void, out flag0: bool);
leaf_request!(TableSlotCreate(arg0: *mut c_void), sift_pg_f2exec_table_slot_create, out arg0: *mut c_void);
leaf_request!(TtsValues(index0: i32, arg0: *mut c_void), sift_pg_f2exec_tts_values, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out index0: i32);
leaf_request!(TupdescFinalize(arg0: *mut c_void), sift_pg_f2exec_tupdesc_finalize, in arg0: *mut c_void);
leaf_request!(TupleDescInitEntry(oid1: u32, index1: i32, index2: i32, arg0: *mut c_void), sift_pg_f2exec_tuple_desc_init_entry, in arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32, in index1: i32, in index2: i32);
leaf_request!(TupleDescInitEntryCollation(oid1: u32, index1: i32, arg0: *mut c_void), sift_pg_f2exec_tuple_desc_init_entry_collation, in arg0: *mut c_void, in oid1: u32, in index1: i32);
leaf_request!(TuplesortBeginHeap(index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void), sift_pg_f2exec_tuplesort_begin_heap, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in index1: i32, in index2: i32);
leaf_request!(TuplesortGettupleslot(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_tuplesort_gettupleslot, in arg0: *mut c_void, in arg1: *mut c_void, out flag0: bool);
leaf_request!(TuplesortPerformsort(arg0: *mut c_void), sift_pg_tuplesort_perform, in arg0: *mut c_void);
leaf_request!(TuplesortPuttupleslot(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_tuplesort_puttupleslot, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(TuplesortSetBound(arg0: *mut c_void, number0: i64), sift_pg_f2exec_tuplesort_set_bound, in arg0: *mut c_void, in number0: i64);
leaf_request!(TuplestoreBeginHeap, sift_pg_f2exec_tuplestore_begin_heap, out arg0: *mut c_void);
leaf_request!(TuplestorePutvalues(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_tuplestore_putvalues, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void);
leaf_request!(TwoFoldDirectInputs(index1: i32, arg0: *mut c_void), sift_pg_f2exec_two_fold_direct_inputs, out arg0: *mut c_void, in index1: i32);
leaf_request!(TwoFoldNew(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void), sift_pg_f2exec_two_fold_new, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void);
leaf_request!(TwoHashProbe(index1: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_two_hash_probe, out arg0: *mut c_void, in arg1: *mut c_void, in index1: i32);
leaf_request!(TwoPreaggSortStored(arg0: *mut c_void), sift_pg_f2exec_two_preagg_sort_stored, in arg0: *mut c_void);
leaf_request!(UnEmitLateRow, sift_pg_f2exec_un_emit_late_row, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in oid1: u32, in index1: i32, in index2: i32);
leaf_request!(UnMonthColumn(index1: i32, oid1: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void), sift_pg_f2exec_un_month_column, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, out arg4: *mut c_void, in oid1: u32, in index1: i32);
leaf_request!(UnPairsNew(index1: i32, index2: i32, oid1: u32, arg0: *mut c_void), sift_pg_f2exec_un_pairs_new, out arg0: *mut c_void, in oid1: u32, in index1: i32, in index2: i32);
leaf_request!(UnSetup(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_un_setup, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void);
leaf_request!(VxOutInit(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_vx_out_init, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(AggFoldsOverflow(oid0: u32, arg0: *mut c_void), sift_pg_f2exec_agg_folds_overflow, out arg0: *mut c_void, out oid0: u32, out oid1: u32, out flag0: bool, out flag1: bool, out flag2: bool);
leaf_request!(AggMemberPath(flag0: bool, arg0: *mut c_void), sift_pg_f2exec_agg_member_path, out arg0: *mut c_void, out arg1: *mut c_void, out index0: i32, out flag0: bool);
leaf_request!(AggRecfnNew(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_agg_recfn_new, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(AggScopeExprGrain(oid0: u32, arg0: *mut c_void), sift_pg_f2exec_agg_scope_expr_grain, in arg0: *mut c_void, out oid0: u32);
leaf_request!(AggScopeInputLayout(index1: i32, index2: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_agg_scope_input_layout, in arg0: *mut c_void, in arg1: *mut c_void, in index1: i32, in index2: i32);
leaf_request!(AggScopePartsKept(index1: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_agg_scope_parts_kept, out arg0: *mut c_void, in arg1: *mut c_void, in index1: i32);
leaf_request!(AggScopeShow(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_agg_scope_show, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void);
leaf_request!(AggScopeSpecUnpack(arg0: *mut c_void), sift_pg_f2exec_agg_scope_spec_unpack, out arg0: *mut c_void);
leaf_request!(AggSpecUnpack(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_agg_spec_unpack, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(AggUniqueColumn(oid1: u32, oid2: u32, index1: i32), sift_pg_f2exec_agg_unique_column, in oid1: u32, in oid2: u32, in index1: i32, out flag0: bool);
leaf_request!(BufferIsValid(index1: i32), sift_pg_f2exec_buffer_is_valid, in index1: i32);
leaf_request!(CscanRescan(arg0: *mut c_void), sift_pg_f2exec_cscan_rescan, in arg0: *mut c_void);
leaf_request!(Css(arg0: *mut c_void), sift_pg_f2exec_css, out arg0: *mut c_void, out arg1: *mut c_void, out index0: i32, out flag0: bool);
leaf_request!(CustomPs(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_custom_ps, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(Entity(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_entity, in arg0: *mut c_void, in arg1: *mut c_void, out arg2: *mut c_void, in arg3: *mut c_void);
leaf_request!(ExecCopySlot(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_exec_copy_slot, in arg0: *mut c_void, in arg1: *mut c_void, in flag0: bool);
leaf_request!(ExecEndNode(arg0: *mut c_void), sift_pg_f2exec_exec_end_node, in arg0: *mut c_void);
leaf_request!(ExecGetResultType(arg0: *mut c_void), sift_pg_f2exec_exec_get_result_type, out arg0: *mut c_void, out index1: i32);
leaf_request!(ExecProcNode(arg0: *mut c_void), sift_pg_f2exec_exec_proc_node, out arg0: *mut c_void, out flag0: bool);
leaf_request!(ExplainPropertyUinteger(value0: u64, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_explain_property_uinteger, in arg0: *mut c_void, in arg1: *mut c_void, in value0: u64);
leaf_request!(FreeTupleDesc(arg0: *mut c_void), sift_pg_f2exec_free_tuple_desc, in arg0: *mut c_void);
leaf_request!(KeymapForget(arg0: *mut c_void), sift_pg_f2exec_keymap_forget, in arg0: *mut c_void);
leaf_request!(KeymapType(oid1: u32), sift_pg_f2exec_keymap_type, in oid1: u32, out flag0: bool);
leaf_request!(LeafCExprMut(arg0: *mut c_void), sift_pg_f2exec_leaf_c_expr_mut, out arg0: *mut c_void, out arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in index0: i32, out flag0: bool, out flag1: bool);
leaf_request!(LimitOr(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_limit_or, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, out value0: u64, out oid0: u32, out oid1: u32, out oid2: u32, out oid3: u32, out oid4: u32, out index0: i32, out flag0: bool, out flag1: bool, out flag2: bool, out flag3: bool, out flag4: bool, out cost0: f64, out cost1: f64, out cost2: f64, out cost3: f64);
leaf_request!(ListNth(oid0: u32, index0: i32, arg0: *mut c_void), sift_pg_f2exec_list_nth, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, out oid0: u32, out oid1: u32, out oid2: u32, out oid3: u32, out index0: i32, out flag0: bool, out flag1: bool);
leaf_request!(PgTry(index1: i32, flag0: bool, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_pg_try, out arg0: *mut c_void, in arg1: *mut c_void, in index1: i32, in flag0: bool);
leaf_request!(ScopeXsCount(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_scope_xs_count, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(ScopeXsExplain(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_scope_xs_explain, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(SetCoversI64(oid1: u32, number0: i64, number1: i64, arg0: *mut c_void), sift_pg_f2exec_set_covers_i64, in arg0: *mut c_void, in number0: i64, in number1: i64, in oid1: u32, out flag0: bool);
leaf_request!(Strcmp(arg0: *mut c_void), sift_pg_f2exec_strcmp, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out flag0: bool, out flag1: bool);
leaf_request!(TuplestoreEnd(arg0: *mut c_void), sift_pg_f2exec_tuplestore_end, in arg0: *mut c_void);
leaf_request!(TuplestoreGettupleslot(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_tuplestore_gettupleslot, in arg0: *mut c_void, in arg1: *mut c_void, out flag0: bool);
