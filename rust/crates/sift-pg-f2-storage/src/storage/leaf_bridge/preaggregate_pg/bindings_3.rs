use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_pg_f2store_agg_scan_src_make(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        w_1: u32,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_star_dim_try(
        p_0: *mut *mut c_void,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_time_bound_of(
        p_0: *mut *mut c_void,
        i_0: *mut i64,
        i_1: *mut i64,
        i_2: *mut i64,
        i_3: *mut i64,
        u_0: *mut u64,
        w_0: *mut u32,
        s_0: *mut i32,
        b_0: *mut bool,
        b_1: *mut bool,
        b_2: *mut bool,
        b_3: *mut bool,
        b_4: *mut bool,
        b_5: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_preagg_scope_cell_mult(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_preagg_scope_scale_cell(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        w_1: u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_linear_fits(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        s_1: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_key_bin(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_pull_begin(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_preagg_meas_acc(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        s_1: i32,
        s_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_member_path(
        p_0: *mut *mut c_void,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_value(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_opaque(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        p_3: *mut *mut c_void,
        p_4: *mut *mut c_void,
        p_5: *mut *mut c_void,
        p_6: *mut *mut c_void,
        p_7: *mut *mut c_void,
        p_8: *mut *mut c_void,
        p_9: *mut *mut c_void,
        u_0: *mut u64,
        u_1: *mut u64,
        s_0: *mut i32,
        s_1: *mut i32,
        s_2: *mut i32,
        s_3: *mut i32,
        b_0: *mut bool,
        b_1: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_opaque_105_0(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        p_3: *mut *mut c_void,
        p_4: *mut *mut c_void,
        s_0: *mut i32,
        s_1: *mut i32,
        s_2: *mut i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_opaque_105_0_2(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_grans(
        p_0: *mut c_void,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_grans_105_0(
        p_0: *mut c_void,
        u_0: u64,
        s_1: i32,
        b_0: bool,
        b_1: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_opaque_105_0_3(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        s_1: i32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_opaque_105_0_4(
        p_0: *mut c_void,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_opaque_105_0_5(
        p_0: *mut c_void,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_opaque_105_0_6(
        p_0: *mut c_void,
        p_1: *mut c_void,
        s_1: i32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_opaque_105_0_7(
        p_0: *mut c_void,
        p_1: *mut c_void,
        s_1: i32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_rel(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        p_3: *mut *mut c_void,
        p_4: *mut *mut c_void,
        p_5: *mut *mut c_void,
        p_6: *mut *mut c_void,
        p_7: *mut *mut c_void,
        p_8: *mut *mut c_void,
        p_9: *mut *mut c_void,
        u_0: *mut u64,
        u_1: *mut u64,
        s_0: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_grans(
        p_0: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_granule_filter_compressed_live_ex(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        w_0: *mut u32,
        s_1: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_stat(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_f2store_sift_lazy_granule(
        p_0: *mut c_void,
        s_1: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_chunks(
        p_0: *mut c_void,
        s_1: i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_pred_class(
        p_0: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_always_true(
        p_0: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_rel(
        p_0: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_sift_preagg_cube_desc(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_spec(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        p_3: *mut *mut c_void,
        p_4: *mut *mut c_void,
        p_5: *mut *mut c_void,
        p_6: *mut *mut c_void,
        p_7: *mut *mut c_void,
        p_8: *mut *mut c_void,
        p_9: *mut *mut c_void,
        s_0: *mut i32,
        s_1: *mut i32,
        s_2: *mut i32,
        s_3: *mut i32,
        b_0: *mut bool,
        b_1: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_key_dim(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        p_3: *mut *mut c_void,
        p_4: *mut *mut c_void,
        p_5: *mut *mut c_void,
        p_6: *mut *mut c_void,
        p_7: *mut *mut c_void,
        p_8: *mut *mut c_void,
        p_9: *mut *mut c_void,
        u_0: *mut u64,
        u_1: *mut u64,
        u_2: *mut u64,
        w_0: *mut u32,
        w_1: *mut u32,
        w_2: *mut u32,
        s_0: *mut i32,
        s_1: *mut i32,
        s_2: *mut i32,
        s_3: *mut i32,
        b_0: *mut bool,
        b_1: *mut bool,
        b_2: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_vec(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        p_3: *mut *mut c_void,
        p_4: *mut *mut c_void,
        p_5: *mut *mut c_void,
        p_6: *mut *mut c_void,
        p_7: *mut *mut c_void,
        p_8: *mut *mut c_void,
        p_9: *mut *mut c_void,
        u_0: *mut u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_class(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        u_0: *mut u64,
        u_1: *mut u64,
        u_2: *mut u64,
        w_0: *mut u32,
        w_1: *mut u32,
        w_2: *mut u32,
        w_3: *mut u32,
        w_4: *mut u32,
        s_0: *mut i32,
        s_1: *mut i32,
        s_2: *mut i32,
        s_3: *mut i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_fold_cells(
        p_0: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        w_1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_builtin_ctzll(
        p_1: *mut c_void,
        u_0: u64,
        w_1: u32,
        s_1: i32,
        b_0: bool,
        b_1: bool,
        b_2: bool,
        b_3: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_map_dim(
        p_1: *mut c_void,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg(
        p_1: *mut c_void,
        p_2: *mut c_void,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_star_key_dim(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        w_0: *mut u32,
        s_0: *mut i32,
        s_1: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_spec_nvec(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        u_0: *mut u64,
        s_0: *mut i32,
        s_1: *mut i32,
        s_2: *mut i32,
        s_3: *mut i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_kind(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        i_0: *mut i64,
        w_0: *mut u32,
        w_1: *mut u32,
        w_2: *mut u32,
        w_3: *mut u32,
        s_0: *mut i32,
        s_1: *mut i32,
        s_2: *mut i32,
        b_0: *mut bool,
        b_1: *mut bool,
        b_2: *mut bool,
        f_0: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_set(
        p_0: *mut c_void,
        p_1: *mut c_void,
        w_1: u32,
        b_0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_col_def_is_wide(
        p_0: *mut *mut c_void,
        b_0: *mut bool,
        b_1: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_cols(
        p_0: *mut *mut c_void,
        s_0: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_poison(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        w_0: *mut u32,
        w_1: *mut u32,
        s_0: *mut i32,
        s_1: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_grp(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        p_5: *mut c_void,
        p_6: *mut c_void,
        w_1: u32,
        w_2: u32,
        w_3: u32,
        s_1: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_star_in(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        p_3: *mut *mut c_void,
        p_4: *mut *mut c_void,
        p_5: *mut *mut c_void,
        s_0: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_star_in_106_3(
        p_0: *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_star_in_106_3_2(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        w_0: *mut u32,
        s_0: *mut i32,
        s_1: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_star_in_106_3_3(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        w_1: u32,
        s_1: i32,
        s_2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_cells(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        w_0: *mut u32,
        w_1: *mut u32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_rel_106_4(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        p_3: *mut *mut c_void,
        p_4: *mut *mut c_void,
        p_5: *mut *mut c_void,
        u_0: *mut u64,
        w_0: *mut u32,
        w_1: *mut u32,
        w_2: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_unconstify(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        w_0: *mut u32,
        w_1: *mut u32,
        s_1: *mut i32,
        b_0: *mut bool,
        b_1: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_offer_leaf(
        p_0: *mut c_void,
        s_1: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_scan(
        p_0: *mut *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_check_for_serializable_conflict_out_needed(
        p_0: *mut c_void,
        p_1: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_key_bin_107_0(
        p_0: *mut *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_correction_view_107_0(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_part_open_section(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_cond_open(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_cd_read(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_cd_granule_digest(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_packed_dv(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        u_0: u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_deletes_heard(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_stage_flush(p_0: *mut c_void, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_note_preagg_used(
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_derived_cursor_open(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_qual_plan_optional(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        s_1: *mut i32,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_f2_pin_dv_granule(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_4: *mut *mut c_void,
        u_0: u64,
        u_1: u64,
        b_0: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_open(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut *mut c_void,
        u_0: u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_changes(
        p_0: *mut *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_preagg_cd_prior_granule(
        p_0: *mut *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        u_0: u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_agg_qual_scankeys(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut *mut c_void,
        s_1: *mut i32,
        s_2: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_f2store_dvd_horizon_open(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
