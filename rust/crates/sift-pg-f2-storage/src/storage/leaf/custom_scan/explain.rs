use core::ffi::c_void;
use sift_abi::handles::{
    ExprState, F2sVarFind, PlanState, ScopeShow, SiftAggBound, SiftAggGroup, SiftAggInput,
    SiftAggRangeSet, SiftAggSpec, SiftBatchSel, SiftColMetaPageData, SiftColSchema,
    SiftDerivedListCache, SiftDerivedListPart, SiftF2MemberRead, SiftKeyMap, SiftPart,
    SiftPreaggCostSynopsis, SiftPreaggGran, SiftPreaggGranNulls, SiftPreaggPart,
    SiftPreaggReadSpec, SiftScopeExecStats, SiftScopeMeta, SiftScopeSpec, SiftSpool, SiftVec,
    TwoPreaggCtx,
};
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub(super) fn sift_pg_f2exec_scope_xs_explain(p_0: *mut SiftScopeExecStats, p_1: *mut sift_abi::PgExplainState);
    pub(super) fn sift_pg_f2exec_agg_scope_show(p_0: *mut ScopeShow, p_1: *mut PlanState, p_2: *mut sift_abi::PgList, p_3: *mut sift_abi::PgExplainState);
    pub(super) fn sift_pg_f2exec_agg_scope_repair_reason(p_0: *mut *mut core::ffi::c_char, b_0: bool, b_1: bool);
    pub(super) fn sift_pg_f2exec_agg_scope_const_lists_equal(p_0: *mut sift_abi::PgList, p_1: *mut sift_abi::PgList, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_scope_key_code(p_0: *mut SiftKeyMap, i_0: *mut i64, u_0: u64, w_1: u32);
    pub(super) fn sift_pg_f2exec_scope_key_datum(p_0: *mut SiftKeyMap, i_0: i64, u_0: *mut u64, w_1: u32);
    pub(super) fn sift_pg_f2exec_es_snapshot(p_0: *mut sift_abi::PgExecutorState, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_f2s_find_var_walk(p_0: *mut sift_abi::PgNode, p_1: *mut F2sVarFind);
    pub(super) fn sift_pg_f2exec_custom_ps(p_0: *mut sift_abi::PgCustomScanState, p_1: *mut sift_abi::PgList);
    pub(super) fn sift_pg_f2exec_members_cubes(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void, i_1: i64, i_2: i64, w_1: u32, b_0: bool, b_1: bool);
    pub(super) fn sift_pg_f2exec_member_cube(p_0: *mut c_void, p_1: *mut c_void, i_0: i64, i_1: i64, i_2: i64, b_0: *mut bool, b_1: bool);
    pub(super) fn sift_pg_f2exec_added_cube(p_0: *mut c_void, p_1: *mut c_void, i_0: i64, i_1: i64, i_2: i64, b_0: *mut bool, b_1: bool);
    pub(super) fn sift_pg_f2exec_part_dirty(p_0: *mut c_void, i_0: i64, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_dead_count(p_0: *mut c_void, p_1: *mut u32, w_0: *mut u32, w_1: u32);
    pub(super) fn sift_pg_f2exec_dead_rows(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut *const sift_abi::handles::SiftScopeDictMap, w_1: u32);
    pub(super) fn sift_pg_f2exec_f2s_key_runs(p_0: *mut *mut c_void, i_0: i64, w_0: *mut u32);
    pub(super) fn sift_pg_f2exec_f2s_rowset_member_sink(p_0: *mut c_void, p_1: *mut c_void, i_0: i64, i_1: i64, i_2: i64, w_1: u32, b_0: bool, b_1: bool);
    pub(super) fn sift_pg_f2exec_slc_read_header(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_slc_read_dict(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut c_void);
    pub(super) fn sift_pg_f2exec_slc_read_key(p_0: *mut c_void, p_1: *mut c_void, p_2: *mut *mut sift_abi::handles::SiftScopeListCubeCell, i_0: i64, w_0: *mut u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_scope_bytes_read(p_0: *mut c_void, p_1: *mut c_void, i_0: i64, w_1: u32);
    pub(super) fn sift_pg_f2exec_f2_scope_close(p_0: *mut c_void);
    pub(super) fn sift_pg_f2exec_f2_scope_need(p_0: *mut c_void, p_1: *mut *mut c_void);
    pub(super) fn sift_pg_f2exec_f2_scope_rings(p_0: *mut c_void, i_0: i64, w_0: *mut u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_scope_legs(p_1: *mut sift_abi::HostRel, p_2: *mut c_void, p_3: *mut c_void, i_0: i64, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_agg_route_keys(p_1: *mut i64, p_2: *mut c_void, p_3: *mut *mut i64, i_0: i64, w_0: *mut u32, w_1: u32);
    pub(super) fn sift_pg_f2exec_f2_scope_open_plan(p_0: *mut *mut c_void, p_1: *mut c_void, p_2: *mut c_void, i_0: i64, i_1: i64, i_2: i64, w_1: u32, b_0: bool, b_1: bool);
    pub(super) fn sift_pg_f2exec_f2_scope_open_storage(p_0: *mut *mut c_void, p_1: *mut c_void, p_2: *mut i64, i_0: i64, w_1: u32);
    pub fn sift_pg_f2exec_f2s_readiness(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostSnap, i_0: *mut i64);
    pub fn sift_pg_f2exec_f2s_storage_cfg(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut c_void, p_3: *mut c_void, s_1: i32);
    pub fn sift_pg_f2exec_f2s_lists_possible(p_0: *mut c_void, p_1: *mut c_void, b_0: *mut bool);
    pub fn sift_pg_f2exec_f2s_list_value_leaf(p_0: *mut c_void, s_1: i32, b_0: *mut bool);
    pub fn sift_pg_f2exec_f2_scope_excl_ok(p_0: *mut sift_abi::HostRel, s_1: i32, s_2: i32, b_0: *mut bool);
    pub fn sift_pg_f2exec_two_payload_equal(p_0: *mut c_void, i_0: i64, s_1: i32, s_2: i32, b_0: *mut bool);
    pub fn sift_pg_f2exec_f2s_key_members(p_0: *mut c_void, p_1: *mut c_void, i_0: *mut i64);
    pub(super) fn sift_pg_f2exec_horizon_vacuum_read_begin(p_0: *mut sift_abi::HostRel, p_1: *mut c_void, p_2: *mut SiftScopeMeta, s_1: i32, s_2: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_two_hash_probe(p_0: *mut *mut c_void, p_1: *mut sift_abi::HostSlot, s_1: i32);
    pub(super) fn sift_pg_f2exec_agg_group_update_dist_cells(p_0: *mut SiftAggGroup, p_1: *mut SiftBatchSel, p_2: *mut *mut sift_abi::handles::SiftVec, p_3: *mut *mut sift_abi::handles::SiftVec, s_1: i32, b_0: bool);
    pub(super) fn sift_pg_f2exec_agg_vec_put_datum(p_0: *mut sift_abi::PgExprContext, p_1: *mut sift_abi::HostSlot, p_2: *mut ExprState, p_3: *mut SiftVec, u_0: *mut u64, w_1: u32, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_make_attrmap(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::PgNode);
    pub(super) fn sift_pg_f2exec_f2s_fresh_snapshot(p_0: *mut *mut sift_abi::HostSnap, b_0: bool);
    pub(super) fn sift_pg_f2exec_scope_specs(p_0: *mut *mut sift_abi::HostRel, s_1: i32);
    pub(super) fn sift_pg_f2exec_f2s_read_members(p_0: *mut SiftF2MemberRead, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostRel, p_3: *mut SiftScopeSpec, p_4: *mut sift_abi::HostSnap, p_5: *mut SiftKeyMap);
    pub(super) fn sift_pg_f2exec_spool_budget(p_0: *mut *mut SiftSpool, p_1: *mut c_void, u_0: u64, s_1: i32);
    pub(super) fn sift_pg_f2exec_scan_key_init(p_0: *mut sift_abi::HostIndexScan, p_1: *mut sift_abi::HostSlot, u_0: u64, w_1: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_index_beginscan(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostSnap, s_1: i32);
    #[link_name = "sift_pg_index_endscan"]
    pub fn sift_pg_f2exec_index_endscan(p_0: *mut c_void);
    pub(super) fn sift_pg_f2exec_agg_range_join_periods(p_0: *mut sift_abi::HostPlannerInfo, p_1: *mut sift_abi::HostRelOptInfo, p_2: *mut SiftAggSpec, p_3: *mut i16, b_0: *mut bool, f_0: *mut f64, f_1: *mut f64);
    pub(super) fn sift_pg_f2exec_agg_input_init_rel(p_0: *mut SiftAggInput, p_1: *mut sift_abi::HostRel, b_0: bool);
    pub(super) fn sift_pg_f2exec_agg_bounds_of(p_0: *mut sift_abi::PgNode, p_1: *mut SiftAggInput, p_2: *mut SiftAggBound, w_1: u32, s_1: *mut i32);
    pub(super) fn sift_pg_f2exec_agg_or_ranges_of(p_0: *mut sift_abi::PgNode, p_1: *mut SiftAggInput, p_2: *mut SiftAggRangeSet, w_1: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_agg_input_attno(p_0: *mut SiftAggInput, s_1: *mut i32);
    pub(super) fn sift_pg_f2exec_preagg_cost_synopsis_read_meta(p_0: *mut sift_abi::HostRel, p_1: *mut *mut SiftColMetaPageData, p_2: *mut SiftPreaggCostSynopsis, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_list_lookup_predicate(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut core::ffi::c_char, p_3: *mut *mut sift_abi::PgList, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_list_lookup_simplify_notnull_coalesce(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_abi::PgNode);
    pub(super) fn sift_pg_f2exec_list_lookup_notnull_tautology(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::PgNode, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_list_lookup_option(p_0: *mut *mut sift_abi::HostRel);
    pub(super) fn sift_pg_f2exec_derived_cache_open(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut SiftColSchema, p_3: *mut core::ffi::c_char, p_4: *mut sift_abi::HostSnap, p_5: *mut sift_abi::HostMemCtx, p_6: *mut sift_abi::HostMemTracker);
    pub(super) fn sift_pg_f2exec_derived_cache_close(p_0: *mut SiftDerivedListCache);
    pub(super) fn sift_pg_f2exec_derived_list_matches_view(p_0: *mut SiftDerivedListPart, p_1: *mut SiftDerivedListCache, w_1: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_two_preagg_sort_stored(p_0: *mut TwoPreaggCtx);
    pub(super) fn sift_pg_f2exec_par_pool_wait();
    pub(super) fn sift_pg_f2exec_preagg_stored_open_shared(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::PgList, p_3: *mut *const sift_abi::PgList, s_1: i32, s_2: i32);
    pub(super) fn sift_pg_f2exec_preagg_stored_can_open(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostRel, p_3: *mut sift_abi::PgList, s_1: i32, b_0: *mut bool);
    #[link_name = "sift_pg_open_derived_list"]
    pub(super) fn sift_pg_f2exec_derived_list_open_query(p_0: *mut *mut sift_abi::HostRel, p_1: *mut SiftPart);
    pub(super) fn sift_pg_f2exec_preagg_gran_nulls_read(p_0: *mut sift_abi::HostRel, p_1: *mut SiftPreaggPart, p_2: *mut SiftPreaggGranNulls, w_1: u32, s_1: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2exec_preagg_dist_span_read(p_0: *mut *mut sift_abi::HostRel, p_1: *mut SiftPreaggPart, u_0: u64, u_1: u64);
    pub(super) fn sift_pg_f2exec_preagg_gran_read_projected_owned(p_0: *mut sift_abi::HostRel, p_1: *mut SiftPreaggPart, p_2: *mut SiftPreaggReadSpec, p_3: *mut SiftPreaggGran, w_1: u32, s_1: i32);
    pub fn sift_pg_f2exec_preagg_stored_close(p_0: *mut c_void);
    pub fn sift_pg_f2exec_preagg_stored_close_list(p_0: *mut sift_abi::PgList);
    pub fn sift_pg_f2exec_derived_list_close(p_0: *mut c_void);
    pub fn sift_pg_f2exec_derived_list_unlock(p_0: *mut c_void);
    pub fn sift_pg_f2exec_derived_list_release(p_0: *mut *mut sift_abi::handles::SiftDerivedListPart);
    pub fn sift_pg_f2exec_derived_list_load_deps(p_0: *mut c_void);
    pub fn sift_pg_f2exec_derived_list_mvcc_bypass(p_0: *mut c_void, p_1: *mut sift_abi::HostSnap, b_0: *mut bool);
}
