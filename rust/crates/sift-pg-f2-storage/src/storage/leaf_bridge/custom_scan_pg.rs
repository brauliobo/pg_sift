use super::F2AggLeafArgs;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
mod bindings_1;
use bindings_1::*;
mod bindings_2;
use bindings_2::*;
mod bindings_3;
use bindings_3::*;
mod bindings_4;
use bindings_4::*;
sift_pg_base::pg_leaf_calls! {
    fn invoke(op, a: F2AggLeafArgs, err) match (op, a.w[0], a.s[0]);
        (200, 0, _) => sift_pg_f2exec_limit_or(p[0] out, p[1] out, p[2] out, p[3] out, p[4] out, p[5] out, u[0] out, w[0] out, w[1] out, w[2] out, w[3] out, w[4] out, s[0] out, b[0] out, b[1] out, b[2] out, b[3] out, b[4] out, f[0] out, f[1] out, f[2] out, f[3] out),
        (200, 1, _) => sift_pg_f2exec_pathkey_sortop(p[0] out, p[1] out, p[2] out, w[0] out, w[1] out, w[2] out, s[0] out, b[0] out, b[1] out, b[2] out),
        (200, 2, _) => sift_pg_f2exec_make_node(p[0], p[1], p[2], f[0], f[1], f[2]),
        (200, 3, _) => sift_pg_f2exec_scan_key_entry_initialize(p[0], u[0], w[1], w[2], w[3], s[0], s[1], s[2]),
        (200, 4, _) => sift_pg_f2exec_clauselist_selectivity(p[0], p[1], p[2], f[0] out),
        (200, 5, _) => sift_pg_f2exec_min(p[0], p[1], p[2], f[0] out, f[1] out),
        (200, 6, _) => sift_pg_f2exec_contain_volatile_functions(p[0] out, b[0] out),
        (200, 7, _) => sift_pg_f2exec_planner_rt_fetch(p[0] out, p[1] out, p[2] out, p[3] out, w[0] out, s[0] out, b[0] out),
        (200, 8, _) => sift_pg_f2exec_custom_private(p[0] out, p[1] out, p[2] out, p[3] out, p[4] out, p[5] out, p[6] out, p[7] out, p[8] out),
        (200, 9, 0) => sift_pg_f2exec_table_beginscan(p[0] out, p[1]),
        (200, 9, 1) => sift_pg_f2exec_table_scan_getnextslot(p[0], p[1], b[0] out),
        (200, 9, 2) => sift_pg_f2exec_table_endscan(p[0]),
        (200, 9, 3) => sift_pg_f2exec_table_index_fetch_begin(p[0] out),
        (200, 9, 4) => sift_pg_f2exec_table_index_fetch_end(p[0]),
        (200, 9, 5) => sift_pg_f2exec_agg_vet_fetch_tid(p[0], p[1], p[2], u[0], b[0] out),
        (200, 9, 6) => sift_pg_f2exec_agg_source_enter(p[0], p[1], b[0]),
        (200, 9, 7) => sift_pg_f2exec_cscan_rescan(p[0]),
        (200, 9, 8) => sift_pg_f2exec_tuplesort_begin_heap(p[0] out, p[1], p[2], p[3], p[4], s[1], s[2]),
        (200, 9, 9) => sift_pg_f2exec_tuplesort_set_bound(p[0], i[0]),
        (200, 9, 10) => sift_pg_f2exec_tuplesort_puttupleslot(p[0], p[1]),
        (200, 9, 11) => sift_pg_f2exec_tuplesort_performsort(p[0]),
        (200, 9, 12) => sift_pg_f2exec_tuplesort_gettupleslot(p[0], p[1], b[0] out),
        (200, 9, 13) => sift_pg_f2exec_tuplesort_end(p[0]),
        (200, 9, 14) => sift_pg_f2exec_table_slot_create(p[0] out),
        (200, 9, 15) => sift_pg_f2exec_make_single_tuple_table_slot(p[0] out, b[0]),
        (200, 9, 16) => sift_pg_f2exec_exec_drop_single_tuple_table_slot(p[0]),
        (200, 9, 17) => sift_pg_f2exec_exec_copy_slot(p[0], p[1], b[0]),
        (200, 9, 18) => sift_pg_f2exec_tts_ops(p[0], p[1], b[0] out),
        (200, 9, 19) => sift_pg_f2exec_exec_qual(p[0], p[1], b[0] out),
        (200, 9, 20) => sift_pg_f2exec_reset_expr_context(p[0]),
        (200, 9, 21) => sift_pg_f2exec_ecxt_scantuple(p[0], p[1]),
        (200, 9, 22) => sift_pg_f2exec_exec_clear_tuple(p[0]),
        (200, 9, 23) => sift_pg_f2exec_exec_store_virtual_tuple(p[0] out),
        (200, 9, 24) => sift_pg_f2exec_exec_store_all_null_tuple(p[0] out),
        (200, 9, 25) => sift_pg_f2exec_buffer_is_valid(s[1]),
        (200, 9, _) => sift_pg_f2exec_agg_proj_am_explain(p[0], p[1], s[1]),
        (200, 10, 0) => sift_pg_f2exec_explain_property_text(p[0], p[1], p[2]),
        (200, 10, 1) => sift_pg_f2exec_explain_property_bool(p[0], p[1], b[0]),
        (200, 10, 2) => sift_pg_f2exec_explain_property_integer(p[0], p[1], i[0]),
        (200, 10, 3) => sift_pg_f2exec_explain_property_uinteger(p[0], p[1], u[0]),
        (200, 10, _) => sift_pg_f2exec_analyze(p[0], b[0] out),
        (200, _, _) => sift_pg_f2exec_custom_private_200_11(p[0] out, p[1] out, p[2] out, p[3] out, p[4] out, p[5] out, p[6] out, p[7] out, p[8] out),
        (201, 0, _) => sift_pg_f2exec_spec(p[0] out, p[1] out, p[2] out, p[3] out, p[4] out, p[5] out, p[6] out, p[7] out, p[8] out, p[9] out, u[0] out, u[1] out, s[0] out, s[1] out, b[0] out),
        (201, 1, _) => sift_pg_f2exec_entity(p[0], p[1], p[2] out, p[3]),
        (201, 2, 0) => sift_pg_f2exec_pg_try(p[0] out, p[1], s[1], b[0]),
        (201, 2, 1) => sift_pg_f2exec_exec_proc_node(p[0] out, b[0] out),
        (201, 2, 2) => sift_pg_f2exec_exec_re_scan(p[0]),
        (201, 2, 3) => sift_pg_f2exec_exec_end_node(p[0]),
        (201, 2, 4) => sift_pg_f2exec_exec_init_expr(p[0] out, p[1]),
        (201, 2, 5) => sift_pg_f2exec_exec_eval_expr_switch_context(p[0], p[1], p[2], u[0] out, b[0] out),
        (201, 2, 6) => sift_pg_f2exec_exec_get_result_type(p[0] out, s[1] out),
        (201, 2, 7) => sift_pg_f2exec_slot_getattr(p[0], p[1] out, u[0] out, s[1], b[0] out),
        (201, 2, 8) => sift_pg_f2exec_slot_getallattrs(p[0]),
        (201, 2, 9) => sift_pg_f2exec_create_template_tuple_desc(p[0] out, s[1]),
        (201, 2, 10) => sift_pg_f2exec_tuple_desc_init_entry(p[0], p[1], w[1], s[1], s[2]),
        (201, 2, 11) => sift_pg_f2exec_tuple_desc_init_entry_collation(p[0], w[1], s[1]),
        (201, 2, 12) => sift_pg_f2exec_tupdesc_finalize(p[0]),
        (201, 2, 13) => sift_pg_f2exec_free_tuple_desc(p[0]),
        (201, 2, 14) => sift_pg_f2exec_create_standalone_expr_context(p[0] out, b[0]),
        (201, 2, 15) => sift_pg_f2exec_free_expr_context(p[0]),
        (201, 2, 16) => sift_pg_f2exec_tuplestore_begin_heap(p[0] out),
        (201, 2, 17) => sift_pg_f2exec_tuplestore_putvalues(p[0], p[1], p[2], p[3]),
        (201, 2, 18) => sift_pg_f2exec_tuplestore_gettupleslot(p[0], p[1], b[0] out),
        (201, 2, 19) => sift_pg_f2exec_tuplestore_end(p[0]),
        (201, 2, 20) => sift_pg_f2exec_exec_scan(p[0] out, p[1]),
        (201, 2, _) => sift_pg_f2exec_tts_values(p[0] out, p[1] out, p[2] out, s[0] out),
        (201, 3, 0) => sift_pg_f2exec_agg_scope_parts_kept(p[0] out, p[1], s[1]),
        (201, 3, 1) => sift_pg_f2exec_agg_scope_spec_unpack(p[0] out),
        (201, 3, 2) => sift_pg_f2exec_agg_scope_expr_grain(p[0], w[0] out),
        (201, 3, 3) => sift_pg_f2exec_agg_scope_input_layout(p[0], p[1], s[1], s[2]),
        (201, 3, 4) => sift_pg_f2exec_agg_spec_unpack(p[0] out, p[1]),
        (201, 3, 5) => sift_pg_f2exec_f2_scope_plan_keymap(p[0] out, w[1], s[1]),
        (201, 3, 6) => sift_pg_f2exec_keymap_type(w[1], b[0] out),
        (201, 3, 7) => sift_pg_f2exec_keymap_forget(p[0]),
        (201, 3, 8) => sift_pg_f2exec_scope_xs_count(p[0], p[1]),
        (201, 3, 9) => sift_pg_f2exec_scope_xs_explain(p[0], p[1]),
        (201, 3, 10) => sift_pg_f2exec_agg_scope_show(p[0], p[1], p[2], p[3]),
        (201, 3, 11) => sift_pg_f2exec_agg_scope_repair_reason(p[0] out, b[0], b[1]),
        (201, 3, 12) => sift_pg_f2exec_agg_scope_const_lists_equal(p[0], p[1], b[0] out),
        (201, 3, 13) => sift_pg_f2exec_scope_key_code(p[0], i[0] out, u[0], w[1]),
        (201, 3, 14) => sift_pg_f2exec_scope_key_datum(p[0], i[0], u[0] out, w[1]),
        (201, 3, 15) => sift_pg_f2exec_es_snapshot(p[0], b[0] out),
        (201, 3, 16) => sift_pg_f2exec_f2s_find_var_walk(p[0], p[1]),
        (201, 3, _) => sift_pg_f2exec_custom_ps(p[0], p[1]),
        (201, 4, 0) => sift_pg_f2exec_members_cubes(p[0], p[1], p[2], p[3], i[1], i[2], w[1], b[0], b[1]),
        (201, 4, 1) => sift_pg_f2exec_member_cube(p[0], p[1], i[0], i[1], i[2], b[0] out, b[1]),
        (201, 4, 2) => sift_pg_f2exec_added_cube(p[0], p[1], i[0], i[1], i[2], b[0] out, b[1]),
        (201, 4, 3) => sift_pg_f2exec_part_dirty(p[0], i[0], b[0] out),
        (201, 4, 4) => sift_pg_f2exec_dead_count(p[0], p[1], w[0] out, w[1]),
        (201, 4, 5) => sift_pg_f2exec_dead_rows(p[0], p[1], p[2], w[1]),
        (201, 4, 6) => sift_pg_f2exec_f2s_key_runs(p[0] out, i[0], w[0] out),
        (201, 4, 7) => sift_pg_f2exec_f2s_rowset_member_sink(p[0], p[1], i[0], i[1], i[2], w[1], b[0], b[1]),
        (201, 4, 8) => sift_pg_f2exec_slc_read_header(p[0], p[1], p[2], b[0] out),
        (201, 4, 9) => sift_pg_f2exec_slc_read_dict(p[0], p[1], p[2], p[3]),
        (201, 4, 10) => sift_pg_f2exec_slc_read_key(p[0], p[1], p[2], i[0], w[0] out, b[0] out),
        (201, 4, 11) => sift_pg_f2exec_scope_bytes_read(p[0], p[1], i[0], w[1]),
        (201, 4, 12) => sift_pg_f2exec_f2_scope_close(p[0]),
        (201, 4, 13) => sift_pg_f2exec_f2_scope_need(p[0], p[1] out),
        (201, 4, 14) => sift_pg_f2exec_f2_scope_rings(p[0], i[0], w[0] out, b[0] out),
        (201, 4, 15) => sift_pg_f2exec_scope_legs(p[1], p[2], p[3], i[0], b[0] out),
        (201, 4, 16) => sift_pg_f2exec_agg_route_keys(p[1], p[2], p[3], i[0], w[0] out, w[1]),
        (201, 4, 17) => sift_pg_f2exec_f2_scope_open_plan(p[0] out, p[1], p[2], i[0], i[1], i[2], w[1], b[0], b[1]),
        (201, 4, _) => sift_pg_f2exec_f2_scope_open_storage(p[0] out, p[1], p[2], i[0], w[1]),
        (201, _, 0) => sift_pg_f2exec_f2s_readiness(p[0], p[1], i[0] out),
        (201, _, 1) => sift_pg_f2exec_f2s_storage_cfg(p[0], p[1], p[2], p[3], s[1]),
        (201, _, 2) => sift_pg_f2exec_f2s_lists_possible(p[0], p[1], b[0] out),
        (201, _, 3) => sift_pg_f2exec_f2s_list_value_leaf(p[0], s[1], b[0] out),
        (201, _, 4) => sift_pg_f2exec_f2_scope_excl_ok(p[0], s[1], s[2], b[0] out),
        (201, _, 5) => sift_pg_f2exec_two_payload_equal(p[0], i[0], s[1], s[2], b[0] out),
        (201, _, 6) => sift_pg_f2exec_f2s_key_members(p[0], p[1], i[0] out),
        (201, _, 7) => sift_pg_f2exec_horizon_vacuum_read_begin(p[0], p[1], p[2], s[1], s[2], b[0] out),
        (201, _, 8) => sift_pg_f2exec_two_hash_probe(p[0] out, p[1], s[1]),
        (201, _, 9) => sift_pg_f2exec_agg_group_update_dist_cells(p[0], p[1], p[2], p[3], s[1], b[0]),
        (201, _, 10) => sift_pg_f2exec_agg_vec_put_datum(p[0], p[1], p[2], p[3], u[0] out, w[1], s[1], b[0] out),
        (201, _, 11) => sift_pg_f2exec_make_attrmap(p[0] out, p[1], p[2]),
        (201, _, 12) => sift_pg_f2exec_f2s_fresh_snapshot(p[0] out, b[0]),
        (201, _, 13) => sift_pg_f2exec_scope_specs(p[0] out, s[1]),
        (201, _, 14) => sift_pg_f2exec_f2s_read_members(p[0], p[1], p[2], p[3], p[4], p[5]),
        (201, _, 15) => sift_pg_f2exec_spool_budget(p[0] out, p[1], u[0], s[1]),
        (201, _, 16) => sift_pg_f2exec_scan_key_init(p[0], p[1], u[0], w[1], b[0] out),
        (201, _, 17) => sift_pg_f2exec_index_beginscan(p[0] out, p[1], p[2], s[1]),
        (201, _, _) => sift_pg_f2exec_index_endscan(p[0]),
        (202, 0, 0) => sift_pg_f2exec_agg_range_join_periods(p[0], p[1], p[2], p[3], b[0] out, f[0] out, f[1] out),
        (202, 0, 1) => sift_pg_f2exec_agg_input_init_rel(p[0], p[1], b[0]),
        (202, 0, 2) => sift_pg_f2exec_agg_bounds_of(p[0], p[1], p[2], w[1], s[1] out),
        (202, 0, 3) => sift_pg_f2exec_agg_or_ranges_of(p[0], p[1], p[2], w[1], b[0] out),
        (202, 0, 4) => sift_pg_f2exec_agg_input_attno(p[0], s[1] out),
        (202, 0, 5) => sift_pg_f2exec_preagg_cost_synopsis_read_meta(p[0], p[1] out, p[2], b[0] out),
        (202, 0, 6) => sift_pg_f2exec_list_lookup_predicate(p[0], p[1], p[2], p[3] out, b[0] out),
        (202, 0, 7) => sift_pg_f2exec_list_lookup_simplify_notnull_coalesce(p[0] out, p[1]),
        (202, 0, 8) => sift_pg_f2exec_list_lookup_notnull_tautology(p[0], p[1], b[0] out),
        (202, 0, 9) => sift_pg_f2exec_list_lookup_option(p[0] out),
        (202, 0, 10) => sift_pg_f2exec_derived_cache_open(p[0] out, p[1], p[2], p[3], p[4], p[5], p[6]),
        (202, 0, 11) => sift_pg_f2exec_derived_cache_close(p[0]),
        (202, 0, 12) => sift_pg_f2exec_derived_list_matches_view(p[0], p[1], w[1], b[0] out),
        (202, 0, 13) => sift_pg_f2exec_two_preagg_sort_stored(p[0]),
        (202, 0, 14) => sift_pg_f2exec_par_pool_wait(),
        (202, 0, 15) => sift_pg_f2exec_preagg_stored_open_shared(p[0] out, p[1], p[2], p[3], s[1], s[2]),
        (202, 0, 16) => sift_pg_f2exec_preagg_stored_can_open(p[0], p[1], p[2], p[3], s[1], b[0] out),
        (202, 0, 18) => sift_pg_f2exec_derived_list_open_query(p[0] out, p[1]),
        (202, 0, 19) => sift_pg_f2exec_preagg_gran_nulls_read(p[0], p[1], p[2], w[1], s[1], b[0] out),
        (202, 0, 20) => sift_pg_f2exec_preagg_dist_span_read(p[0] out, p[1], u[0], u[1]),
        (202, 0, 21) => sift_pg_f2exec_preagg_gran_read_projected_owned(p[0], p[1], p[2], p[3], w[1], s[1]),
        (202, 0, 22) => sift_pg_f2exec_preagg_stored_close(p[0]),
        (202, 0, 23) => sift_pg_f2exec_preagg_stored_close_list(p[0]),
        (202, 0, 24) => sift_pg_f2exec_derived_list_close(p[0]),
        (202, 0, 25) => sift_pg_f2exec_derived_list_unlock(p[0]),
        (202, 0, 26) => sift_pg_f2exec_derived_list_release(p[0]),
        (202, 0, 27) => sift_pg_f2exec_derived_list_load_deps(p[0]),
        (202, 0, 28) => sift_pg_f2exec_derived_list_mvcc_bypass(p[0], p[1], b[0] out),
        (202, 0, 29) => sift_pg_f2exec_agg_star_open_raw(p[0], p[1]),
        (202, 0, 30) => sift_pg_f2exec_agg_star_next_raw(p[0], b[0] out),
        (202, 0, _) => sift_pg_f2exec_agg_star_attach(p[0], p[1]),
        (202, 1, 0) => sift_pg_f2exec_outer_plan_state(p[0] out, p[1] out, p[2] out, p[3] out, p[4] out, p[5] out, p[6] out, p[7] out, p[8] out, p[9] out, w[0] out, w[1] out, w[2] out, w[3] out, s[0] out, s[1] out),
        (202, 1, 1) => sift_pg_f2exec_exec_rt_fetch(p[0] out, w[0] out, w[1] out, b[0] out),
        (202, 1, 2) => sift_pg_f2exec_paramno(p[0] out, s[0] out, s[1] out, s[2] out, b[0] out),
        (202, 1, 3) => sift_pg_f2exec_int_key(p[0] out, i[0] out, u[0] out, w[0] out, s[1] out, b[0] out),
        (202, 1, _) => sift_pg_f2exec_int_key_202_1(i[0] out, u[0], w[1]),
        (202, _, 0) => sift_pg_f2exec_agg_pgexpr_exec(p[0], b[0] out),
        (202, _, 1) => sift_pg_f2exec_agg_pgexpr_item(p[0], p[1], p[2]),
        (202, _, 2) => sift_pg_f2exec_agg_pgexpr_reset_cache(p[0]),
        (202, _, 3) => sift_pg_f2exec_agg_pgexpr_open(p[0] out, p[1], p[2], p[3], p[4], s[1]),
        (202, _, 4) => sift_pg_f2exec_agg_pgexpr_eval_one(p[0], p[1]),
        (202, _, 5) => sift_pg_f2exec_agg_folds_overflow(p[0] out, w[0] out, w[1] out, b[0] out, b[1] out, b[2] out),
        (202, _, _) => sift_pg_f2exec_set_covers_i64(p[0], i[0], i[1], w[1], b[0] out),
        (203, 0, 0) => sift_pg_f2exec_agg_star_scan_keys(p[0] out, p[1], p[2], s[1], s[2], s[3] out),
        (203, 0, 1) => sift_pg_f2exec_sink(p[0], p[1]),
        (203, 0, 2) => sift_pg_f2exec_agg_vet_begin(p[0], p[1], p[2], p[3]),
        (203, 0, 3) => sift_pg_f2exec_agg_bq_open(p[0] out, p[1], p[2], p[3]),
        (203, 0, 4) => sift_pg_f2exec_agg_bq_filter(p[0], p[1]),
        (203, 0, 5) => sift_pg_f2exec_agg_elem_eval(p[0], p[1], p[2], p[3], w[1], w[2]),
        (203, 0, 6) => sift_pg_f2exec_agg_elem_col_vec(p[0], p[1], p[2], p[3], p[4] out, w[1], w[2], s[1]),
        (203, 0, 7) => sift_pg_f2exec_f2_agg_zone_tests(p[0] out, p[1], p[2], p[3], s[1] out),
        (203, 0, 8) => sift_pg_f2exec_un_setup(p[0], p[1], p[2], p[3]),
        (203, 0, 9) => sift_pg_f2exec_un_emit_pairs(p[0], p[1], p[2], w[1]),
        (203, 0, 10) => sift_pg_f2exec_un_pair_buf_flush(p[0], p[1], p[2]),
        (203, 0, 11) => sift_pg_f2exec_un_pair_buf_push(p[0], p[1], p[2], p[3], w[1], w[2]),
        (203, 0, 12) => sift_pg_f2exec_un_emit_chunk_batched(p[0], p[1], p[2], p[3], p[4], p[5], w[0] out, w[1], w[2]),
        (203, 0, 13) => sift_pg_f2exec_un_month_column(p[0], p[1], p[2], p[3], p[4] out, w[1], s[1]),
        (203, 0, 14) => sift_pg_f2exec_un_pairs_new(p[0] out, w[1], s[1], s[2]),
        (203, 0, 15) => sift_pg_f2exec_create_executor_state(p[0] out),
        (203, 0, 16) => sift_pg_f2exec_free_executor_state(p[0]),
        (203, 0, 17) => sift_pg_f2exec_agg_exec_context(p[0] out),
        (203, 0, 18) => sift_pg_f2exec_agg_recfn_new(p[0] out, p[1]),
        (203, 0, 19) => sift_pg_f2exec_exec_prepare_expr(p[0] out, p[1]),
        (203, 0, 20) => sift_pg_f2exec_agg_late_probe_open(p[0] out, p[1], p[2], p[3]),
        (203, 0, 21) => sift_pg_f2exec_agg_recfn_free(p[0]),
        (203, 0, 22) => sift_pg_f2exec_agg_row_tests_open_exec(p[0], p[1], p[2]),
        (203, 0, 23) => sift_pg_f2exec_agg_row_tests_eval_mask(p[0], p[1], w[1]),
        (203, 0, 24) => sift_pg_f2exec_vx_out_init(p[0], p[1]),
        (203, 0, 25) => sift_pg_f2exec_pdel_lookup(p[0] out, p[1]),
        (203, 0, 26) => sift_pg_f2exec_agg_spec_vatt_col(p[0], p[1] out, w[1], s[1], s[2]),
        (203, 0, 28) => sift_pg_f2exec_f2_agg_doc_cache_get(p[0] out, p[1], u[0], s[1]),
        (203, 0, 29) => sift_pg_f2exec_agg_json_payload_member(p[0], p[1], p[2], p[3] out, w[1], w[2] out, b[0] out),
        (203, 0, 30) => sift_pg_f2exec_agg_json_array_length(p[0], p[1], i[0] out, w[1], b[0] out),
        (203, 0, 31) => sift_pg_f2exec_agg_json_array_length_raise(p[0], p[1], w[1]),
        (203, 0, 32) => sift_pg_f2exec_agg_vec_datum(p[0], u[0] out, w[1], w[2], b[0] out),
        (203, 0, 33) => sift_pg_f2exec_agg_recfn_open(p[0], p[1], p[2], u[0]),
        (203, 0, 34) => sift_pg_f2exec_agg_recfn_next(p[0], p[1], p[2], w[0] out),
        (203, 0, 35) => sift_pg_f2exec_agg_late_keep(p[0] out, p[1], p[2], w[1]),
        (203, 0, 36) => sift_pg_f2exec_un_emit_late_row(p[0], p[1], p[2], p[3], p[4], w[1], s[1], s[2]),
        (203, 0, 37) => sift_pg_f2exec_agg_recfn_values(p[0], p[1], p[2], p[3], w[1]),
        (203, 0, 38) => sift_pg_f2exec_agg_row_test_one(p[0], p[1], p[2], p[3], p[4], p[5], w[1], w[2], s[1], b[0] out),
        (203, 0, 39) => sift_pg_f2exec_key_value(p[0], u[0]),
        (203, 0, 40) => sift_pg_f2exec_agg_elem_leaf_pred(p[0], p[1], p[2], p[3], s[1] out),
        (203, 0, 41) => sift_pg_f2exec_agg_star_elem_pushes(p[0] out, p[1], p[2], p[3], p[4], p[5], s[1] out, b[0] out),
        (203, 0, 42) => sift_pg_f2exec_par_unnest_new(p[0] out, p[1], p[2], w[1], s[1], s[2], s[3], b[0]),
        (203, 0, 43) => sift_pg_f2exec_agg_gsink_new(p[0] out, p[1], u[0], s[1]),
        (203, 0, 44) => sift_pg_f2exec_par_arenas_create(p[0] out, u[0], s[1]),
        (203, 0, 45) => sift_pg_f2exec_agg_gsink_full(p[0], p[1], p[2], b[0] out),
        (203, 0, _) => sift_pg_f2exec_f2_scan_set_scope_router(p[0], p[1], p[2], p[3], p[4], u[0]),
        (203, 1, _) => sift_pg_f2exec_agg_pipe_gated(p[0], p[1], p[2], p[3], p[4], b[0]),
        (203, 2, _) => sift_pg_f2exec_exec_eval_expr(p[0], p[1], u[0] out, w[0] out, b[0] out, b[1] out),
        (203, 3, 1) => sift_pg_f2exec_agg_json_exception_raise(p[0], p[1], w[1], w[2], b[0]),
        (203, 3, 2) => sift_pg_f2exec_agg_json_float_int(i[0] out, w[1], s[1] out, f[0]),
        (203, 3, 3) => sift_pg_f2exec_agg_json_float_int_203_3(w[1], s[1] out, f[0]),
        (203, 3, _) => sift_pg_f2exec_agg_json_exception_read(p[0], p[1], p[2] out, i[0] out, w[1], w[2], w[3] out, s[1] out, s[2], b[0], f[0] out),
        (203, _, _) => sift_pg_f2exec_agg_member_path(p[0] out, p[1] out, s[0] out, b[0] out),
        (204, 0, _) => sift_pg_f2exec_leaf_c_expr_mut(p[0] out, p[1] out, p[2], p[3], p[4], s[0], b[0] out, b[1] out),
        (204, 1, _) => sift_pg_f2exec_list_nth(p[0] out, p[1] out, p[2] out, p[3] out, p[4] out, p[5] out, w[0] out, w[1] out, w[2] out, w[3] out, s[0] out, b[0] out, b[1] out),
        (204, 2, _) => sift_pg_f2exec_strcmp(p[0] out, p[1] out, p[2] out, b[0] out, b[1] out),
        (204, 3, _) => sift_pg_f2exec_css(p[0] out, p[1] out, s[0] out, b[0] out),
        (204, _, 0) => sift_pg_f2exec_agg_unique_column(w[1], w[2], s[1], b[0] out),
        (204, _, 1) => sift_pg_f2exec_two_fold_direct_inputs(p[0] out, s[1]),
        (204, _, 2) => sift_pg_f2exec_two_fold_new(p[0] out, p[1], p[2], p[3], p[4]),
        (204, _, 3) => sift_pg_f2exec_agg_genkeys_new(p[0] out, p[1]),
        (204, _, 4) => sift_pg_f2exec_agg_genkeys_intern(p[0], i[0] out, u[0], s[1]),
        (204, _, 5) => sift_pg_f2exec_batch_iter_init(p[0] out, p[1], p[2], p[3], p[4], u[0], b[0] out),
        (204, _, _) => sift_pg_f2exec_agg_star_open(p[0], b[0] out),
        (205, _, _) => sift_pg_f2exec_pg_capture_error(p[0], p[1] out, p[2], w[0], s[0]),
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
leaf_request!(AggPgexprItem(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2exec_agg_pgexpr_item, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void);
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
leaf_request!(AggVecDatum(oid1: u32, oid2: u32, arg0: *mut c_void), sift_pg_f2exec_agg_vec_datum, in arg0: *mut c_void, out value0: u64, in oid1: u32, in oid2: u32, out flag0: bool);
leaf_request!(AggVecPutDatum(oid1: u32, index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_agg_vec_put_datum, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, out value0: u64, in oid1: u32, in index1: i32, out flag0: bool);
leaf_request!(AggVetBegin(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2exec_agg_vet_begin, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void);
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
leaf_request!(DerivedListOpenQuery(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_derived_list_open_query, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(EcxtScantuple(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2exec_ecxt_scantuple, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(ExecClearTuple(arg0: *mut c_void), sift_pg_f2exec_exec_clear_tuple, in arg0: *mut c_void);
leaf_request!(ExecDropSingleTupleTableSlot(arg0: *mut c_void), sift_pg_f2exec_exec_drop_single_tuple_table_slot, in arg0: *mut c_void);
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
leaf_request!(IndexEndscan(arg0: *mut c_void), sift_pg_f2exec_index_endscan, in arg0: *mut c_void);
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
leaf_request!(TuplesortPerformsort(arg0: *mut c_void), sift_pg_f2exec_tuplesort_performsort, in arg0: *mut c_void);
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
