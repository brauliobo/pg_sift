use core::ffi::c_void;
use sift_abi::handles::{
    F2Scan, GranuleFilter, KeyBatch, PartBind, PartPreds, SiftAggPreagg, SiftAggSpec,
    SiftAggStarRun, SiftColDeltaGranMap, SiftColPred, SiftColPrune, SiftColSchema, SiftColValue,
    SiftDynPred, SiftF2GranOffer, SiftF2Pull, SiftF2RowWin, SiftGranuleHeader, SiftGranuleView,
    SiftLazyGranule, SiftPart, SiftPinReplayGranule, SiftPreaggCubeDesc, SiftPreaggFcols,
    SiftPreaggGran, SiftPreaggGroupHdr, SiftPreaggMeasure, SiftPreaggQual, SiftPreaggSoaGran,
    SiftPred, SiftPredSet, SiftTwoExtPlan, SiftVariantExcSummary, SiftVec, TwoPreaggCtx, TwoStarIn,
    UnRun,
};
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub(super) fn sift_pg_f2store_agg_scan_src_make(p_0: *mut UnRun, p_1: *mut SiftAggSpec, p_2: *mut SiftTwoExtPlan, w_1: u32, s_1: i32);
    pub(super) fn sift_pg_f2store_agg_star_dim_try(p_0: *mut *mut c_void, s_1: i32);
    pub(super) fn sift_pg_f2store_agg_time_bound_of(p_0: *mut *mut sift_abi::PgNode, i_0: *mut i64, i_1: *mut i64, i_2: *mut i64, i_3: *mut i64, u_0: *mut u64, w_0: *mut u32, s_0: *mut i32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool, b_3: *mut bool, b_4: *mut bool, b_5: *mut bool);
    pub(super) fn sift_pg_f2store_agg_preagg_scope_cell_mult(p_0: *mut PartBind, p_1: *mut SiftPreaggCubeDesc, p_2: *mut SiftPreaggGroupHdr, u_0: *mut u64);
    pub(super) fn sift_pg_f2store_agg_preagg_scope_scale_cell(p_0: *mut PartBind, p_1: *mut SiftAggPreagg, p_2: *mut sift_pg_base::abi::CAggAcc, w_1: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_linear_fits(p_0: *mut PartBind, p_1: *mut SiftPreaggMeasure, p_2: *mut sift_pg_base::abi::CAggAcc, u_0: *mut u64, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_key_bin(p_0: *mut SiftAggPreagg, p_1: *mut PartBind, p_2: *mut SiftVec, s_1: i32);
    pub(super) fn sift_pg_f2store_f2_pull_begin(p_0: *mut UnRun, p_1: *mut SiftF2GranOffer, p_2: *mut SiftColPred);
    pub(super) fn sift_pg_f2store_agg_preagg_meas_acc(p_0: *mut SiftAggSpec, p_1: *mut SiftPreaggCubeDesc, p_2: *mut SiftPreaggGroupHdr, p_3: *mut sift_pg_base::abi::CAggAcc, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2store_agg_member_path(p_0: *mut *mut c_void, s_1: i32);
    pub(super) fn sift_pg_f2store_value(p_0: *mut c_void, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_opaque(p_0: *mut *mut c_void, p_1: *mut *mut u64, p_2: *mut *mut u64, p_3: *mut *mut SiftPinReplayGranule, p_4: *mut *mut sift_abi::HostMemCtx, p_5: *mut *mut SiftColPred, p_6: *mut *mut SiftColPred, p_7: *mut *mut SiftColPrune, p_8: *mut *mut SiftPredSet, p_9: *mut *mut SiftF2RowWin, u_0: *mut u64, u_1: *mut u64, s_0: *mut i32, s_1: *mut i32, s_2: *mut i32, s_3: *mut i32, b_0: *mut bool, b_1: *mut bool);
    pub(super) fn sift_pg_f2store_opaque_105_0(p_0: *mut *mut c_void, p_1: *mut *mut i32, p_2: *mut *mut i32, p_3: *mut *mut bool, p_4: *mut *mut u64, s_0: *mut i32, s_1: *mut i32, s_2: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_opaque_105_0_2(p_0: *mut sift_abi::HostIndexScan, p_1: *mut f32, b_0: bool);
    pub(super) fn sift_pg_f2store_f2_grans(p_0: *mut sift_abi::HostIndexScan, b_0: bool);
    pub(super) fn sift_pg_f2store_f2_grans_105_0(p_0: *mut sift_abi::HostIndexScan, u_0: u64, s_1: i32, b_0: bool, b_1: bool);
    pub(super) fn sift_pg_f2store_opaque_105_0_3(p_0: *mut sift_abi::HostIndexScan, p_1: *mut SiftColPred, p_2: *mut u64, s_1: i32, b_0: bool);
    pub(super) fn sift_pg_f2store_opaque_105_0_4(p_0: *mut sift_abi::HostIndexScan, b_0: bool);
    pub(super) fn sift_pg_f2store_opaque_105_0_5(p_0: *mut sift_abi::HostIndexScan, b_0: bool);
    pub(super) fn sift_pg_f2store_opaque_105_0_6(p_0: *mut sift_abi::HostIndexScan, p_1: *mut SiftColPrune, s_1: i32, b_0: bool);
    pub(super) fn sift_pg_f2store_opaque_105_0_7(p_0: *mut sift_abi::HostIndexScan, p_1: *mut SiftDynPred, s_1: i32, b_0: bool);
    pub(super) fn sift_pg_f2store_rel(p_0: *mut *mut c_void, p_1: *mut *mut F2Scan, p_2: *mut *mut SiftLazyGranule, p_3: *mut *mut SiftGranuleView, p_4: *mut *mut PartPreds, p_5: *mut *mut bool, p_6: *mut *mut bool, p_7: *mut *mut core::ffi::c_char, p_8: *mut *mut bool, p_9: *mut *mut bool, u_0: *mut u64, u_1: *mut u64, s_0: *mut i32);
    pub(super) fn sift_pg_f2store_grans(p_0: *mut GranuleFilter, u_0: u64);
    pub(super) fn sift_pg_f2store_granule_filter_compressed_live_ex(p_0: *mut GranuleFilter, p_1: *mut u64, p_2: *mut u64, p_3: *mut u64, w_0: *mut u32, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_f2_stat();
    pub(super) fn sift_pg_f2store_sift_lazy_granule(p_0: *mut SiftLazyGranule, s_1: *mut i32);
    pub(super) fn sift_pg_f2store_chunks(p_0: *mut SiftGranuleHeader, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_pred_class(p_0: *mut *mut c_void);
    pub(super) fn sift_pg_f2store_always_true(p_0: *mut *mut c_void);
    pub(super) fn sift_pg_f2store_f2_rel(p_0: *mut SiftF2GranOffer, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_spec(p_0: *mut *mut c_void, p_1: *mut *mut c_void, p_2: *mut *mut SiftPreaggFcols, p_3: *mut *mut SiftAggStarRun, p_4: *mut *mut SiftPreaggCubeDesc, p_5: *mut *mut KeyBatch, p_6: *mut *mut SiftVec, p_7: *mut *mut c_void, p_8: *mut *mut i64, p_9: *mut *mut c_void, s_0: *mut i32, s_1: *mut i32, s_2: *mut i32, s_3: *mut i32, b_0: *mut bool, b_1: *mut bool);
    pub(super) fn sift_pg_f2store_key_dim(p_0: *mut *mut i32, p_1: *mut *mut c_void, p_2: *mut *mut sift_pg_base::abi::SiftKeyDict, p_3: *mut *mut sift_pg_base::abi::SiftKeyDict, p_4: *mut *mut i32, p_5: *mut *mut i32, p_6: *mut *mut SiftPreaggQual, p_7: *mut *mut i32, p_8: *mut *mut u8, p_9: *mut *mut SiftVariantExcSummary, u_0: *mut u64, u_1: *mut u64, u_2: *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, s_0: *mut i32, s_1: *mut i32, s_2: *mut i32, s_3: *mut i32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool);
    pub(super) fn sift_pg_f2store_vec(p_0: *mut *mut c_void, p_1: *mut *mut SiftVec, p_2: *mut *mut *mut SiftVec, p_3: *mut *mut *mut u8, p_4: *mut *mut u64, p_5: *mut *mut bool, p_6: *mut *mut i32, p_7: *mut *mut sift_pg_base::abi::CAggAcc, p_8: *mut *mut *mut i64, p_9: *mut *mut i32, u_0: *mut u64, u_1: *mut u64);
    pub(super) fn sift_pg_f2store_agg_class(p_0: *mut *mut c_void, p_1: *mut *mut c_void, p_2: *mut *mut SiftAggSpec, u_0: *mut u64, u_1: *mut u64, u_2: *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, w_3: *mut u32, w_4: *mut u32, s_0: *mut i32, s_1: *mut i32, s_2: *mut i32, s_3: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_fold_cells(p_0: *mut SiftAggPreagg, p_2: *mut i32, p_3: *mut sift_pg_base::abi::CAggAcc, w_1: u32);
    pub fn sift_pg_f2store_builtin_ctzll(p_1: *mut c_void, u_0: u64, w_1: u32, s_1: i32, b_0: bool, b_1: bool, b_2: bool, b_3: bool);
    pub(super) fn sift_pg_f2store_map_dim(p_1: *mut PartBind, s_1: i32);
    pub(super) fn sift_pg_f2store_agg(p_1: *mut PartBind, p_2: *mut core::ffi::c_char, s_1: i32);
    pub(super) fn sift_pg_f2store_star_key_dim(p_0: *mut *mut c_void, p_1: *mut *mut c_void, w_0: *mut u32, s_0: *mut i32, s_1: *mut i32);
    pub(super) fn sift_pg_f2store_agg_spec_nvec(p_0: *mut *mut c_void, p_1: *mut *mut sift_abi::PgList, p_2: *mut *mut SiftAggSpec, u_0: *mut u64, s_0: *mut i32, s_1: *mut i32, s_2: *mut i32, s_3: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_kind(p_0: *mut *mut c_void, p_1: *mut *mut u8, i_0: *mut i64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, w_3: *mut u32, s_0: *mut i32, s_1: *mut i32, s_2: *mut i32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool, f_0: *mut f64);
    pub(super) fn sift_pg_f2store_set(p_0: *mut SiftPred, p_1: *mut SiftColValue, w_1: u32, b_0: bool);
    pub(super) fn sift_pg_f2store_col_def_is_wide(p_0: *mut *mut sift_abi::ffi::CSiftColDef, b_0: *mut bool, b_1: *mut bool);
    pub(super) fn sift_pg_f2store_poison(p_0: *mut *mut c_void, p_1: *mut *mut SiftGranuleView, p_2: *mut *mut SiftColDeltaGranMap, w_0: *mut u32, w_1: *mut u32, s_0: *mut i32, s_1: *mut i32);
    pub(super) fn sift_pg_f2store_grp(p_0: *mut SiftF2Pull, p_1: *mut u64, p_2: *mut u32, p_3: *mut u32, p_4: *mut u32, p_5: *mut c_void, p_6: *mut u64, w_1: u32, w_2: u32, w_3: u32, s_1: i32);
    pub(super) fn sift_pg_f2store_star_in(p_0: *mut *mut c_void, p_1: *mut *mut i32, p_2: *mut *mut sift_pg_base::abi::SiftKeyDict, p_3: *mut *mut TwoStarIn, p_4: *mut *mut sift_abi::HostMemCtx, p_5: *mut *mut sift_abi::HostMemTracker, s_0: *mut i32);
    pub(super) fn sift_pg_f2store_star_in_106_3(p_0: *mut TwoPreaggCtx, p_1: *mut TwoStarIn);
    pub(super) fn sift_pg_f2store_star_in_106_3_2(p_0: *mut *mut TwoPreaggCtx, p_1: *mut *mut i64, w_0: *mut u32, s_0: *mut i32, s_1: *mut i32);
    pub(super) fn sift_pg_f2store_star_in_106_3_3(p_0: *mut TwoPreaggCtx, p_1: *mut SiftColValue, p_2: *mut i64, w_1: u32, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2store_cells(p_0: *mut *mut SiftPreaggGran, p_1: *mut *mut SiftPreaggSoaGran, w_0: *mut u32, w_1: *mut u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_rel_106_4(p_0: *mut *mut c_void, p_1: *mut *mut SiftPart, p_2: *mut *mut sift_abi::ffi::CSiftGranuleDesc, p_3: *mut *mut SiftColDeltaGranMap, p_4: *mut *mut i16, p_5: *mut *mut SiftColSchema, u_0: *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32);
    pub(super) fn sift_pg_f2store_unconstify(p_0: *mut *mut c_void, p_1: *mut *mut c_void, p_2: *mut *mut c_void, w_0: *mut u32, w_1: *mut u32, s_1: *mut i32, b_0: *mut bool, b_1: *mut bool);
    pub(super) fn sift_pg_f2store_f2_offer_leaf(p_0: *mut SiftF2GranOffer, s_1: *mut i32);
    pub(super) fn sift_pg_f2store_scan(p_0: *mut *mut c_void, p_1: *mut *mut sift_abi::HostRel, p_2: *mut *mut sift_abi::HostSnap);
    pub fn sift_pg_f2store_check_for_serializable_conflict_out_needed(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostSnap, b_0: *mut bool);
    pub fn sift_pg_f2store_agg_key_bin_107_0(p_0: *mut *mut c_void, u_0: u64);
    pub fn sift_pg_f2store_agg_correction_view_107_0(p_0: *mut c_void, p_1: *mut bool, p_2: *mut *mut c_void);
    pub fn sift_pg_f2store_preagg_part_open_section(p_0: *mut *mut sift_abi::HostRel, p_1: *mut c_void, u_0: u64);
    pub fn sift_pg_f2store_preagg_cond_open(p_0: *mut *mut sift_abi::HostRel, p_1: *mut c_void);
    pub fn sift_pg_f2store_preagg_cd_read(p_0: *mut *mut sift_abi::HostRel, p_1: *mut c_void, p_2: *mut c_void);
    pub fn sift_pg_f2store_preagg_cd_granule_digest(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut *mut c_void, u_0: u64);
    pub fn sift_pg_f2store_preagg_packed_dv(p_0: *mut *mut c_void, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, u_0: u64, u_1: u64);
    pub fn sift_pg_f2store_f2_deletes_heard(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostSnap, b_0: *mut bool);
    #[link_name = "sift_pg_f2scan_stage_flush"]
    pub fn sift_pg_f2store_stage_flush(p_0: *mut sift_abi::HostRel);
    pub fn sift_pg_f2store_agg_note_preagg_used(u_0: u64);
    pub fn sift_pg_f2store_derived_cursor_open(p_0: *mut *mut sift_abi::HostRel, p_1: *mut c_void, p_2: *mut c_void);
    pub fn sift_pg_f2store_agg_qual_plan_optional(p_0: *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut *mut sift_abi::PgList, p_3: *mut *mut sift_abi::PgList, s_1: *mut i32, b_0: *mut bool);
    pub fn sift_pg_f2store_f2_pin_dv_granule(p_0: *mut sift_abi::HostRel, p_1: *mut c_void, p_2: *mut c_void, p_4: *mut *mut c_void, u_0: u64, u_1: u64, b_0: *mut bool);
    pub fn sift_pg_f2store_open(p_0: *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut c_void, p_3: *mut c_void, p_4: *mut *mut c_void, u_0: u64, u_1: u64);
    pub fn sift_pg_f2store_changes(p_0: *mut *mut c_void, u_0: u64);
    pub fn sift_pg_f2store_preagg_cd_prior_granule(p_0: *mut *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut c_void, p_3: *mut u64, u_0: u64, u_1: u64);
    pub fn sift_pg_f2store_agg_qual_scankeys(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::PgList, p_2: *mut sift_abi::PgList, p_3: *mut c_void, p_4: *mut *mut c_void, s_1: *mut i32, s_2: *mut i32);
    pub fn sift_pg_f2store_dvd_horizon_open(p_0: *mut c_void);
}
