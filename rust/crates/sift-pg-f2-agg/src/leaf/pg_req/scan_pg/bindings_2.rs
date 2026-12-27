use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_pg_f2scan_part_inserts_visible(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_l0_slab_stamp(
        p_0: *mut c_void,
        u32_0: u32,
        u64_0: u64,
        u64_1: *mut u64,
        u64_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_l0_slab_read_cols(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        b_0: *mut bool,
        u32_0: u32,
        u64_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_slab_desc_read(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        b_0: *mut bool,
        u32_0: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_cdi_snapshot_map(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut *mut c_void,
        u64_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_cdi_remap_tids(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i32_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_cdi_patch_granule(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        i32_1: i32,
        i32_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_cdi_map_patch(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        u32_0: u32,
        i32_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_cdi_walk_group(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_col_delta_patches_all(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        u32_0: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_col_delta_part_att_bloom(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        b_0: bool,
        u64_0: u64,
        u64_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_col_delta_scan_set_view(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_dv_read(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut *mut c_void,
        u32_0: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_dv_conflict_out(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_dv_visible_rows(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u32_0: *mut u32,
        u32_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_dv_refresh_desc(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_dv_mask64(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        i32_1: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_lazy_granule_open_desc(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut *mut c_void,
        u32_0: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_lazy_granule_load(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        i32_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_granule_tids(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_granule_tids_head(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i32_3: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_granule_tags(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i32_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_granule_ints(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        i32_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_granule_f8(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        i32_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_granule_strs(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i32_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_granule_point_strs(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u32_0: u32,
        i32_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_granule_point_ints(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u32_0: u32,
        i32_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_chunk_open_col(
        p_0: *mut c_void,
        i32_2: i32,
        i32_3: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_granule_str_codes_runs(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        b_0: *mut bool,
        i32_1: i32,
        i32_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_granule_exc_payload(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut *mut c_void,
        u32_0: *mut u32,
        i32_1: i32,
        i32_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_granule_array_layout_valid(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: *mut bool,
        i32_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_vec_cursor_open_key_present(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: bool,
        u32_0: u32,
        i32_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_vec_cursor_decode(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut *mut c_void,
        b_0: *mut bool,
        u32_0: u32,
        u32_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_vec_cursor_key_present(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u32_0: u32,
        u32_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_vec_cursor_close(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_rowbuf_new(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_rowbuf_sort(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_rowbuf_view(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        i32_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_rowbuf_cell(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        i32_1: i32,
        i32_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_prefetch_cols(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        b_0: bool,
        u64_0: *mut u64,
        i32_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_point_dir_cands(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        b_0: *mut bool,
        i32_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_tier_host_pf_open(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_tier_pf_enqueue(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i32_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_tier_pf_advance(
        p_0: *mut c_void,
        u64_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_tier_pf_close(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_granule_spans(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        p_6: *mut c_void,
        i32_1: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_stream_parts(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        u64_0: u64,
        u64_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_stream_ref(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_par_part_ref_set_entry(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u64_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_par_cdview_append(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u32_0: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_init_string_info(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: bool,
        i32_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_index_beginscan(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut *mut c_void,
        i32_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_index_rescan(
        p_0: *mut c_void,
        p_1: *mut c_void,
        i32_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_index_endscan(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_scan_morsel_begin(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        i32_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_par_plan_build(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_par_plan_stream(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u64_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_store_scan_open(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_store_scan_sink(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_store_scan_close(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_store_scan_next_run(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_store_part_next(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_store_scan_morsel_begin(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_f2_store_morsel_stream(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_agg_vet_begin(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_agg_vet_end(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_agg_vet_mask(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u32_0: *mut u32,
        i32_1: i32,
        i32_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_agg_vet_fetch(
        p_0: *mut c_void,
        b_0: *mut bool,
        u64_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_agg_vet_f2_row(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        b_0: *mut bool,
        u64_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_agg_vis_open(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_agg_vis_fence(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u64_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_agg_vis_free(p_0: *mut c_void, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(super) fn sift_pg_f2scan_agg_vis_part(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_agg_vis_part_all_visible(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2scan_vis_f2_current(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
