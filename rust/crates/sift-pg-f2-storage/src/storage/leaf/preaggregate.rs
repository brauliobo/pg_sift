use crate::storage::leaf::F2AggLeafArgs;
use core::ffi::c_void;
use shared::sift_pg_f2scan_f2_pin_unhold;
use shared::sift_pg_index_rescan;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::pg::externs as shared;
sift_pg_base::pg_leaf_calls! {
    slots p: *mut c_void = [p_0, p_1, p_2, p_3, p_4, p_5, p_6, p_7, p_8, p_9];
    slots u: u64 = [u_0, u_1, u_2, u_3, u_4, u_5, u_6, _u_7];
    slots i: i64 = [i_0, i_1, i_2, i_3];
    slots w: u32 = [w_0, w_1, w_2, w_3, w_4, w_5];
    slots s: i32 = [s_0, s_1, s_2, s_3];
    slots f: f64 = [f_0, f_1, f_2, _f_3];
    slots b: bool = [b_0, b_1, b_2, b_3, b_4, b_5];
    fn invoke(op, a: F2AggLeafArgs, err) match (op, a.w[0], a.s[0]);
        (100, 0, _) => sift_pg_f2store_agg_vis_map(p_0, p_1),
        (100, 1, _) => sift_pg_f2store_vis_f2_begin(p_0, p_1, p_2, u_0),
        (100, 2, _) => sift_pg_f2store_heap(p_0 out, p_1 out, p_2 out),
        (100, 3, _) => sift_pg_f2store_sparse(p_0, b_0),
        (100, 4, _) => sift_pg_f2store_vis_part_inserts_settled(p_0, p_1, b_0 out),
        (100, 5, _) => sift_pg_f2store_vis_f2_desc(p_0, p_1, b_0 out),
        (100, 6, _) => sift_pg_f2store_vis_f2_current(p_0, b_0 out),
        (100, 7, _) => sift_pg_f2store_col_deletes_heard(p_0, p_1),
        (100, 8, _) => sift_pg_f2store_f2_deletes_heard_ver(p_0, p_1, u_0 out),
        (100, 9, _) => sift_pg_f2store_vis_f2_current_100_9(p_0, p_1, w_1, b_0 out),
        (100, 10, _) => sift_pg_f2store_agg_vet_fetch(p_0, u_0, b_0 out),
        (100, 11, _) => sift_pg_f2store_visibilitymap_get_status(p_0, p_1, w_1, b_0 out),
        (100, 12, _) => sift_pg_f2store_vm_dirty_build(p_0, p_1, w_1, w_2, b_0 out),
        (100, 13, _) => sift_pg_f2store_vm_dirty_free(p_0),
        (100, _, _) => sift_pg_f2store_sparse_100_14(p_0 out, b_0 out, b_1 out, b_2 out, b_3 out),
        (101, 0, _) => sift_pg_f2store_cache_room(u_0, b_0 out),
        (101, 1, _) => sift_pg_f2store_cache_register(p_0, p_1),
        (101, 2, _) => sift_pg_f2store_cache_commit(b_0 out),
        (101, 3, _) => sift_pg_f2store_agg_acc_combine(p_0, p_1, p_2, s_0),
        (101, 4, _) => sift_pg_f2store_live(p_0 out, p_1 out, p_2 out, u_0 out, s_0 out, b_0 out),
        (101, 5, 0) => sift_pg_f2store_col_meta_read_tail_inline(p_0, p_1 out, p_2, u_0, u_1 out, u_2 out, u_3 out, u_4 out, u_5 out, u_6 out, w_0 out, w_1 out, w_2 out, s_1 out),
        (101, 5, 1) => sift_pg_f2store_col_meta_read_tail(p_0, p_2, u_0, u_1 out, u_2 out, u_3 out, u_4 out, u_5 out, u_6 out, w_0 out, w_1 out, w_2 out),
        (101, 5, _) => sift_pg_f2store_col_meta_read_inline(p_0, p_1 out, u_2 out, u_3 out, u_4 out, u_5 out, u_6 out, w_0 out, w_1 out, w_2 out, s_1 out),
        (101, 6, _) => sift_pg_f2store_partitions(p_0 out, p_1 out, u_0 out, u_1 out, u_2 out, u_3 out, s_0 out, b_0 out),
        (101, 7, _) => sift_pg_f2store_f2_card_view_alloc(p_0 out, p_1, w_1, w_2, w_3),
        (101, 8, _) => sift_pg_f2store_view(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, p_6 out, p_7 out, u_0 out, u_1 out, u_2 out, u_3 out, w_0 out, w_1 out, w_2 out, w_3 out, w_4 out, w_5 out, s_0 out, s_1 out, s_2 out, b_0 out, b_1 out, b_2 out, b_3 out, b_4 out),
        (101, 9, _) => sift_pg_f2store_f24_ext_write_allowed(p_0, b_0 out),
        (101, 10, _) => sift_pg_f2store_struct_read_begin(p_0 out, p_1),
        (101, 11, _) => sift_pg_f2store_f2_card_build_full(p_0 out, p_1, p_2, w_0 out, b_0),
        (101, 12, _) => sift_pg_f2store_manifest_publish_lock(p_0, p_1, u_0, u_1, u_2, u_3),
        (101, 13, _) => sift_pg_f2store_dsm_attach(p_0 out, u_0, b_0 out),
        (101, 14, _) => sift_pg_f2store_plan_part_anchor(p_0 out, u_0 out, w_0 out, w_1 out),
        (101, 15, _) => sift_pg_f2store_agg_card_leaf(p_0 out, p_1 out, p_2 out, w_0 out, w_1 out, s_0 out, s_1 out, s_2 out, b_0 out, b_1 out),
        (101, _, 0) => sift_pg_f2store_plan_cache_get(p_0 out, p_1),
        (101, _, _) => sift_pg_f2store_f2_slab_view(p_0 out, p_1, p_2, p_3),
        (102, 0, _) => sift_pg_f2store_part_section(p_0 out, w_1),
        (102, 1, _) => sift_pg_f2store_part_read_section_bytes(p_0, p_1, p_2, p_3, u_0, u_1),
        (102, 2, _) => sift_pg_f2store_part_read_section(p_0 out, p_1, p_2, u_0 out, w_1),
        (102, 3, _) => sift_pg_f2store_part_granule_dir(p_0 out, p_1),
        (102, 4, _) => sift_pg_f2store_part_open_desc(p_0 out, p_1, w_1, b_0),
        (102, 5, _) => sift_pg_f2store_part_dict_load(p_0 out, p_1, w_1, s_0),
        (102, 6, _) => sift_pg_f2store_f2_pin_zones(p_0 out, p_1, s_0),
        (102, 7, _) => sift_pg_f2store_f2_pin_range_zone(p_0 out, p_1 out, i_0 out, i_1 out, i_2 out, i_3 out, w_0 out, w_1 out, w_2 out, s_0 out, b_0 out),
        (102, 8, _) => sift_pg_f2store_f2_pin_hold(p_0 out, p_1 out, p_2 out, p_3 out, w_1 out, s_0 out, b_0 out),
        (102, 9, _) => shared::sift_pg_f2scan_f2_pin_unhold(p_0),
        (102, 10, _) => sift_pg_f2store_f2_exc_has(p_0, w_1, s_0, s_1, b_0 out),
        (102, 11, _) => sift_pg_f2store_l0_slab_rows(p_0, u_0 out, w_1, s_0),
        (102, 12, _) => sift_pg_f2store_lazy_granule_open_desc(p_0 out, p_1 out, p_2 out, w_1 out),
        (102, 13, _) => sift_pg_f2store_lazy_granule_load(p_0, p_1, p_2, u_0 out, s_0 out, s_1),
        (102, 14, _) => sift_pg_f2store_granule_tids(p_0, p_1, p_2, p_3, p_4, p_5, w_1, s_0, b_0 out),
        (102, 15, _) => sift_pg_f2store_granule_strs(p_0, p_1, p_2, s_0),
        (102, 16, _) => sift_pg_f2store_pdel_idx_has(p_0, u_0, b_0 out),
        (102, 17, 0) => sift_pg_f2store_f2_decode_keyp(p_0 out, s_1, s_2),
        (102, 17, 1) => sift_pg_f2store_f2_decode_view(p_0, p_1, p_2, p_3 out, s_1, s_2, s_3, b_0),
        (102, 17, _) => sift_pg_f2store_f2_decode_payloads(p_0, p_1, s_1),
        (102, 18, 0) => sift_pg_f2store_col_delta_patches_of(p_0, p_1, s_1),
        (102, 18, 1) => sift_pg_f2store_col_delta_patch_next(p_0 out),
        (102, 18, 2) => sift_pg_f2store_par_part_entry(p_0, p_1, p_2, p_3, p_4, p_5),
        (102, 18, 3) => sift_pg_f2store_next(p_0 out),
        (102, 18, _) => sift_pg_f2store_close(p_0),
        (102, _, _) => sift_pg_f2store_f2_view_part_open(p_0 out, p_1, p_2, s_0),
        (103, 0, _) => sift_pg_f2store_derived_link_gen(p_1 out, u_0 out, u_1 out, u_2 out, w_0 out, w_1 out),
        (103, 1, 0) => sift_pg_f2store_hdr(p_0, p_1, u_0 out, w_0 out, w_1 out),
        (103, 1, 1) => sift_pg_f2store_cube(p_0, u_0 out, u_1 out, w_0 out, w_1, w_2 out),
        (103, 1, _) => sift_pg_f2store_preagg_cost_synopsis_to_family_meta(p_0, p_1),
        (103, 2, 0) => sift_pg_f2store_derived_ledger_read(p_0, p_1, p_2, b_0),
        (103, 2, 1) => sift_pg_f2store_derived_meta_has_dir(p_1, b_0 out),
        (103, 2, 2) => sift_pg_f2store_derived_dir_read(p_0, p_1, p_2, p_3, b_0),
        (103, 2, 3) => sift_pg_f2store_derived_record(p_0 out, p_2, u_0),
        (103, 2, 4) => sift_pg_f2store_derived_get(p_0 out, p_2, p_3, s_1),
        (103, 2, 5) => sift_pg_f2store_derived_cursor_find(p_0 out, p_1, p_2, u_0, w_1, b_0),
        (103, 2, 6) => sift_pg_f2store_horizon_read_guard(p_0, b_0 out),
        (103, 2, _) => sift_pg_f2store_horizon_read_unguard(p_0, b_0),
        (103, 3, 0) => sift_pg_f2store_preagg_summary_open(p_0 out, p_1),
        (103, 3, 1) => sift_pg_f2store_preagg_part_cube_stats(p_0, p_1 out, s_1),
        (103, 3, 2) => sift_pg_f2store_preagg_sample_soa_cube(p_0 out, p_1 out, w_0 out, w_1 out, s_1 out, f_0 out),
        (103, 3, 3) => sift_pg_f2store_preagg_family_meta_read(p_0, p_1, p_2, b_0 out),
        (103, 3, 4) => sift_pg_f2store_preagg_family_meta_scale(p_0, f_0),
        (103, 3, 5) => sift_pg_f2store_preagg_family_meta_accum(p_0, p_1),
        (103, 3, _) => sift_pg_f2store_derived_part_share(p_0, f_0 out),
        (103, 4, 0) => sift_pg_f2store_preagg_gran_dist_read(p_0 out, p_1),
        (103, 4, 1) => sift_pg_f2store_preagg_gran_dist_batch_read(p_0, p_1, p_2, s_1),
        (103, 4, 2) => sift_pg_f2store_preagg_dist_values(p_0, p_1, p_2, w_0 out, w_1),
        (103, 4, 3) => sift_pg_f2store_preagg_sketch_merge(p_0, p_1, p_2, p_3 out, s_1, b_0 out),
        (103, 4, 4) => sift_pg_f2store_preagg_cond_lookup(p_0, p_1 out, p_2 out, u_0 out, w_1, w_2, w_3, b_0 out),
        (103, 4, 5) => sift_pg_f2store_preagg_cond_parse_expr(p_0, p_1, p_2, p_3 out, s_1, s_2, b_0 out),
        (103, 4, 6) => sift_pg_f2store_agg_correction_view(p_0, p_1, p_2, p_3, p_4, p_5, p_6, w_1, s_1, b_0 out),
        (103, 4, _) => sift_pg_f2store_group_acc_of_f64_sum(p_0 out, i_0, f_0, f_1),
        (103, 5, 0) => sift_pg_f2store_preagg_span_unref(p_0),
        (103, 5, 1) => sift_pg_f2store_preagg_span_ref(p_0),
        (103, 5, 2) => sift_pg_f2store_preagg_note_elem_hit(p_0, p_1, p_2, s_1),
        (103, 5, 3) => sift_pg_f2store_preagg_cell_counts_get(p_0, p_1, w_1, s_1, b_0 out),
        (103, 5, 4) => sift_pg_f2store_preagg_record_covers_offer(p_0, p_1, p_2, b_0 out),
        (103, 5, 5) => sift_pg_f2store_preagg_gran_wire_len(p_0, p_1, u_0 out, w_1, s_1),
        (103, 5, 6) => sift_pg_f2store_preagg_gran_live_dirty(p_0, p_1, p_2, p_3, u_0, b_0 out),
        (103, 5, 7) => sift_pg_f2store_preagg_cell_counts_read(p_0 out, p_1),
        (103, 5, 8) => sift_pg_f2store_preagg_stored_implied_preds(p_0 out, p_1, p_2, p_3, s_1),
        (103, 5, 9) => sift_pg_f2store_preagg_stored_sort(p_0, p_1, p_2, p_3, w_1),
        (103, 5, 10) => sift_pg_f2store_preagg_dead_baked(p_0, p_1, p_2, b_0 out),
        (103, 5, 11) => sift_pg_f2store_preagg_gran_read_view(p_0, p_1, p_2, w_1, s_1),
        (103, 5, 12) => sift_pg_f2store_preagg_gran_read_projected(p_0, p_1, p_2, p_3, w_1, s_1),
        (103, 5, 13) => sift_pg_f2store_preagg_gran_exceeds_budget(p_0, p_1, p_2, w_1, s_1, b_0 out),
        (103, 5, 14) => sift_pg_f2store_preagg_cube_skipped_grans(p_0, p_1, w_0 out, s_1),
        (103, 5, 15) => sift_pg_f2store_preagg_stored_open(p_0, p_1, p_2, p_3, w_1, s_1, b_0 out),
        (103, 5, 16) => sift_pg_f2store_preagg_record_open(p_0 out, p_1, p_2, p_3, p_4),
        (103, 5, 17) => sift_pg_f2store_preagg_stored_elem_record(p_0 out, p_1),
        (103, 5, 18) => sift_pg_f2store_preagg_cover_parts(p_0 out, p_1, p_2, p_3, p_4, p_5, p_6, p_7),
        (103, 5, 19) => sift_pg_f2store_preagg_stored_candidates(p_0 out, p_1, w_1),
        (103, 5, 20) => sift_pg_f2store_preagg_veto_reason(p_0 out, w_1),
        (103, 5, 21) => sift_pg_f2store_preagg_plan_is_month_only(p_0, b_0 out),
        (103, 5, 22) => sift_pg_f2store_preagg_inputs_att_bloom(p_0, p_1, u_0 out),
        (103, 5, 23) => sift_pg_f2store_agg_preagg_reads_for_aggs(p_0, p_1, p_2, p_3, p_4, p_5, p_6, p_7, p_8, u_0, s_1, s_2, b_0 out, b_1, b_2),
        (103, 5, 24) => sift_pg_f2store_derived_bound(p_0 out, p_1, p_2, w_0 out),
        (103, 5, _) => sift_pg_f2store_derived_plan_base_oid(p_0, w_0 out, w_1),
        (103, _, 0) => sift_pg_f2store_derived_list_gran_ok(p_0, p_1, p_2, b_0 out),
        (103, _, 1) => sift_pg_f2store_derived_list_granule_current(p_0, p_1, p_2, p_3, b_0 out),
        (103, _, 2) => sift_pg_f2store_derived_list_bind_part(p_0 out, p_1, p_2, p_3, p_4, p_5),
        (103, _, 3) => sift_pg_f2store_agg_preagg_rows_known(p_0, p_1, p_2, b_0 out),
        (103, _, 4) => sift_pg_f2store_agg_preagg_vqual_absence(p_0, p_1, w_0 out),
        (103, _, 5) => sift_pg_f2store_agg_preagg_map_vqual_bind(p_0, p_1, p_2, p_3, p_4, p_5, s_1, s_2, b_0 out),
        (103, _, 6) => sift_pg_f2store_agg_preagg_map_injective(p_0, p_1, p_2, p_3, p_4, p_5, p_6, b_0 out),
        (103, _, 7) => sift_pg_f2store_agg_derived_preagg_catalog_def(p_0 out, p_1, p_2),
        (103, _, 8) => sift_pg_f2store_agg_spec_range_days(p_0, p_1, p_2, p_3, p_4, b_0 out, f_0 out, f_1 out, f_2 out),
        (103, _, _) => sift_pg_f2store_i64_sort_unique(p_0, u_0 out, w_1),
        (104, 0, 0) => sift_pg_f2store_agg_group_merge_cells(p_0, p_1),
        (104, 0, 1) => sift_pg_f2store_agg_group_update_cells(p_0, p_1, p_2, p_3, p_4),
        (104, 0, 2) => sift_pg_f2store_agg_group_update_cells_prov(p_0, p_1, p_2, p_3, p_4, p_5, u_0),
        (104, 0, 3) => sift_pg_f2store_agg_group_merge_dist(p_0, p_1, p_2, w_1, s_1),
        (104, 0, 4) => sift_pg_f2store_agg_group_update_dist_cells_prov(p_0, p_1, p_2, p_3, u_0, s_1),
        (104, 0, 5) => sift_pg_f2store_agg_group_update_dist_batch(p_0, p_1, p_2, p_3, p_4, s_1, b_0),
        (104, 0, 6) => sift_pg_f2store_agg_preagg_merge_cells(p_0, p_1, p_2, p_3, p_4, s_1),
        (104, 0, _) => sift_pg_f2store_agg_preagg_cells_to(p_0, p_1, p_2, p_3, w_1),
        (104, 1, 0) => sift_pg_f2store_agg_clause_bind(p_0, p_1, p_2, b_0 out),
        (104, 1, 1) => sift_pg_f2store_agg_elem_eval(p_0, p_1, p_2, w_1),
        (104, 1, 2) => sift_pg_f2store_agg_elem_eval_open(p_0 out),
        (104, 1, 3) => sift_pg_f2store_agg_elem_cells_ok_f2(p_0, p_1, p_2, b_0 out),
        (104, 1, 4) => sift_pg_f2store_agg_elem_eval_where_mask(p_0, p_1, p_2, p_3, s_1, b_0 out),
        (104, 1, _) => sift_pg_f2store_agg_elem_eval_where_eq_str(p_0, p_1 out, w_1 out, s_1, b_0 out),
        (104, 2, 0) => sift_pg_f2store_un_emit_derive_pairs(p_0, w_1),
        (104, 2, 1) => shared::sift_pg_f2scan_un_emit_pg_pairs(p_0, s_1),
        (104, 2, 2) => shared::sift_pg_f2scan_un_emit_arith_pairs(p_0, w_1, s_1),
        (104, 2, 3) => sift_pg_f2store_agg_pgexpr_derive(p_0, p_1, p_2, p_3),
        (104, 2, 4) => sift_pg_f2store_agg_pgexpr_vars(p_0, p_1 out, b_0 out),
        (104, 2, 5) => sift_pg_f2store_agg_pgexpr_of(p_0 out, p_1, p_2, p_3),
        (104, 2, 6) => sift_pg_f2store_agg_month_invariant_derive(p_0, s_1, b_0 out),
        (104, 2, 7) => sift_pg_f2store_agg_month_expr_jexpr(p_0, p_1, p_2, p_3, p_4, s_1, s_2, b_0 out),
        (104, 2, _) => sift_pg_f2store_agg_month_expr_derive(p_0, p_1, p_2, p_3, s_1, s_2, b_0 out),
        (104, 3, 0) => sift_pg_f2store_star_push(p_0, b_0 out),
        (104, 3, 1) => sift_pg_f2store_agg_star_one_pass(p_0, b_0 out),
        (104, 3, 3) => sift_pg_f2store_star_cursor_init(p_0, p_1, p_2, p_3, p_4, w_1, s_1),
        (104, 3, 5) => sift_pg_f2store_agg_scan_src_make(p_0, p_1, p_2, w_1, s_1),
        (104, 3, _) => sift_pg_f2store_agg_star_dim_try(p_0 out, s_1),
        (104, 4, 0) => sift_pg_f2store_agg_time_bound_of(p_0 out, i_0 out, i_1 out, i_2 out, i_3 out, u_0 out, w_0 out, s_0 out, b_0 out, b_1 out, b_2 out, b_3 out, b_4 out, b_5 out),
        (104, 4, 1) => sift_pg_f2store_agg_preagg_scope_cell_mult(p_0, p_1, p_2, u_0 out),
        (104, 4, 2) => sift_pg_f2store_agg_preagg_scope_scale_cell(p_0, p_1, p_2, w_1, b_0 out),
        (104, 4, 3) => sift_pg_f2store_agg_linear_fits(p_0, p_1, p_2, u_0 out, s_1, b_0 out),
        (104, 4, 4) => sift_pg_f2store_agg_key_bin(p_0, p_1, p_2, s_1),
        (104, 4, 7) => sift_pg_f2store_f2_pull_begin(p_0, p_1, p_2),
        (104, 4, 9) => sift_pg_f2store_agg_preagg_meas_acc(p_0, p_1, p_2, p_3, s_1, s_2),
        (104, 4, _) => sift_pg_f2store_agg_member_path(p_0 out, s_1),
        (104, _, _) => sift_pg_f2store_value(p_0, b_0 out),
        (105, 0, 0) => sift_pg_f2store_opaque(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, p_6 out, p_7 out, p_8 out, p_9 out, u_0 out, u_1 out, s_0 out, s_1 out, s_2 out, s_3 out, b_0 out, b_1 out),
        (105, 0, 1) => sift_pg_f2store_opaque_105_0(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, s_0 out, s_1 out, s_2 out, b_0 out),
        (105, 0, 2) => sift_pg_f2store_opaque_105_0_2(p_0, p_1, b_0),
        (105, 0, 3) => sift_pg_f2store_f2_grans(p_0, b_0),
        (105, 0, 4) => sift_pg_f2store_f2_grans_105_0(p_0, u_0, s_1, b_0, b_1),
        (105, 0, 5) => sift_pg_f2store_opaque_105_0_3(p_0, p_1, p_2, s_1, b_0),
        (105, 0, 6) => sift_pg_f2store_opaque_105_0_4(p_0, b_0),
        (105, 0, 7) => sift_pg_f2store_opaque_105_0_5(p_0, b_0),
        (105, 0, 8) => sift_pg_f2store_opaque_105_0_6(p_0, p_1, s_1, b_0),
        (105, 0, _) => sift_pg_f2store_opaque_105_0_7(p_0, p_1, s_1, b_0),
        (105, 1, 0) => sift_pg_f2store_rel(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, p_6 out, p_7 out, p_8 out, p_9 out, u_0 out, u_1 out, s_0 out),
        (105, 1, 1) => sift_pg_f2store_grans(p_0, u_0),
        (105, 1, 2) => sift_pg_f2store_granule_filter_compressed_live_ex(p_0, p_1, p_2, p_3, w_0 out, s_1, b_0 out),
        (105, 1, _) => sift_pg_f2store_f2_stat(),
        (105, _, 0) => sift_pg_f2store_sift_lazy_granule(p_0, s_1 out),
        (105, _, 1) => sift_pg_f2store_chunks(p_0, s_1, b_0 out),
        (105, _, 2) => sift_pg_f2store_pred_class(p_0 out),
        (105, _, 3) => sift_pg_f2store_always_true(p_0 out),
        (105, _, 4) => sift_pg_f2store_f2_rel(p_0, b_0 out),
        (105, _, _) => sift_pg_f2store_sift_preagg_cube_desc(p_0, p_1, p_2, b_0 out),
        (106, 0, 0) => sift_pg_f2store_spec(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, p_6 out, p_7 out, p_8 out, p_9 out, s_0 out, s_1 out, s_2 out, s_3 out, b_0 out, b_1 out),
        (106, 0, 1) => sift_pg_f2store_key_dim(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, p_6 out, p_7 out, p_8 out, p_9 out, u_0 out, u_1 out, u_2 out, w_0 out, w_1 out, w_2 out, s_0 out, s_1 out, s_2 out, s_3 out, b_0 out, b_1 out, b_2 out),
        (106, 0, 2) => sift_pg_f2store_vec(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, p_6 out, p_7 out, p_8 out, p_9 out, u_0 out, u_1 out),
        (106, 0, 3) => sift_pg_f2store_agg_class(p_0 out, p_1 out, p_2 out, u_0 out, u_1 out, u_2 out, w_0 out, w_1 out, w_2 out, w_3 out, w_4 out, s_0 out, s_1 out, s_2 out, s_3 out, b_0 out),
        (106, 0, 4) => sift_pg_f2store_fold_cells(p_0, p_2, p_3, w_1),
        (106, 0, 5) => sift_pg_f2store_builtin_ctzll(p_1, u_0, w_1, s_1, b_0, b_1, b_2, b_3),
        (106, 0, 6) => sift_pg_f2store_map_dim(p_1, s_1),
        (106, 0, 7) => sift_pg_f2store_agg(p_1, p_2, s_1),
        (106, 0, 8) => sift_pg_f2store_star_key_dim(p_0 out, p_1 out, w_0 out, s_0 out, s_1 out),
        (106, 0, _) => sift_pg_f2store_agg_spec_nvec(p_0 out, p_1 out, p_2 out, u_0 out, s_0 out, s_1 out, s_2 out, s_3 out, b_0 out),
        (106, 1, 2) => sift_pg_f2store_kind(p_0 out, p_1 out, i_0 out, w_0 out, w_1 out, w_2 out, w_3 out, s_0 out, s_1 out, s_2 out, b_0 out, b_1 out, b_2 out, f_0 out),
        (106, 1, 3) => sift_pg_f2store_set(p_0, p_1, w_1, b_0),
        (106, 1, 4) => sift_pg_f2store_col_def_is_wide(p_0 out, b_0 out, b_1 out),
        (106, 1, _) => sift_pg_f2store_cols(p_0 out, s_0 out),
        (106, 2, 0) => sift_pg_f2store_poison(p_0 out, p_1 out, p_2 out, w_0 out, w_1 out, s_0 out, s_1 out),
        (106, 2, _) => sift_pg_f2store_grp(p_0, p_1, p_2, p_3, p_4, p_5, p_6, w_1, w_2, w_3, s_1),
        (106, 3, 0) => sift_pg_f2store_star_in(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, s_0 out),
        (106, 3, 1) => sift_pg_f2store_star_in_106_3(p_0, p_1),
        (106, 3, 2) => sift_pg_f2store_star_in_106_3_2(p_0 out, p_1 out, w_0 out, s_0 out, s_1 out),
        (106, 3, _) => sift_pg_f2store_star_in_106_3_3(p_0, p_1, p_2, w_1, s_1, s_2),
        (106, _, 0) => sift_pg_f2store_cells(p_0 out, p_1 out, w_0 out, w_1 out, b_0 out),
        (106, _, 1) => sift_pg_f2store_rel_106_4(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, p_5 out, u_0 out, w_0 out, w_1 out, w_2 out),
        (106, _, 2) => sift_pg_f2store_unconstify(p_0 out, p_1 out, p_2 out, w_0 out, w_1 out, s_1 out, b_0 out, b_1 out),
        (106, _, 3) => sift_pg_f2store_f2_offer_leaf(p_0, s_1 out),
        (106, _, _) => sift_pg_f2store_scan(p_0 out, p_1 out, p_2 out),
        (107, 0, 1) => sift_pg_f2store_check_for_serializable_conflict_out_needed(p_0, p_1, b_0 out),
        (107, 0, 4) => sift_pg_f2store_agg_key_bin_107_0(p_0 out, u_0),
        (107, 0, 6) => sift_pg_f2store_agg_correction_view_107_0(p_0, p_1, p_2 out),
        (107, 0, 8) => sift_pg_f2store_preagg_part_open_section(p_0 out, p_1, u_0),
        (107, 0, 9) => sift_pg_f2store_preagg_cond_open(p_0 out, p_1),
        (107, 0, 12) => sift_pg_f2store_preagg_cd_read(p_0 out, p_1, p_2),
        (107, 0, 13) => sift_pg_f2store_preagg_cd_granule_digest(p_0, p_1, p_2, p_3 out, u_0),
        (107, 0, 14) => sift_pg_f2store_preagg_packed_dv(p_0 out, p_1, p_2, p_3, u_0, u_1),
        (107, 0, 16) => sift_pg_f2store_f2_deletes_heard(p_0, p_1, p_2, b_0 out),
        (107, 0, 17) => shared::sift_pg_f2scan_stage_flush(p_0),
        (107, 0, 18) => sift_pg_f2store_agg_note_preagg_used(u_0),
        (107, 0, 20) => sift_pg_f2store_derived_cursor_open(p_0 out, p_1, p_2),
        (107, 0, 24) => sift_pg_f2store_agg_qual_plan_optional(p_0, p_1, p_2, p_3, s_1 out, b_0 out),
        (107, 0, 31) => sift_pg_f2store_f2_pin_dv_granule(p_0, p_1, p_2, p_4 out, u_0, u_1, b_0 out),
        (107, 0, 32) => sift_pg_f2store_open(p_0, p_1, p_2, p_3, p_4 out, u_0, u_1),
        (107, 0, 33) => sift_pg_f2store_changes(p_0 out, u_0),
        (107, 0, 35) => sift_pg_f2store_preagg_cd_prior_granule(p_0 out, p_1, p_2, p_3, u_0, u_1),
        (107, 0, 36) => sift_pg_f2store_agg_qual_scankeys(p_0, p_1, p_2, p_3, p_4 out, s_1 out, s_2 out),
        (107, 0, 40) => sift_pg_f2store_dvd_horizon_open(p_0),
        (107, 0, 43) => sift_pg_f2store_preagg_v2_subtract(p_0, p_1, p_2, p_3, u_0, u_1, b_0 out),
        (107, 0, 44) => sift_pg_f2store_preagg_gran_read(p_0, p_1, p_3, u_1),
        (107, 0, 45) => sift_pg_f2store_derived_base_of(p_0, p_1, p_2, p_3 out, u_0),
        (107, 0, 46) => sift_pg_f2store_derived_bound_107_0(p_0, p_1, p_2, p_3 out),
        (107, 0, 47) => sift_pg_f2store_preagg_index_prepare(p_0 out, p_1, p_2),
        (107, 0, 48) => sift_pg_f2store_derived_identity(p_0, p_1, p_3 out),
        (107, 0, 50) => sift_pg_f2store_preagg_index_granularity(p_0, w_0 out),
        (107, 0, 51) => sift_pg_f2store_derived_note_unusable(p_0, p_1, p_2),
        (107, 0, 52) => sift_pg_f2store_rel_unique_bound(p_0, p_1, b_0 out),
        (107, 0, 53) => sift_pg_f2store_derived_bind(p_0, p_1, p_2 out),
        (107, 0, 54) => sift_pg_f2store_derived_base_close(p_0, p_1),
        (107, 0, 55) => sift_pg_f2store_preagg_veto_append(p_0 out, p_1, w_1),
        (107, 0, 56) => sift_pg_f2store_preagg_stored_oid_allowed(p_0, w_1, b_0 out),
        (107, 0, 57) => sift_pg_f2store_agg_index_advice(p_0 out, p_1),
        (107, 0, 58) => sift_pg_f2store_agg_cells_vqual_dict_var(p_0 out),
        (107, 0, _) => sift_pg_f2store_agg_cells_vqual_absent_leaf(p_0, s_1 out),
        (107, 1, 0) => sift_pg_f2store_agg_limit_of(p_0 out, p_1 out, p_2 out, p_3 out, p_4 out, w_0 out, w_1 out, s_0 out, b_0 out, b_1 out, f_0 out, f_1 out),
        (107, 1, 1) => sift_pg_f2store_indexkeys(p_0 out, p_2 out, w_0 out, w_1 out, w_2 out, s_0 out),
        (107, 1, 2) => sift_pg_f2store_list_append_unique_oid(p_0, w_1),
        (107, 1, 3) => sift_pg_f2store_agg_arm_candidate_priced(p_1, p_2, f_0, f_1),
        (107, 1, 4) => sift_pg_f2store_agg_arm_candidate_refused(p_1, p_2, p_3, p_4, f_0),
        (107, 1, _) => sift_pg_f2store_agg_table_prune(p_0, p_1, w_1, f_0 out),
        (107, _, 0) => sift_pg_f2store_derived_predicate_begin(p_0, p_1, p_2 out),
        (107, _, 1) => sift_pg_f2store_derived_scalar_datum(p_0, p_1, p_2, p_3, p_4, s_1, b_0 out),
        (107, _, _) => sift_pg_f2store_leaf_b_pp_walk_q(p_0, p_1, p_2, p_3, u_0, b_0),
        (108, 0, 0) => sift_pg_f2store_agg_member_vatt(p_0, p_1, s_1 out, b_0 out),
        (108, 0, 1) => shared::sift_pg_f2exec_agg_bq_filter(p_0, p_1),
        (108, 0, 2) => sift_pg_f2store_agg_derived_eval(p_0, p_1),
        (108, 0, 3) => sift_pg_f2store_agg_refuse_nan(p_0, p_1),
        (108, 0, 4) => sift_pg_f2store_load_leaves(p_0, p_1, p_2, s_1),
        (108, 0, 5) => sift_pg_f2store_load_elems(p_0, p_1, p_2, s_1),
        (108, 0, 6) => sift_pg_f2store_leaf_zone(p_0, p_1, p_2, s_1, b_0 out),
        (108, 0, 7) => sift_pg_f2store_shred_held_int(p_0, i_0 out, w_1, b_0 out),
        (108, 0, 8) => sift_pg_f2store_array_layout_from_lengths(p_0, p_1, p_2, w_1),
        (108, 0, 9) => sift_pg_f2store_agg_pipe_filter_raising(p_0 out, p_1, p_2),
        (108, 0, 10) => sift_pg_f2store_agg_pipe_run_gated(p_0, p_1, p_2, p_3),
        (108, 0, 11) => sift_pg_f2store_star_probe(p_0, p_1, p_2, u_0 out),
        (108, 0, 12) => sift_pg_f2store_leaf_b_late_jexpr_mut(p_0 out, p_1, p_2, p_3, p_4, s_1 out, b_0),
        (108, 0, 13) => sift_pg_f2store_agg_pipe_eval_expr(p_0, p_1, p_2),
        (108, 0, 14) => sift_pg_f2store_agg_json_float_int_raise(w_1, f_0),
        (108, 0, _) => sift_pg_f2store_agg_member_numeric_match(p_0 out, s_1),
        (108, 1, 0) => sift_pg_f2store_agg_pgexpr_bind(p_0 out, p_1, p_2, p_3, p_4),
        (108, 1, 1) => sift_pg_f2store_agg_datebin(p_0, p_1 out),
        (108, 1, 2) => sift_pg_f2store_datebin_raise(s_1),
        (108, 1, 3) => sift_pg_f2store_agg_pipe_new(p_0 out, p_1, p_2, p_3, p_4, s_1),
        (108, 1, 4) => sift_pg_f2store_agg_preagg_finish(p_0, p_1, p_2, u_0, s_1),
        (108, 1, 5) => sift_pg_f2store_agg_preagg_try_granule(p_0 out, s_1),
        (108, 1, 6) => sift_pg_f2store_agg_bq_open(p_0 out, p_1, p_2, p_3, p_4, b_0),
        (108, 1, 7) => sift_pg_f2store_agg_bq_open_uncast(p_0 out, p_1, p_2, p_3, p_4, b_0),
        (108, 1, 8) => sift_pg_f2store_agg_tid_mask(p_0, p_1, p_2, u_0 out, u_1, s_1, s_2),
        (108, 1, 9) => sift_pg_f2store_agg_star_joins_none(p_0, b_0 out),
        (108, 1, 10) => sift_pg_f2store_agg_preagg_star_ok(p_0, b_0 out),
        (108, 1, 11) => sift_pg_f2store_agg_pgexpr_sourceless(p_0, p_1, b_0 out),
        (108, 1, 12) => sift_pg_f2store_agg_preagg_try_part(p_0, p_1, p_2, b_0 out),
        (108, 1, 13) => sift_pg_f2store_ntids(p_0, p_1, p_2, u_0 out, b_0 out),
        (108, 1, 14) => sift_pg_f2store_agg_derive_batch(p_0, p_1, p_2, p_3, s_1),
        (108, 1, 15) => shared::sift_pg_f2scan_agg_vet_end(p_0),
        (108, 1, 16) => sift_pg_f2store_agg_group_update(p_0, p_1, p_2, p_3),
        (108, 1, 17) => sift_pg_f2store_agg_pipe_run(p_0, p_1, p_2),
        (108, 1, 18) => sift_pg_f2store_sift_agg_batch_fn(p_0, p_1, p_2, p_3, p_4),
        (108, 1, 19) => shared::sift_pg_f2scan_agg_star_scan_end(p_0, p_1),
        (108, 1, 20) => sift_pg_f2store_agg_test_wait(),
        (108, 1, 21) => shared::sift_pg_f2scan_agg_preagg_attach(p_0, p_1, p_2),
        (108, 1, 22) => sift_pg_f2store_agg_preagg_set_group(p_0, p_1),
        (108, 1, 23) => sift_pg_f2store_agg_par_end(p_0),
        (108, 1, 24) => sift_pg_f2store_agg_pinrun_end(p_0),
        (108, 1, 25) => sift_pg_f2store_pin_win_drain(p_0, p_1, p_2, p_3),
        (108, 1, 26) => shared::sift_pg_index_rescan(p_0, p_1, s_1),
        (108, 1, 27) => sift_pg_f2store_f2_scan_sink(p_0, p_1, p_2, s_1),
        (108, 1, 28) => sift_pg_f2store_f2_scan_morsel(p_0, p_1, u_0, s_1),
        (108, 1, 29) => sift_pg_f2store_vx_affine_check(p_0, p_1, p_2),
        (108, 1, 30) => sift_pg_f2store_agg_preagg_begin(p_0 out, p_1, p_2, p_3, p_4, p_5, p_6),
        (108, 1, 31) => sift_pg_f2store_agg_preagg_index_cover(p_0 out, p_1, p_2, p_3, p_4, p_5, p_6, p_7, s_1),
        (108, 1, 32) => sift_pg_f2store_agg_par_begin(p_0 out, p_1, p_2, p_3, p_4, p_5, p_6, p_7, p_8),
        (108, 1, 33) => sift_pg_f2store_agg_pin_begin(p_0 out, p_1, p_2, p_3, p_4, p_5, p_6, p_7, p_8, p_9, s_1),
        (108, 1, 34) => sift_pg_f2store_pin_win_json(p_0 out, p_5, p_6, p_7, p_8, p_9, s_1),
        (108, 1, 35) => sift_pg_f2store_agg_par_window(p_0 out),
        (108, 1, _) => sift_pg_f2store_agg_pinrun_window(p_0 out),
        (108, _, 0) => sift_pg_f2store_stage_has_pending(p_0, p_1, p_2, p_3, p_4 out, p_5 out, s_1),
        (108, _, 1) => sift_pg_f2store_col_key_preds(p_0, p_1, p_2, p_3, u_0, w_1, w_2, s_1, s_2, s_3, b_0 out),
        (108, _, 2) => sift_pg_f2store_col_or_consts(p_0 out, p_1 out, w_0 out, w_1 out, w_2 out, s_0 out, s_1 out, b_0 out),
        (108, _, 3) => sift_pg_f2store_agg_ranges_of(p_0, p_1, p_2, p_3, b_0 out),
        (108, _, 4) => sift_pg_f2store_agg_star_attr_pushes(p_0, p_1, p_2, p_3, p_4, p_5, s_1 out),
        (108, _, 6) => sift_pg_f2store_f2_agg_eval_const_or_runtime(p_0, p_1, u_0 out, b_0 out, b_1 out),
        (108, _, 7) => sift_pg_f2store_f2_store_part_phys(p_0 out, p_1, p_2),
        (108, _, 8) => sift_pg_f2store_plan_cache_get_plan(p_0 out),
        (108, _, 9) => sift_pg_f2store_plan_tail_stats(p_0, p_1, p_2, b_0 out),
        (108, _, 10) => sift_pg_f2store_plan_card_built(p_0, w_1, b_0 out),
        (108, _, 11) => sift_pg_f2store_plan_card_get(p_0 out),
        (108, _, 12) => sift_pg_f2store_plan_card_put(p_0, p_1, p_2, p_3, w_1, s_1),
        (108, _, 13) => sift_pg_f2store_part_set_read_page(p_0, p_1),
        (108, _, 14) => sift_pg_f2store_f2_store_scan_open(p_0 out),
        (108, _, 15) => sift_pg_f2store_f2_store_scan_next_run(p_0 out, b_0),
        (108, _, 16) => sift_pg_f2store_f2_store_part_next(p_0, p_1, b_0 out),
        (108, _, 17) => sift_pg_f2store_f2_store_scan_morsel_begin(p_0, p_1),
        (108, _, 18) => sift_pg_f2store_f2_store_scan_morsel(p_0, p_1, p_2, p_3, w_1, w_2),
        (108, _, 19) => shared::sift_pg_f2scan_f2_store_scan_close(p_0),
        (108, _, 20) => sift_pg_f2store_struct_epoch_hold(p_0, p_2),
        (108, _, 21) => sift_pg_f2store_agg_vexpr_filter(p_0, p_1, p_2, p_3, u_0 out),
        (108, _, 22) => sift_pg_f2store_es_query_cxt(p_0 out, p_1 out, p_2 out),
        (108, _, 23) => sift_pg_f2store_f2_tid_set(p_0, p_1, p_2, u_0, b_0 out),
        (108, _, 24) => sift_pg_f2store_tourn_run(p_0, p_1, p_2),
        (108, _, 25) => sift_pg_f2store_part_has_col_delta(p_0, p_1, b_0 out),
        (108, _, 26) => sift_pg_f2store_part_tail_read(p_0, p_1, p_2),
        (108, _, 27) => sift_pg_f2store_tourn_page_frontier(p_0, w_1),
        (108, _, 28) => sift_pg_f2store_tourn_push(p_0, p_1, p_2, w_1, w_2, w_3, s_1, b_0 out),
        (108, _, 29) => sift_pg_f2store_tourn_offer(p_0, p_1, b_0 out),
        (108, _, _) => sift_pg_f2store_agg_input_bind(p_0, p_1),
}
leaf_request!(AggCardLeaf(oid0: u32, flag1: bool, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_agg_card_leaf, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out oid0: u32, out oid1: u32, out index0: i32, out index1: i32, out index2: i32, out flag0: bool, out flag1: bool);
leaf_request!(AggClass(index0: i32, index1: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_agg_class, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out value0: u64, out value1: u64, out value2: u64, out oid0: u32, out oid1: u32, out oid2: u32, out oid3: u32, out oid4: u32, out index0: i32, out index1: i32, out index2: i32, out index3: i32, out flag0: bool);
leaf_request!(AggClauseBind(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_agg_clause_bind, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out flag0: bool);
leaf_request!(AggCorrectionView, sift_pg_f2store_agg_correction_view, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void, in arg6: *mut c_void, in oid1: u32, in index1: i32, out flag0: bool);
leaf_request!(AggDerivedPreaggCatalogDef(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_agg_derived_preagg_catalog_def, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void);
leaf_request!(AggElemCellsOkF2(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_agg_elem_cells_ok_f2, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out flag0: bool);
leaf_request!(AggElemEval(oid1: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_agg_elem_eval, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in oid1: u32);
leaf_request!(AggElemEvalOpen(arg0: *mut c_void), sift_pg_f2store_agg_elem_eval_open, out arg0: *mut c_void);
leaf_request!(AggElemEvalWhereEqStr(index1: i32, arg0: *mut c_void), sift_pg_f2store_agg_elem_eval_where_eq_str, in arg0: *mut c_void, out arg1: *mut c_void, out oid1: u32, in index1: i32, out flag0: bool);
leaf_request!(AggElemEvalWhereMask(index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_agg_elem_eval_where_mask, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in index1: i32, out flag0: bool);
leaf_request!(AggGroupMergeCells(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_agg_group_merge_cells, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(AggGroupMergeDist(index1: i32, oid1: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_agg_group_merge_dist, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in oid1: u32, in index1: i32);
leaf_request!(AggGroupUpdateCells(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void), sift_pg_f2store_agg_group_update_cells, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void);
leaf_request!(AggGroupUpdateCellsProv(value0: u64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void), sift_pg_f2store_agg_group_update_cells_prov, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void, in value0: u64);
leaf_request!(AggGroupUpdateDistBatch(index1: i32, flag0: bool, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void), sift_pg_f2store_agg_group_update_dist_batch, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in index1: i32, in flag0: bool);
leaf_request!(AggGroupUpdateDistCellsProv(index1: i32, value0: u64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_agg_group_update_dist_cells_prov, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in value0: u64, in index1: i32);
leaf_request!(AggIndexAdvice(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_agg_index_advice, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(AggInputBind(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_agg_input_bind, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(AggJsonFloatIntRaise(oid1: u32, cost0: f64), sift_pg_f2store_agg_json_float_int_raise, in oid1: u32, in cost0: f64);
leaf_request!(AggKeyBin(index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_agg_key_bin, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in index1: i32);
leaf_request!(AggLimitOf(oid0: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_agg_limit_of, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out oid0: u32, out oid1: u32, out index0: i32, out flag0: bool, out flag1: bool, out cost0: f64, out cost1: f64);
leaf_request!(AggMemberNumericMatch(index1: i32, arg0: *mut c_void), sift_pg_f2store_agg_member_numeric_match, out arg0: *mut c_void, in index1: i32);
leaf_request!(AggMemberPath(index1: i32, arg0: *mut c_void), sift_pg_f2store_agg_member_path, out arg0: *mut c_void, in index1: i32);
leaf_request!(AggMonthExprDerive(index1: i32, index2: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_agg_month_expr_derive, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in index1: i32, in index2: i32, out flag0: bool);
leaf_request!(AggMonthExprJexpr(index1: i32, index2: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void), sift_pg_f2store_agg_month_expr_jexpr, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in index1: i32, in index2: i32, out flag0: bool);
leaf_request!(AggMonthInvariantDerive(index1: i32, arg0: *mut c_void), sift_pg_f2store_agg_month_invariant_derive, in arg0: *mut c_void, in index1: i32, out flag0: bool);
leaf_request!(AggPgexprDerive(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_agg_pgexpr_derive, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void);
leaf_request!(AggPgexprOf(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_agg_pgexpr_of, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void);
leaf_request!(AggPgexprVars(arg0: *mut c_void), sift_pg_f2store_agg_pgexpr_vars, in arg0: *mut c_void, out arg1: *mut c_void, out flag0: bool);
leaf_request!(AggPipeEvalExpr(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_agg_pipe_eval_expr, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void);
leaf_request!(AggPreaggCellsTo(oid1: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_agg_preagg_cells_to, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in oid1: u32);
leaf_request!(AggPreaggMapInjective(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void, arg6: *mut c_void), sift_pg_f2store_agg_preagg_map_injective, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void, in arg6: *mut c_void, out flag0: bool);
leaf_request!(AggPreaggMapVqualBind, sift_pg_f2store_agg_preagg_map_vqual_bind, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void, in index1: i32, in index2: i32, out flag0: bool);
leaf_request!(AggPreaggMeasAcc(index1: i32, index2: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_agg_preagg_meas_acc, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in index1: i32, in index2: i32);
leaf_request!(AggPreaggMergeCells(index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void), sift_pg_f2store_agg_preagg_merge_cells, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in index1: i32);
leaf_request!(AggPreaggReadsForAggs, sift_pg_f2store_agg_preagg_reads_for_aggs, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void, in arg6: *mut c_void, in arg7: *mut c_void, in arg8: *mut c_void, in value0: u64, in index1: i32, in index2: i32, out flag0: bool, in flag1: bool, in flag2: bool);
leaf_request!(AggPreaggRowsKnown(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_agg_preagg_rows_known, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out flag0: bool);
leaf_request!(AggPreaggVqualAbsence(oid0: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_agg_preagg_vqual_absence, in arg0: *mut c_void, in arg1: *mut c_void, out oid0: u32);
leaf_request!(AggRangesOf(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_agg_ranges_of, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, out flag0: bool);
leaf_request!(AggScanSrcMake(oid1: u32, index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_agg_scan_src_make, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in oid1: u32, in index1: i32);
leaf_request!(AggSpecNvec(index0: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_agg_spec_nvec, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out value0: u64, out index0: i32, out index1: i32, out index2: i32, out index3: i32, out flag0: bool);
leaf_request!(AggSpecRangeDays(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void), sift_pg_f2store_agg_spec_range_days, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, out flag0: bool, out cost0: f64, out cost1: f64, out cost2: f64);
leaf_request!(AggStarAttrPushes(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void), sift_pg_f2store_agg_star_attr_pushes, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void, out index1: i32);
leaf_request!(AggStarDimTry(index1: i32, arg0: *mut c_void), sift_pg_f2store_agg_star_dim_try, out arg0: *mut c_void, in index1: i32);
leaf_request!(AggTablePrune(oid1: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_agg_table_prune, in arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32, out cost0: f64);
leaf_request!(AggTidMask(arg0: *mut c_void), sift_pg_f2store_agg_tid_mask, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out value0: u64, in value1: u64, in index1: i32, in index2: i32);
leaf_request!(AggTimeBoundOf(oid0: u32, arg0: *mut c_void), sift_pg_f2store_agg_time_bound_of, out arg0: *mut c_void, out number0: i64, out number1: i64, out number2: i64, out number3: i64, out value0: u64, out oid0: u32, out index0: i32, out flag0: bool, out flag1: bool, out flag2: bool, out flag3: bool, out flag4: bool, out flag5: bool);
leaf_request!(AggVetFetch(value0: u64, arg0: *mut c_void), sift_pg_f2store_agg_vet_fetch, in arg0: *mut c_void, in value0: u64, out flag0: bool);
leaf_request!(AggVexprFilter(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_agg_vexpr_filter, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, out value0: u64);
leaf_request!(CacheRoom(value0: u64), sift_pg_f2store_cache_room, in value0: u64, out flag0: bool);
leaf_request!(Chunks(index1: i32, arg0: *mut c_void), sift_pg_f2store_chunks, in arg0: *mut c_void, in index1: i32, out flag0: bool);
leaf_request!(Close(arg0: *mut c_void), sift_pg_f2store_close, in arg0: *mut c_void);
leaf_request!(ColDeltaPatchNext(arg0: *mut c_void), sift_pg_f2store_col_delta_patch_next, out arg0: *mut c_void);
leaf_request!(ColDeltaPatchesOf(index1: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_col_delta_patches_of, in arg0: *mut c_void, in arg1: *mut c_void, in index1: i32);
leaf_request!(ColKeyPreds, sift_pg_f2store_col_key_preds, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in value0: u64, in oid1: u32, in oid2: u32, in index1: i32, in index2: i32, in index3: i32, out flag0: bool);
leaf_request!(ColOps(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_col_deletes_heard, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(ColOrConsts(oid0: u32, index0: i32, arg0: *mut c_void), sift_pg_f2store_col_or_consts, out arg0: *mut c_void, out arg1: *mut c_void, out oid0: u32, out oid1: u32, out oid2: u32, out index0: i32, out index1: i32, out flag0: bool);
leaf_request!(Cube(oid0: u32, oid1: u32, arg0: *mut c_void), sift_pg_f2store_cube, in arg0: *mut c_void, out value0: u64, out value1: u64, out oid0: u32, in oid1: u32, out oid2: u32);
leaf_request!(DerivedBound(oid0: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_derived_bound, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out oid0: u32);
leaf_request!(DerivedCursorFind(value0: u64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_derived_cursor_find, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in value0: u64, in oid1: u32, in flag0: bool);
leaf_request!(DerivedDirRead(flag0: bool, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_derived_dir_read, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in flag0: bool);
leaf_request!(DerivedLedgerRead(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_derived_ledger_read, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in flag0: bool);
leaf_request!(DerivedListBindPart(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void), sift_pg_f2store_derived_list_bind_part, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void);
leaf_request!(DerivedListGranOk(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_derived_list_gran_ok, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out flag0: bool);
leaf_request!(DerivedListGranuleCurrent(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_derived_list_granule_current, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, out flag0: bool);
leaf_request!(DerivedPartShare(arg0: *mut c_void), sift_pg_f2store_derived_part_share, in arg0: *mut c_void, out cost0: f64);
leaf_request!(DerivedPlanBaseOid(oid0: u32, oid1: u32, arg0: *mut c_void), sift_pg_f2store_derived_plan_base_oid, in arg0: *mut c_void, out oid0: u32, in oid1: u32);
leaf_request!(DsmAttach(arg0: *mut c_void, value0: u64), sift_pg_f2store_dsm_attach, out arg0: *mut c_void, in value0: u64, out flag0: bool);
leaf_request!(EsQueryCxt(arg0: *mut c_void), sift_pg_f2store_es_query_cxt, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void);
leaf_request!(F24ExtWriteAllowed(arg0: *mut c_void), sift_pg_f2store_f24_ext_write_allowed, in arg0: *mut c_void, out flag0: bool);
leaf_request!(F2AggEvalConstOrRuntime(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_f2_agg_eval_const_or_runtime, in arg0: *mut c_void, in arg1: *mut c_void, out value0: u64, out flag0: bool, out flag1: bool);
leaf_request!(F2CardBuildFull(oid0: u32, flag0: bool, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_f2_card_build_full, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out oid0: u32, in flag0: bool);
leaf_request!(F2CardViewAlloc(oid1: u32, oid2: u32, oid3: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_f2_card_view_alloc, out arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32, in oid2: u32, in oid3: u32);
leaf_request!(F2DecodeKeyp(index1: i32, index2: i32, arg0: *mut c_void), sift_pg_f2store_f2_decode_keyp, out arg0: *mut c_void, in index1: i32, in index2: i32);
leaf_request!(F2DecodePayloads(index1: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_f2_decode_payloads, in arg0: *mut c_void, in arg1: *mut c_void, in index1: i32);
leaf_request!(F2DecodeView, sift_pg_f2store_f2_decode_view, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out arg3: *mut c_void, in index1: i32, in index2: i32, in index3: i32, in flag0: bool);
leaf_request!(F2DeletesHeardVer(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_f2_deletes_heard_ver, in arg0: *mut c_void, in arg1: *mut c_void, out value0: u64);
leaf_request!(F2OfferLeaf(index1: i32, arg0: *mut c_void), sift_pg_f2store_f2_offer_leaf, in arg0: *mut c_void, out index1: i32);
leaf_request!(F2PinHold(oid1: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_f2_pin_hold, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out oid1: u32, out index0: i32, out flag0: bool);
leaf_request!(F2PinRangeZone(oid0: u32, oid1: u32, oid2: u32, index0: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_f2_pin_range_zone, out arg0: *mut c_void, out arg1: *mut c_void, out number0: i64, out number1: i64, out number2: i64, out number3: i64, out oid0: u32, out oid1: u32, out oid2: u32, out index0: i32, out flag0: bool);
leaf_request!(F2PinZones(index0: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_f2_pin_zones, out arg0: *mut c_void, in arg1: *mut c_void, in index0: i32);
leaf_request!(F2PullBegin(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_f2_pull_begin, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void);
leaf_request!(F2SlabView(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_f2_slab_view, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void);
leaf_request!(F2StorePartPhys(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_f2_store_part_phys, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void);
leaf_request!(F2ViewPartOpen(index0: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_f2_view_part_open, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in index0: i32);
leaf_request!(GranuleStrs(index0: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_granule_strs, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in index0: i32);
leaf_request!(GranuleTids, sift_pg_f2store_granule_tids, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void, in oid1: u32, in index0: i32, out flag0: bool);
leaf_request!(Hdr(oid0: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_hdr, in arg0: *mut c_void, in arg1: *mut c_void, out value0: u64, out oid0: u32, out oid1: u32);
leaf_request!(HorizonReadGuard(arg0: *mut c_void), sift_pg_f2store_horizon_read_guard, in arg0: *mut c_void, out flag0: bool);
leaf_request!(I64SortUnique(oid1: u32, arg0: *mut c_void), sift_pg_f2store_i64_sort_unique, in arg0: *mut c_void, out value0: u64, in oid1: u32);
leaf_request!(IndexRescan(arg0: *mut c_void), sift_pg_index_rescan, in arg0: *mut c_void, in arg1: *mut c_void, in index1: i32);
leaf_request!(KeyDim(index0: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_key_dim, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, out arg6: *mut c_void, out arg7: *mut c_void, out arg8: *mut c_void, out arg9: *mut c_void, out value0: u64, out value1: u64, out value2: u64, out oid0: u32, out oid1: u32, out oid2: u32, out index0: i32, out index1: i32, out index2: i32, out index3: i32, out flag0: bool, out flag1: bool, out flag2: bool);
leaf_request!(Kind(oid0: u32, index0: i32, index1: i32, index2: i32, arg0: *mut c_void), sift_pg_f2store_kind, out arg0: *mut c_void, out arg1: *mut c_void, out number0: i64, out oid0: u32, out oid1: u32, out oid2: u32, out oid3: u32, out index0: i32, out index1: i32, out index2: i32, out flag0: bool, out flag1: bool, out flag2: bool, out cost0: f64);
leaf_request!(L0SlabRows(oid1: u32, index0: i32, arg0: *mut c_void), sift_pg_f2store_l0_slab_rows, in arg0: *mut c_void, out value0: u64, in oid1: u32, in index0: i32);
leaf_request!(LazyGranuleOpenDesc(oid1: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_lazy_granule_open_desc, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out oid1: u32);
leaf_request!(LeafBLateJexprMut(index1: i32, flag0: bool, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_leaf_b_late_jexpr_mut, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, out index1: i32, in flag0: bool);
leaf_request!(LeafBPpWalkQ(value0: u64, flag0: bool, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_leaf_b_pp_walk_q, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in value0: u64, in flag0: bool);
leaf_request!(ListAppendUniqueOid(oid1: u32, arg0: *mut c_void), sift_pg_f2store_list_append_unique_oid, in arg0: *mut c_void, in oid1: u32);
leaf_request!(ManifestPublishLock(arg0: *mut c_void, arg1: *mut c_void, value0: u64, value1: u64, value2: u64, value3: u64), sift_pg_f2store_manifest_publish_lock, in arg0: *mut c_void, in arg1: *mut c_void, in value0: u64, in value1: u64, in value2: u64, in value3: u64);
leaf_request!(Next(arg0: *mut c_void), sift_pg_f2store_next, out arg0: *mut c_void);
leaf_request!(ParPartEntry(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void), sift_pg_f2store_par_part_entry, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void);
leaf_request!(PartDictLoad(oid1: u32, index0: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_part_dict_load, out arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32, in index0: i32);
leaf_request!(PartGranuleDir(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_part_granule_dir, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(PartOpenDesc(flag0: bool, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_part_open_desc, out arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32, in flag0: bool);
leaf_request!(PartReadSectionBytes(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, value0: u64, value1: u64), sift_pg_f2store_part_read_section_bytes, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in value0: u64, in value1: u64);
leaf_request!(PartSection(oid1: u32, arg0: *mut c_void), sift_pg_f2store_part_section, out arg0: *mut c_void, in oid1: u32);
leaf_request!(PartSetReadPage(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_part_set_read_page, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(Partitions(arg0: *mut c_void), sift_pg_f2store_partitions, out arg0: *mut c_void, out arg1: *mut c_void, out value0: u64, out value1: u64, out value2: u64, out value3: u64, out index0: i32, out flag0: bool);
leaf_request!(PlanCacheGet(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_plan_cache_get, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(PlanCardPut(oid1: u32, index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_plan_card_put, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in oid1: u32, in index1: i32);
leaf_request!(PlanTailStats(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_plan_tail_stats, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out flag0: bool);
leaf_request!(Poison(oid0: u32, index1: i32, arg0: *mut c_void), sift_pg_f2store_poison, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out oid0: u32, out oid1: u32, out index0: i32, out index1: i32);
leaf_request!(PreaggCellCountsRead(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_preagg_cell_counts_read, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(PreaggCondParseExpr(index1: i32, index2: i32, flag0: bool, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_preagg_cond_parse_expr, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out arg3: *mut c_void, in index1: i32, in index2: i32, out flag0: bool);
leaf_request!(PreaggCostSynopsisToFamilyMeta(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_preagg_cost_synopsis_to_family_meta, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(PreaggCoverParts, sift_pg_f2store_preagg_cover_parts, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void, in arg6: *mut c_void, in arg7: *mut c_void);
leaf_request!(PreaggCubeSkippedGrans(oid0: u32, index1: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_preagg_cube_skipped_grans, in arg0: *mut c_void, in arg1: *mut c_void, out oid0: u32, in index1: i32);
leaf_request!(PreaggDeadBaked(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_preagg_dead_baked, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out flag0: bool);
leaf_request!(PreaggDistValues(oid0: u32, oid1: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_preagg_dist_values, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out oid0: u32, in oid1: u32);
leaf_request!(PreaggFamilyMetaAccum(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_preagg_family_meta_accum, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(PreaggFamilyMetaRead(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_preagg_family_meta_read, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out flag0: bool);
leaf_request!(PreaggFamilyMetaScale(cost0: f64, arg0: *mut c_void), sift_pg_f2store_preagg_family_meta_scale, in arg0: *mut c_void, in cost0: f64);
leaf_request!(PreaggGranDistBatchRead(index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_preagg_gran_dist_batch_read, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in index1: i32);
leaf_request!(PreaggGranDistRead(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_preagg_gran_dist_read, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(PreaggGranExceedsBudget(oid1: u32, index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_preagg_gran_exceeds_budget, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in oid1: u32, in index1: i32, out flag0: bool);
leaf_request!(PreaggGranLiveDirty(value0: u64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_preagg_gran_live_dirty, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in value0: u64, out flag0: bool);
leaf_request!(PreaggGranReadProjected(oid1: u32, index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_preagg_gran_read_projected, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in oid1: u32, in index1: i32);
leaf_request!(PreaggGranReadView(oid1: u32, index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_preagg_gran_read_view, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in oid1: u32, in index1: i32);
leaf_request!(PreaggGranWireLen(oid1: u32, index1: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_preagg_gran_wire_len, in arg0: *mut c_void, in arg1: *mut c_void, out value0: u64, in oid1: u32, in index1: i32);
leaf_request!(PreaggInputsAttBloom(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_preagg_inputs_att_bloom, in arg0: *mut c_void, in arg1: *mut c_void, out value0: u64);
leaf_request!(PreaggPartCubeStats(index1: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_preagg_part_cube_stats, in arg0: *mut c_void, out arg1: *mut c_void, in index1: i32);
leaf_request!(PreaggPlanIsMonthOnly(arg0: *mut c_void), sift_pg_f2store_preagg_plan_is_month_only, in arg0: *mut c_void, out flag0: bool);
leaf_request!(PreaggRecordOpen(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void), sift_pg_f2store_preagg_record_open, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void);
leaf_request!(PreaggSampleSoaCube(oid0: u32, index1: i32, cost0: f64, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_preagg_sample_soa_cube, out arg0: *mut c_void, out arg1: *mut c_void, out oid0: u32, out oid1: u32, out index1: i32, out cost0: f64);
leaf_request!(PreaggSketchMerge(index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_preagg_sketch_merge, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out arg3: *mut c_void, in index1: i32, out flag0: bool);
leaf_request!(PreaggStoredCandidates(oid1: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_preagg_stored_candidates, out arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32);
leaf_request!(PreaggStoredElemRecord(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_preagg_stored_elem_record, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(PreaggStoredImpliedPreds(index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_preagg_stored_implied_preds, out arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in index1: i32);
leaf_request!(PreaggStoredOpen(oid1: u32, index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_preagg_stored_open, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in oid1: u32, in index1: i32, out flag0: bool);
leaf_request!(PreaggStoredSort(oid1: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_preagg_stored_sort, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in oid1: u32);
leaf_request!(PreaggSummaryOpen(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_preagg_summary_open, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(PreaggVetoReason(oid1: u32, arg0: *mut c_void), sift_pg_f2store_preagg_veto_reason, out arg0: *mut c_void, in oid1: u32);
leaf_request!(Rel1064(oid0: u32, arg0: *mut c_void), sift_pg_f2store_rel_106_4, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, out value0: u64, out oid0: u32, out oid1: u32, out oid2: u32);
leaf_request!(Scan(arg0: *mut c_void), sift_pg_f2store_scan, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void);
leaf_request!(Spec(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_spec, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, out arg6: *mut c_void, out arg7: *mut c_void, out arg8: *mut c_void, out arg9: *mut c_void, out index0: i32, out index1: i32, out index2: i32, out index3: i32, out flag0: bool, out flag1: bool);
leaf_request!(StageHasPending(index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_stage_has_pending, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, in index1: i32);
leaf_request!(StarIn(arg0: *mut c_void), sift_pg_f2store_star_in, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, out index0: i32);
leaf_request!(StarIn1063(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_star_in_106_3, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(StarIn10632(oid0: u32, index0: i32, index1: i32, arg0: *mut c_void), sift_pg_f2store_star_in_106_3_2, out arg0: *mut c_void, out arg1: *mut c_void, out oid0: u32, out index0: i32, out index1: i32);
leaf_request!(StarIn10633(oid1: u32, index1: i32, index2: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_star_in_106_3_3, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in oid1: u32, in index1: i32, in index2: i32);
leaf_request!(StructReadBegin(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_struct_read_begin, out arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(UnEmitDerivePairs(oid1: u32, arg0: *mut c_void), sift_pg_f2store_un_emit_derive_pairs, in arg0: *mut c_void, in oid1: u32);
leaf_request!(Unconstify(oid0: u32, arg0: *mut c_void), sift_pg_f2store_unconstify, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out oid0: u32, out oid1: u32, out index1: i32, out flag0: bool, out flag1: bool);
leaf_request!(Vec(arg0: *mut c_void), sift_pg_f2store_vec, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, out arg6: *mut c_void, out arg7: *mut c_void, out arg8: *mut c_void, out arg9: *mut c_void, out value0: u64, out value1: u64);
leaf_request!(View(oid0: u32, flag0: bool, arg0: *mut c_void), sift_pg_f2store_view, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, out arg6: *mut c_void, out arg7: *mut c_void, out value0: u64, out value1: u64, out value2: u64, out value3: u64, out oid0: u32, out oid1: u32, out oid2: u32, out oid3: u32, out oid4: u32, out oid5: u32, out index0: i32, out index1: i32, out index2: i32, out flag0: bool, out flag1: bool, out flag2: bool, out flag3: bool, out flag4: bool);
leaf_request!(VisF2Begin(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, value0: u64), sift_pg_f2store_vis_f2_begin, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in value0: u64);
leaf_request!(VisF2Current(arg0: *mut c_void), sift_pg_f2store_vis_f2_current, in arg0: *mut c_void, out flag0: bool);
leaf_request!(VisF2Current1009(oid1: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_vis_f2_current_100_9, in arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32, out flag0: bool);
leaf_request!(VisF2Desc(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_vis_f2_desc, in arg0: *mut c_void, in arg1: *mut c_void, out flag0: bool);
leaf_request!(VisibilitymapGetStatus(oid1: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_visibilitymap_get_status, in arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32, out flag0: bool);
leaf_request!(VmDirtyBuild(oid1: u32, oid2: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_vm_dirty_build, in arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32, in oid2: u32, out flag0: bool);
leaf_request!(AggAccCombine(index0: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_agg_acc_combine, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in index0: i32);
leaf_request!(AggCellsVqualAbsentLeaf(arg0: *mut c_void), sift_pg_f2store_agg_cells_vqual_absent_leaf, in arg0: *mut c_void, out index1: i32);
leaf_request!(AggLinearFits(index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_agg_linear_fits, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out value0: u64, in index1: i32, out flag0: bool);
leaf_request!(AggMemberVatt(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_agg_member_vatt, in arg0: *mut c_void, in arg1: *mut c_void, out index1: i32, out flag0: bool);
leaf_request!(AggPreaggScopeCellMult(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_agg_preagg_scope_cell_mult, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out value0: u64);
leaf_request!(AggPreaggScopeScaleCell(oid1: u32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_agg_preagg_scope_scale_cell, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in oid1: u32, out flag0: bool);
leaf_request!(AggStarOnePass(arg0: *mut c_void), sift_pg_f2store_agg_star_one_pass, in arg0: *mut c_void, out flag0: bool);
leaf_request!(AggVisMap(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_agg_vis_map, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(AlwaysTrue(arg0: *mut c_void), sift_pg_f2store_always_true, out arg0: *mut c_void);
leaf_request!(CacheCommit, sift_pg_f2store_cache_commit, out flag0: bool);
leaf_request!(CacheRegister(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_cache_register, in arg0: *mut c_void, in arg1: *mut c_void);
leaf_request!(ColDefIsWide(arg0: *mut c_void), sift_pg_f2store_col_def_is_wide, out arg0: *mut c_void, out flag0: bool, out flag1: bool);
leaf_request!(F2ExcHas(oid1: u32, index0: i32, index1: i32, arg0: *mut c_void), sift_pg_f2store_f2_exc_has, in arg0: *mut c_void, in oid1: u32, in index0: i32, in index1: i32, out flag0: bool);
leaf_request!(F2Grans(arg0: *mut c_void), sift_pg_f2store_f2_grans, in arg0: *mut c_void, in flag0: bool);
leaf_request!(F2Grans1050(index1: i32, value0: u64, flag1: bool, arg0: *mut c_void), sift_pg_f2store_f2_grans_105_0, in arg0: *mut c_void, in value0: u64, in index1: i32, in flag0: bool, in flag1: bool);
leaf_request!(F2PinUnhold(arg0: *mut c_void), sift_pg_f2scan_f2_pin_unhold, in arg0: *mut c_void);
leaf_request!(F2Rel(arg0: *mut c_void), sift_pg_f2store_f2_rel, in arg0: *mut c_void, out flag0: bool);
leaf_request!(Grans(arg0: *mut c_void, value0: u64), sift_pg_f2store_grans, in arg0: *mut c_void, in value0: u64);
leaf_request!(GranuleFilterCompressedLiveEx(oid0: u32, index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void), sift_pg_f2store_granule_filter_compressed_live_ex, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, out oid0: u32, in index1: i32, out flag0: bool);
leaf_request!(GroupAccOfF64Sum(cost0: f64, cost1: f64, number0: i64, arg0: *mut c_void), sift_pg_f2store_group_acc_of_f64_sum, out arg0: *mut c_void, in number0: i64, in cost0: f64, in cost1: f64);
leaf_request!(Grp, sift_pg_f2store_grp, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in arg5: *mut c_void, in arg6: *mut c_void, in oid1: u32, in oid2: u32, in oid3: u32, in index1: i32);
leaf_request!(Heap(arg0: *mut c_void), sift_pg_f2store_heap, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void);
leaf_request!(HorizonReadUnguard(flag0: bool, arg0: *mut c_void), sift_pg_f2store_horizon_read_unguard, in arg0: *mut c_void, in flag0: bool);
leaf_request!(LazyGranuleLoad(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, index1: i32), sift_pg_f2store_lazy_granule_load, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out value0: u64, out index0: i32, in index1: i32);
leaf_request!(Live(index0: i32, arg0: *mut c_void), sift_pg_f2store_live, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out value0: u64, out index0: i32, out flag0: bool);
leaf_request!(Opaque(arg0: *mut c_void), sift_pg_f2store_opaque, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, out arg6: *mut c_void, out arg7: *mut c_void, out arg8: *mut c_void, out arg9: *mut c_void, out value0: u64, out value1: u64, out index0: i32, out index1: i32, out index2: i32, out index3: i32, out flag0: bool, out flag1: bool);
leaf_request!(Opaque1050(index0: i32, arg0: *mut c_void), sift_pg_f2store_opaque_105_0, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out index0: i32, out index1: i32, out index2: i32, out flag0: bool);
leaf_request!(Opaque10502(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_opaque_105_0_2, in arg0: *mut c_void, in arg1: *mut c_void, in flag0: bool);
leaf_request!(Opaque10503(flag0: bool, index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_opaque_105_0_3, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in index1: i32, in flag0: bool);
leaf_request!(Opaque10504(flag0: bool, arg0: *mut c_void), sift_pg_f2store_opaque_105_0_4, in arg0: *mut c_void, in flag0: bool);
leaf_request!(Opaque10505(flag0: bool, arg0: *mut c_void), sift_pg_f2store_opaque_105_0_5, in arg0: *mut c_void, in flag0: bool);
leaf_request!(Opaque10506(flag0: bool, index1: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_opaque_105_0_6, in arg0: *mut c_void, in arg1: *mut c_void, in index1: i32, in flag0: bool);
leaf_request!(Opaque10507(flag0: bool, index1: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_opaque_105_0_7, in arg0: *mut c_void, in arg1: *mut c_void, in index1: i32, in flag0: bool);
leaf_request!(PlanPartAnchor(oid0: u32, arg0: *mut c_void), sift_pg_f2store_plan_part_anchor, out arg0: *mut c_void, out value0: u64, out oid0: u32, out oid1: u32);
leaf_request!(PreaggCellCountsGet(oid1: u32, index1: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_preagg_cell_counts_get, in arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32, in index1: i32, out flag0: bool);
leaf_request!(PreaggCondLookup(oid1: u32, oid2: u32, oid3: u32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_preagg_cond_lookup, in arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out value0: u64, in oid1: u32, in oid2: u32, in oid3: u32, out flag0: bool);
leaf_request!(PreaggNoteElemHit(index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_preagg_note_elem_hit, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in index1: i32);
leaf_request!(PreaggRecordCoversOffer(arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void), sift_pg_f2store_preagg_record_covers_offer, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, out flag0: bool);
leaf_request!(PreaggSpanRef(arg0: *mut c_void), sift_pg_f2store_preagg_span_ref, in arg0: *mut c_void);
leaf_request!(PreaggSpanUnref(arg0: *mut c_void), sift_pg_f2store_preagg_span_unref, in arg0: *mut c_void);
leaf_request!(PredClass(arg0: *mut c_void), sift_pg_f2store_pred_class, out arg0: *mut c_void);
leaf_request!(Rel(arg0: *mut c_void), sift_pg_f2store_rel, out arg0: *mut c_void, out arg1: *mut c_void, out arg2: *mut c_void, out arg3: *mut c_void, out arg4: *mut c_void, out arg5: *mut c_void, out arg6: *mut c_void, out arg7: *mut c_void, out arg8: *mut c_void, out arg9: *mut c_void, out value0: u64, out value1: u64, out index0: i32);
leaf_request!(Set(oid1: u32, flag0: bool, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_set, in arg0: *mut c_void, in arg1: *mut c_void, in oid1: u32, in flag0: bool);
leaf_request!(SiftLazyGranule(arg0: *mut c_void), sift_pg_f2store_sift_lazy_granule, in arg0: *mut c_void, out index1: i32);
leaf_request!(Sparse(flag0: bool, arg0: *mut c_void), sift_pg_f2store_sparse, in arg0: *mut c_void, in flag0: bool);
leaf_request!(Sparse10014(arg0: *mut c_void), sift_pg_f2store_sparse_100_14, out arg0: *mut c_void, out flag0: bool, out flag1: bool, out flag2: bool, out flag3: bool);
leaf_request!(StarCursorInit(oid1: u32, index1: i32, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void), sift_pg_f2store_star_cursor_init, in arg0: *mut c_void, in arg1: *mut c_void, in arg2: *mut c_void, in arg3: *mut c_void, in arg4: *mut c_void, in oid1: u32, in index1: i32);
leaf_request!(StarKeyDim(index0: i32, index1: i32, arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_star_key_dim, out arg0: *mut c_void, out arg1: *mut c_void, out oid0: u32, out index0: i32, out index1: i32);
leaf_request!(StarPush(arg0: *mut c_void), sift_pg_f2store_star_push, in arg0: *mut c_void, out flag0: bool);
leaf_request!(Value(arg0: *mut c_void), sift_pg_f2store_value, in arg0: *mut c_void, out flag0: bool);
leaf_request!(VisPartInsertsSettled(arg0: *mut c_void, arg1: *mut c_void), sift_pg_f2store_vis_part_inserts_settled, in arg0: *mut c_void, in arg1: *mut c_void, out flag0: bool);
leaf_request!(VmDirtyFree(arg0: *mut c_void), sift_pg_f2store_vm_dirty_free, in arg0: *mut c_void);
