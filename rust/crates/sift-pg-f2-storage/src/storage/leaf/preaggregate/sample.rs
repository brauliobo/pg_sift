use core::ffi::c_void;
use sift_abi::handles::{
    AggBind, AggVisMap, Expr, Interval, PartBind, SiftAggCall, SiftAggDerive, SiftAggElemEval,
    SiftAggGroup, SiftAggPgExpr, SiftAggPgIn, SiftAggPgItem, SiftAggPipe, SiftAggPreagg,
    SiftAggScanStats, SiftAggSpec, SiftAggStarRun, SiftAggVet, SiftBatchSel, SiftClause,
    SiftColPred, SiftColSchema, SiftDerivedListBindCtx, SiftDerivedListPart, SiftDerivedRecord,
    SiftF2GranOffer, SiftF2Store, SiftPart, SiftPreaggCellCounts, SiftPreaggCondEntry,
    SiftPreaggCovReq, SiftPreaggCubeDesc, SiftPreaggDistRef, SiftPreaggElemBind,
    SiftPreaggFamilyMeta, SiftPreaggGran, SiftPreaggGranCount, SiftPreaggIndexSpec,
    SiftPreaggMeasure, SiftPreaggPart, SiftPreaggPredBind, SiftPreaggReadSpec, SiftPreaggSketchRef,
    SiftPreaggSpan, SiftPreaggStored, SiftPreaggVqual, SiftScopeRouter, SiftStarDim, SiftUnEmit,
    SiftVec, SiftVxOut,
};
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub(super) fn sift_pg_f2store_preagg_sample_soa_cube(p_0: *mut *mut sift_abi::HostRel, p_1: *mut *mut SiftPreaggPart, w_0: *mut u32, w_1: *mut u32, s_1: *mut i32, f_0: *mut f64);
    pub(super) fn sift_pg_f2store_preagg_family_meta_read(p_0: *mut sift_abi::HostRel, p_1: *mut SiftPart, p_2: *mut SiftPreaggFamilyMeta, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_preagg_family_meta_scale(p_0: *mut SiftPreaggFamilyMeta, f_0: f64);
    pub(super) fn sift_pg_f2store_preagg_family_meta_accum(p_0: *mut SiftPreaggFamilyMeta, p_1: *mut SiftPreaggFamilyMeta);
    pub(super) fn sift_pg_f2store_derived_part_share(p_0: *mut SiftDerivedRecord, f_0: *mut f64);
    pub(super) fn sift_pg_f2store_preagg_gran_dist_read(p_0: *mut *mut c_void, p_1: *mut SiftPreaggDistRef);
    pub(super) fn sift_pg_f2store_preagg_gran_dist_batch_read(p_0: *mut SiftPreaggGran, p_1: *mut *const sift_abi::handles::SiftPreaggDistRef, p_2: *mut *const u8, s_1: i32);
    pub(super) fn sift_pg_f2store_preagg_dist_values(p_0: *mut SiftPreaggDistRef, p_1: *mut u8, p_2: *mut i64, w_0: *mut u32, w_1: u32);
    pub(super) fn sift_pg_f2store_preagg_sketch_merge(p_0: *mut PartBind, p_1: *mut SiftPreaggGran, p_2: *mut SiftPreaggSketchRef, p_3: *mut *mut sift_pg_base::abi::CAggAcc, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_preagg_cond_lookup(p_0: *mut PartBind, p_1: *mut *mut SiftPreaggMeasure, p_2: *mut *mut SiftPreaggCondEntry, u_0: *mut u64, w_1: u32, w_2: u32, w_3: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_preagg_cond_parse_expr(p_0: *mut SiftAggPreagg, p_1: *mut SiftF2GranOffer, p_2: *mut PartBind, p_3: *mut *mut AggBind, s_1: i32, s_2: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_correction_view(p_0: *mut SiftPreaggCubeDesc, p_1: *mut SiftF2GranOffer, p_2: *mut SiftPreaggGran, p_3: *mut bool, p_4: *mut u16, p_5: *mut i64, p_6: *mut bool, w_1: u32, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_group_acc_of_f64_sum(p_0: *mut *mut sift_pg_base::abi::CAggAcc, i_0: i64, f_0: f64, f_1: f64);
    pub(super) fn sift_pg_f2store_preagg_span_unref(p_0: *mut SiftPreaggSpan);
    pub(super) fn sift_pg_f2store_preagg_span_ref(p_0: *mut SiftPreaggSpan);
    pub(super) fn sift_pg_f2store_preagg_note_elem_hit(p_0: *mut SiftPreaggStored, p_1: *mut SiftF2GranOffer, p_2: *mut SiftAggScanStats, s_1: i32);
    pub(super) fn sift_pg_f2store_preagg_cell_counts_get(p_0: *mut SiftPreaggCellCounts, p_1: *mut SiftPreaggGranCount, w_1: u32, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_preagg_record_covers_offer(p_0: *mut SiftPreaggStored, p_1: *mut SiftDerivedRecord, p_2: *mut SiftF2GranOffer, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_preagg_gran_wire_len(p_0: *mut sift_abi::HostRel, p_1: *mut SiftPreaggPart, u_0: *mut u64, w_1: u32, s_1: i32);
    pub(super) fn sift_pg_f2store_preagg_gran_live_dirty(p_0: *mut SiftPreaggStored, p_1: *mut SiftDerivedRecord, p_2: *mut SiftF2GranOffer, p_3: *mut sift_abi::PgBitmapset, u_0: u64, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_preagg_cell_counts_read(p_0: *mut *mut sift_abi::HostRel, p_1: *mut SiftPart);
    pub(super) fn sift_pg_f2store_preagg_stored_implied_preds(p_0: *mut *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut SiftColSchema, p_3: *mut SiftColPred, s_1: i32);
    pub(super) fn sift_pg_f2store_preagg_stored_sort(p_0: *mut sift_abi::PgList, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostRel, p_3: *mut SiftPreaggCovReq, w_1: u32);
    pub(super) fn sift_pg_f2store_preagg_dead_baked(p_0: *mut SiftPreaggStored, p_1: *mut SiftDerivedRecord, p_2: *mut SiftF2GranOffer, b_0: *mut bool);
    pub fn sift_pg_f2store_preagg_gran_read_view(p_0: *mut sift_abi::HostRel, p_1: *mut c_void, p_2: *mut c_void, w_1: u32, s_1: i32);
    pub fn sift_pg_f2store_preagg_gran_read_projected(p_0: *mut sift_abi::HostRel, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, w_1: u32, s_1: i32);
    pub(super) fn sift_pg_f2store_preagg_gran_exceeds_budget(p_0: *mut sift_abi::HostRel, p_1: *mut SiftPreaggPart, p_2: *mut SiftPreaggReadSpec, w_1: u32, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_preagg_cube_skipped_grans(p_0: *mut sift_abi::HostRel, p_1: *mut SiftPreaggPart, w_0: *mut u32, s_1: i32);
    pub(super) fn sift_pg_f2store_preagg_stored_open(p_0: *mut SiftPreaggStored, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostRel, p_3: *mut sift_abi::PgList, w_1: u32, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_preagg_record_open(p_0: *mut *mut c_void, p_1: *mut sift_abi::HostRel, p_2: *mut SiftPart, p_3: *mut SiftDerivedRecord, p_4: *mut SiftF2GranOffer);
    pub(super) fn sift_pg_f2store_preagg_stored_elem_record(p_0: *mut *mut c_void, p_1: *mut SiftF2GranOffer);
    pub(super) fn sift_pg_f2store_preagg_cover_parts(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostSnap, p_3: *mut SiftScopeRouter, p_4: *mut sift_abi::PgList, p_5: *mut *const u64, p_6: *mut i32, p_7: *mut c_void);
    pub(super) fn sift_pg_f2store_preagg_stored_candidates(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_abi::PgList, w_1: u32);
    pub(super) fn sift_pg_f2store_preagg_veto_reason(p_0: *mut *mut sift_abi::PgList, w_1: u32);
    pub(super) fn sift_pg_f2store_preagg_plan_is_month_only(p_0: *mut SiftPreaggIndexSpec, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_preagg_inputs_att_bloom(p_0: *mut sift_abi::PgBitmapset, p_1: *mut SiftF2Store, u_0: *mut u64);
    pub(super) fn sift_pg_f2store_agg_preagg_reads_for_aggs(p_0: *mut SiftPreaggStored, p_1: *mut SiftDerivedRecord, p_2: *mut SiftF2GranOffer, p_3: *mut SiftPreaggCubeDesc, p_4: *mut sift_pg_base::abi::SiftKeyDict, p_5: *mut SiftAggCall, p_6: *mut i32, p_7: *mut sift_abi::PgBitmapset, p_8: *mut SiftPreaggGran, u_0: u64, s_1: i32, s_2: i32, b_0: *mut bool, b_1: bool, b_2: bool);
    pub(super) fn sift_pg_f2store_derived_bound(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostRel, w_0: *mut u32);
    pub(super) fn sift_pg_f2store_derived_plan_base_oid(p_0: *mut sift_abi::HostRel, w_0: *mut u32, w_1: u32);
    pub(super) fn sift_pg_f2store_derived_list_gran_ok(p_0: *mut SiftDerivedListPart, p_1: *mut SiftPreaggPredBind, p_2: *mut SiftF2GranOffer, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_derived_list_granule_current(p_0: *mut SiftDerivedListBindCtx, p_1: *mut SiftDerivedListPart, p_2: *mut SiftF2GranOffer, p_3: *mut SiftDerivedRecord, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_derived_list_bind_part(p_0: *mut *mut c_void, p_1: *mut SiftF2GranOffer, p_2: *mut sift_abi::HostRel, p_3: *mut SiftPart, p_4: *mut SiftPreaggStored, p_5: *mut SiftDerivedRecord);
    pub(super) fn sift_pg_f2store_agg_preagg_rows_known(p_0: *mut SiftAggVet, p_1: *mut AggVisMap, p_2: *mut SiftF2GranOffer, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_preagg_vqual_absence(p_0: *mut SiftPreaggVqual, p_1: *mut SiftF2GranOffer, w_0: *mut u32);
    pub(super) fn sift_pg_f2store_agg_preagg_map_vqual_bind(p_0: *mut SiftPreaggElemBind, p_1: *mut SiftAggSpec, p_2: *mut SiftF2GranOffer, p_3: *mut SiftStarDim, p_4: *mut sift_abi::PgList, p_5: *mut sift_abi::HostMemCtx, s_1: i32, s_2: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_preagg_map_injective(p_0: *mut SiftAggSpec, p_1: *mut SiftUnEmit, p_2: *mut SiftAggElemEval, p_3: *mut SiftAggPipe, p_4: *mut sift_pg_base::abi::SiftGranuleDict, p_5: *mut sift_abi::HostMemCtx, p_6: *mut u64, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_derived_preagg_catalog_def(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostRel);
    pub(super) fn sift_pg_f2store_agg_spec_range_days(p_0: *mut sift_abi::HostPlannerInfo, p_1: *mut sift_abi::HostRelOptInfo, p_2: *mut sift_abi::HostRel, p_3: *mut sift_abi::HostRel, p_4: *mut SiftAggSpec, b_0: *mut bool, f_0: *mut f64, f_1: *mut f64, f_2: *mut f64);
    pub(super) fn sift_pg_f2store_i64_sort_unique(p_0: *mut i64, u_0: *mut u64, w_1: u32);
    pub(super) fn sift_pg_f2store_agg_group_merge_cells(p_0: *mut SiftAggGroup, p_1: *mut sift_pg_base::abi::CAggAcc);
    pub(super) fn sift_pg_f2store_agg_group_update_cells(p_0: *mut SiftAggGroup, p_1: *mut SiftBatchSel, p_2: *mut *mut sift_abi::handles::SiftVec, p_3: *mut *mut sift_abi::handles::SiftVec, p_4: *mut sift_pg_base::abi::CAggAcc);
    pub(super) fn sift_pg_f2store_agg_group_update_cells_prov(p_0: *mut SiftAggGroup, p_1: *mut SiftBatchSel, p_2: *mut *mut sift_abi::handles::SiftVec, p_3: *mut *mut sift_abi::handles::SiftVec, p_4: *mut sift_pg_base::abi::CAggAcc, p_5: *mut u8, u_0: u64);
    pub(super) fn sift_pg_f2store_agg_group_merge_dist(p_0: *mut SiftAggGroup, p_1: *mut *mut sift_abi::handles::SiftVec, p_2: *mut SiftVec, w_1: u32, s_1: i32);
    pub(super) fn sift_pg_f2store_agg_group_update_dist_cells_prov(p_0: *mut SiftAggGroup, p_1: *mut SiftBatchSel, p_2: *mut *mut sift_abi::handles::SiftVec, p_3: *mut *mut sift_abi::handles::SiftVec, u_0: u64, s_1: i32);
    pub(super) fn sift_pg_f2store_agg_group_update_dist_batch(p_0: *mut SiftAggGroup, p_1: *mut i32, p_2: *mut SiftBatchSel, p_3: *mut *mut sift_abi::handles::SiftVec, p_4: *mut *mut sift_abi::handles::SiftVec, s_1: i32, b_0: bool);
    pub(super) fn sift_pg_f2store_agg_preagg_merge_cells(p_0: *mut SiftAggPreagg, p_1: *mut PartBind, p_2: *mut SiftPreaggGran, p_3: *mut i32, p_4: *mut sift_pg_base::abi::CAggAcc, s_1: i32);
    pub(super) fn sift_pg_f2store_agg_preagg_cells_to(p_0: *mut SiftAggGroup, p_1: *mut PartBind, p_2: *mut *mut sift_abi::handles::SiftVec, p_3: *mut sift_pg_base::abi::CAggAcc, w_1: u32);
    pub(super) fn sift_pg_f2store_agg_clause_bind(p_0: *mut sift_abi::PgList, p_1: *mut SiftAggSpec, p_2: *mut SiftClause, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_elem_eval(p_0: *mut SiftAggElemEval, p_1: *mut SiftVec, p_2: *mut u64, w_1: u32);
    pub(super) fn sift_pg_f2store_agg_elem_eval_open(p_0: *mut *mut sift_abi::PgList);
    pub(super) fn sift_pg_f2store_agg_elem_cells_ok_f2(p_0: *mut SiftAggSpec, p_1: *mut SiftAggElemEval, p_2: *mut u64, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_elem_eval_where_mask(p_0: *mut SiftAggElemEval, p_1: *mut c_void, p_2: *mut SiftPreaggCubeDesc, p_3: *mut u8, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_elem_eval_where_eq_str(p_0: *mut SiftAggElemEval, p_1: *mut *mut core::ffi::c_char, w_1: *mut u32, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_un_emit_derive_pairs(p_0: *mut SiftUnEmit, w_1: u32);
    #[link_name = "sift_pg_f2scan_un_emit_pg_pairs"]
    pub fn sift_pg_f2store_un_emit_pg_pairs(p_0: *mut c_void, s_1: i32);
    #[link_name = "sift_pg_f2scan_un_emit_arith_pairs"]
    pub fn sift_pg_f2store_un_emit_arith_pairs(p_0: *mut c_void, w_1: u32, s_1: i32);
    pub(super) fn sift_pg_f2store_agg_pgexpr_derive(p_0: *mut SiftAggPgExpr, p_1: *mut *const sift_abi::handles::SiftVec, p_2: *mut SiftBatchSel, p_3: *mut SiftVxOut);
    pub(super) fn sift_pg_f2store_agg_pgexpr_vars(p_0: *mut Expr, p_1: *mut *mut sift_abi::PgList, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_pgexpr_of(p_0: *mut *mut c_void, p_1: *mut SiftAggDerive, p_2: *mut SiftAggPgItem, p_3: *mut SiftAggPgIn);
    pub(super) fn sift_pg_f2store_agg_month_invariant_derive(p_0: *mut SiftAggSpec, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_month_expr_jexpr(p_0: *mut SiftAggSpec, p_1: *mut c_void, p_2: *mut i32, p_3: *mut i32, p_4: *mut Interval, s_1: i32, s_2: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_month_expr_derive(p_0: *mut SiftAggSpec, p_1: *mut c_void, p_2: *mut i32, p_3: *mut Interval, s_1: i32, s_2: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_star_push(p_0: *mut SiftStarDim, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_star_one_pass(p_0: *mut SiftAggStarRun, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_star_cursor_init(p_0: *mut SiftStarDim, p_1: *mut u64, p_2: *mut SiftVec, p_3: *mut c_void, p_4: *mut c_void, w_1: u32, s_1: i32);
}
