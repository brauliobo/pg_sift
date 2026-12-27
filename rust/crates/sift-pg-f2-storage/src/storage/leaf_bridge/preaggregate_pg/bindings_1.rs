use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_pg_f2store_agg_vis_map(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_vis_f2_begin(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_heap(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_sparse(
        p_0: *mut c_void,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_vis_part_inserts_settled(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_vis_f2_desc(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_vis_f2_current(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_col_ops(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_deletes_heard_ver(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_vis_f2_current_100_9(
        p_0: *mut c_void,
        p_1: *mut c_void,
        w_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_vet_fetch(
        p_0: *mut c_void,
        u_0: u64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_visibilitymap_get_status(
        p_0: *mut c_void,
        p_1: *mut c_void,
        w_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_vm_dirty_build(
        p_0: *mut c_void,
        p_1: *mut c_void,
        w_1: u32,
        w_2: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_vm_dirty_free(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_sparse_100_14(
        p_0: *mut *mut c_void,
        b_0: *mut bool,
        b_1: *mut bool,
        b_2: *mut bool,
        b_3: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_cache_room(
        u_0: u64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_cache_register(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_cache_commit(b_0: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_acc_combine(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_live(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        u_0: *mut u64,
        s_0: *mut i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_col_meta_read_tail_inline(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut c_void,
        u_0: u64,
        u_1: *mut u64,
        u_2: *mut u64,
        u_3: *mut u64,
        u_4: *mut u64,
        u_5: *mut u64,
        u_6: *mut u64,
        w_0: *mut u32,
        w_1: *mut u32,
        w_2: *mut u32,
        s_1: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_col_meta_read_tail(
        p_0: *mut c_void,
        p_2: *mut c_void,
        u_0: u64,
        u_1: *mut u64,
        u_2: *mut u64,
        u_3: *mut u64,
        u_4: *mut u64,
        u_5: *mut u64,
        u_6: *mut u64,
        w_0: *mut u32,
        w_1: *mut u32,
        w_2: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_col_meta_read_inline(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        u_2: *mut u64,
        u_3: *mut u64,
        u_4: *mut u64,
        u_5: *mut u64,
        u_6: *mut u64,
        w_0: *mut u32,
        w_1: *mut u32,
        w_2: *mut u32,
        s_1: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_partitions(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        u_0: *mut u64,
        u_1: *mut u64,
        u_2: *mut u64,
        u_3: *mut u64,
        s_0: *mut i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_card_view_alloc(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        w_1: u32,
        w_2: u32,
        w_3: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_view(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        p_3: *mut *mut c_void,
        p_4: *mut *mut c_void,
        p_5: *mut *mut c_void,
        p_6: *mut *mut c_void,
        p_7: *mut *mut c_void,
        u_0: *mut u64,
        u_1: *mut u64,
        u_2: *mut u64,
        u_3: *mut u64,
        w_0: *mut u32,
        w_1: *mut u32,
        w_2: *mut u32,
        w_3: *mut u32,
        w_4: *mut u32,
        w_5: *mut u32,
        s_0: *mut i32,
        s_1: *mut i32,
        s_2: *mut i32,
        b_0: *mut bool,
        b_1: *mut bool,
        b_2: *mut bool,
        b_3: *mut bool,
        b_4: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f24_ext_write_allowed(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_struct_read_begin(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_card_build_full(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        w_0: *mut u32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_manifest_publish_lock(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        u_1: u64,
        u_2: u64,
        u_3: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_dsm_attach(
        p_0: *mut *mut c_void,
        u_0: u64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_plan_part_anchor(
        p_0: *mut *mut c_void,
        u_0: *mut u64,
        w_0: *mut u32,
        w_1: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_card_leaf(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        w_0: *mut u32,
        w_1: *mut u32,
        s_0: *mut i32,
        s_1: *mut i32,
        s_2: *mut i32,
        b_0: *mut bool,
        b_1: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_plan_cache_get(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_slab_view(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_part_section(
        p_0: *mut *mut c_void,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_part_read_section_bytes(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        u_0: u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_part_read_section(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_part_granule_dir(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_part_open_desc(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        w_1: u32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_part_dict_load(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        w_1: u32,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_pin_zones(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_pin_range_zone(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        i_0: *mut i64,
        i_1: *mut i64,
        i_2: *mut i64,
        i_3: *mut i64,
        w_0: *mut u32,
        w_1: *mut u32,
        w_2: *mut u32,
        s_0: *mut i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_pin_hold(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        p_3: *mut *mut c_void,
        w_1: *mut u32,
        s_0: *mut i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_pin_unhold(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_exc_has(
        p_0: *mut c_void,
        w_1: u32,
        s_0: i32,
        s_1: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_l0_slab_rows(
        p_0: *mut c_void,
        u_0: *mut u64,
        w_1: u32,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_lazy_granule_open_desc(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        w_1: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_lazy_granule_load(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        s_0: *mut i32,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_granule_tids(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        w_1: u32,
        s_0: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_granule_strs(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_pdel_idx_has(
        p_0: *mut c_void,
        u_0: u64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_decode_keyp(
        p_0: *mut *mut c_void,
        s_1: i32,
        s_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_decode_view(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut *mut c_void,
        s_1: i32,
        s_2: i32,
        s_3: i32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_decode_payloads(
        p_0: *mut c_void,
        p_1: *mut c_void,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_col_delta_patches_of(
        p_0: *mut c_void,
        p_1: *mut c_void,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_col_delta_patch_next(
        p_0: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_par_part_entry(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_next(p_0: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_f2store_close(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_view_part_open(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        s_0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_derived_link_gen(
        p_1: *mut *mut c_void,
        u_0: *mut u64,
        u_1: *mut u64,
        u_2: *mut u64,
        w_0: *mut u32,
        w_1: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_hdr(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        w_0: *mut u32,
        w_1: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_cube(
        p_0: *mut c_void,
        u_0: *mut u64,
        u_1: *mut u64,
        w_0: *mut u32,
        w_1: u32,
        w_2: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_cost_synopsis_to_family_meta(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_derived_ledger_read(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_derived_meta_has_dir(
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_derived_dir_read(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_derived_record(
        p_0: *mut *mut c_void,
        p_2: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_derived_get(
        p_0: *mut *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_derived_cursor_find(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: u64,
        w_1: u32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_horizon_read_guard(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_horizon_read_unguard(
        p_0: *mut c_void,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_summary_open(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_part_cube_stats(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
