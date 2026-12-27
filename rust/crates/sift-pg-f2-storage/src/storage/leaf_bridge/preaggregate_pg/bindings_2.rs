use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_pg_f2store_preagg_sample_soa_cube(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        w_0: *mut u32,
        w_1: *mut u32,
        s_1: *mut i32,
        f_0: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_family_meta_read(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_family_meta_scale(
        p_0: *mut c_void,
        f_0: f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_family_meta_accum(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_derived_part_share(
        p_0: *mut c_void,
        f_0: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_gran_dist_read(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_gran_dist_batch_read(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_dist_values(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        w_0: *mut u32,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_sketch_merge(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut *mut c_void,
        s_1: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_cond_lookup(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        u_0: *mut u64,
        w_1: u32,
        w_2: u32,
        w_3: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_cond_parse_expr(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut *mut c_void,
        s_1: i32,
        s_2: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_correction_view(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        p_6: *mut c_void,
        w_1: u32,
        s_1: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_group_acc_of_f64_sum(
        p_0: *mut *mut c_void,
        i_0: i64,
        f_0: f64,
        f_1: f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_span_unref(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_span_ref(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_note_elem_hit(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_cell_counts_get(
        p_0: *mut c_void,
        p_1: *mut c_void,
        w_1: u32,
        s_1: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_record_covers_offer(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_gran_wire_len(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        w_1: u32,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_gran_live_dirty(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        u_0: u64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_cell_counts_read(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_stored_implied_preds(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_stored_sort(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_dead_baked(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_gran_read_view(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        w_1: u32,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_gran_read_projected(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        w_1: u32,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_gran_exceeds_budget(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        w_1: u32,
        s_1: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_cube_skipped_grans(
        p_0: *mut c_void,
        p_1: *mut c_void,
        w_0: *mut u32,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_stored_open(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        w_1: u32,
        s_1: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_record_open(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_stored_elem_record(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_cover_parts(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        p_6: *mut c_void,
        p_7: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_stored_candidates(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_veto_reason(
        p_0: *mut *mut c_void,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_plan_is_month_only(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_inputs_att_bloom(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_preagg_reads_for_aggs(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        p_6: *mut c_void,
        p_7: *mut c_void,
        p_8: *mut c_void,
        u_0: u64,
        s_1: i32,
        s_2: i32,
        b_0: *mut bool,
        b_1: bool,
        b_2: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_derived_bound(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        w_0: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_derived_plan_base_oid(
        p_0: *mut c_void,
        w_0: *mut u32,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_derived_list_gran_ok(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_derived_list_granule_current(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_derived_list_bind_part(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_preagg_rows_known(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_preagg_vqual_absence(
        p_0: *mut c_void,
        p_1: *mut c_void,
        w_0: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_preagg_map_vqual_bind(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        s_1: i32,
        s_2: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_preagg_map_injective(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        p_6: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_derived_preagg_catalog_def(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_spec_range_days(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        b_0: *mut bool,
        f_0: *mut f64,
        f_1: *mut f64,
        f_2: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_i64_sort_unique(
        p_0: *mut c_void,
        u_0: *mut u64,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_group_merge_cells(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_group_update_cells(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_group_update_cells_prov(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_group_merge_dist(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        w_1: u32,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_group_update_dist_cells_prov(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        u_0: u64,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_group_update_dist_batch(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        s_1: i32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_preagg_merge_cells(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_preagg_cells_to(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_clause_bind(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_elem_eval(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_elem_eval_open(
        p_0: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_elem_cells_ok_f2(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_elem_eval_where_mask(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        s_1: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_elem_eval_where_eq_str(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        w_1: *mut u32,
        s_1: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_un_emit_derive_pairs(
        p_0: *mut c_void,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_un_emit_pg_pairs(
        p_0: *mut c_void,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_un_emit_arith_pairs(
        p_0: *mut c_void,
        w_1: u32,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_pgexpr_derive(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_pgexpr_vars(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_pgexpr_of(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_month_invariant_derive(
        p_0: *mut c_void,
        s_1: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_month_expr_jexpr(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        s_1: i32,
        s_2: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_month_expr_derive(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        s_1: i32,
        s_2: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_star_push(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_star_one_pass(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_star_cursor_init(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        w_1: u32,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
