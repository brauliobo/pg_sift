use core::ffi::c_void;
use sift_abi::handles::{
    FileSet, Integer, ResourceOwnerData, SiftColDeltaGranMap, SiftColMetaPageData, SiftDeltaReader,
    SiftDeltaStats, SiftDerivedRecord, SiftF2ColMap, SiftF2KeySet, SiftF2Rel, SiftF2ScopeParts,
    SiftF2Store, SiftParLeader, SiftPartReadPage, SiftPartTailView, SiftPartitionEntry,
    SiftPendDelIndex, SiftPlanSnapshot, SiftPreaggCubeDesc, SiftPreaggPart, SiftScopeCursor,
    SiftScopeListMeasures, SiftScopePairMap, SiftScopeReconcileCost, SiftScopeSpec, SiftScopeSpecs,
    SiftScopeStorage, SiftU64Set, String,
};
unsafe extern "C" {
    #[cfg(feature = "testing")]
    pub(super) fn sift_f2s_pg_note_dir_load();
    #[cfg(feature = "testing")]
    pub(super) fn sift_f2s_pg_meta_is_f2(p0: *mut sift_abi::HostRel) -> u64;
}
sift_pg_base::pg_extern! {
    pub(super) fn sift_f2s_pg_debug2(p0: *const c_void) -> u64;
    pub(super) fn sift_f2s_pg_debug2_enabled() -> u64;
    #[cfg(feature = "testing")]
    pub(super) fn sift_f2s_pg_usage_snap(out7: *mut i64);
    pub(super) fn sift_f2s_pg_debug1(p0: *const core::ffi::c_char) -> u64;
    pub(super) fn sift_f2s_pg_f24_ext_write_allowed_f24_ext_write_allowed() -> u64;
    pub(super) fn sift_f2s_pg_f25_write_allowed() -> u64;
    pub(super) fn sift_f2s_pg_limit_or(u1: u64) -> u64;
    pub(super) fn sift_f2s_pg_w6b_max_par_maint_workers() -> u64;
    pub(super) fn sift_f2s_pg_w6b_limit_granule_rows() -> u64;
    pub(super) fn sift_f2s_pg_w6b_limit_build_mem_min() -> u64;
    pub(super) fn sift_f2s_pg_am_auto_vacuum_worker_process() -> u64;
    pub(super) fn sift_f2s_pg_frozen_fxid() -> u64;
    pub(super) fn sift_f2s_pg_test_dsm_fail(p0: *const core::ffi::c_char) -> u64;
    pub(super) fn sift_f2s_pg_f2s_note_window(p0: *mut SiftScopeCursor) -> u64;
    pub(super) fn sift_f2s_pg_f2s_pair_fold(p0: *const SiftScopePairMap, u1: u64) -> u64;
    pub(super) fn sift_f2s_pg_par_pool_usable(u0: u64) -> u64;
    pub(super) fn sift_f2s_pg_get_pgproc_by_number(i0: i64, i1: i64) -> u64;
    pub(super) fn sift_f2s_pg_w6b_log_refresh_fallback(p0: *mut sift_abi::HostRel, p1: *const core::ffi::c_char) -> u64;
    pub(super) fn sift_f2s_pg_call_write_stop(p0: *const c_void) -> u64;
    pub(super) fn sift_f2s_pg_memory_context_get_parent(p0: *mut sift_abi::HostMemCtx, out_p0: *mut *mut sift_abi::HostMemCtx) -> u64;
    pub(super) fn sift_f2s_pg_unregister_snapshot_from_owner(p0: *mut sift_abi::HostSnap, p1: *mut ResourceOwnerData);
    pub(super) fn sift_f2s_pg_mem_used_w5a_batch_room(p0: *mut SiftF2ScopeParts, u1: u64) -> u64;
    pub(super) fn sift_f2s_pg_memory_context_set_parent_w5a_rowbuf_reparent(p0: *mut sift_abi::HostRowBuf, p1: *mut sift_abi::HostMemCtx);
    pub(super) fn sift_f2s_pg_relation_uses_local_buffers(p0: *mut sift_abi::HostRel) -> u64;
    pub(super) fn sift_f2s_pg_w5b_rel_is_scope_am(p0: *mut sift_abi::HostRel) -> u64;
    pub(super) fn sift_f2s_pg_w6a_rel_is_tbl_am(p0: *mut sift_abi::HostRel) -> u64;
    pub(super) fn sift_f2s_pg_w6a_bridge_rel_flags(p0: *mut sift_abi::HostRel) -> u64;
    pub(super) fn sift_f2s_pg_index_ready_index_ready_ok(p0: *mut sift_abi::HostRel) -> u64;
    pub(super) fn sift_f2s_pg_bulk_run_eligible(p0: *mut sift_abi::HostRel) -> u64;
    pub(super) fn sift_f2s_pg_readable(p0: *mut sift_abi::HostRel) -> u64;
    pub(super) fn sift_f2s_pg_scope_stamp_key_of(i0: i64, p0: *mut sift_abi::HostRel) -> u64;
    pub(super) fn sift_f2s_pg_scope_specs_scope_spec_at(i0: i64, p0: *mut sift_abi::HostRel, out_p1: *mut *mut SiftScopeSpec) -> u64;
    pub(super) fn sift_f2s_pg_rel_indkey_find(p0: *mut sift_abi::HostRel, out_p1: *mut *mut i16) -> u64;
    pub(super) fn sift_f2s_pg_w5b_f2_rel_time_info(p0: *mut sift_abi::HostRel, out_i0: *mut i64, out_i1: *mut i64) -> u64;
    pub(super) fn sift_f2s_pg_f2_scoped(p0: *mut sift_abi::HostRel) -> u64;
    pub(super) fn sift_f2s_pg_scope_specs_w6a_validate_index_shape(p0: *mut sift_abi::HostRel, out_p1: *mut *mut SiftScopeSpecs) -> u64;
    pub(super) fn sift_f2s_pg_index_quarantined(p0: *mut sift_abi::HostRel) -> u64;
    pub(super) fn sift_f2s_pg_index_ready_sift_rs_f2b_preagg_floor_cb(p0: *mut sift_abi::HostRel) -> u64;
    pub(super) fn sift_f2s_pg_meta_resolve_minor(rel: *mut sift_abi::HostRel, scope: *mut bool, minor: *mut u16, ext: *mut bool, f25: *mut bool);
    pub(super) fn sift_f2s_pg_f24_ext_write_allowed_syn_page_meta_ok(p0: *const core::ffi::c_char) -> u64;
    pub(super) fn sift_f2s_pg_col_meta(p0: *const core::ffi::c_char, out_p1: *mut *mut SiftColMetaPageData) -> u64;
    pub(super) fn sift_f2s_pg_col_meta_read_col_meta_manifest_version(p0: *mut sift_abi::HostRel) -> u64;
    pub(super) fn sift_f2s_pg_col_meta_read_col_meta_compat_flags(p0: *mut sift_abi::HostRel) -> u64;
    pub(super) fn sift_f2s_pg_col_meta_read_col_meta_high_water(p0: *mut sift_abi::HostRel) -> u64;
    pub(super) fn sift_f2s_pg_rel_and_store_meta(p0: *mut sift_abi::HostRel, p1: *const SiftF2Store, p2: *mut c_void, out_i0: *mut i64, out_p3: *mut *mut sift_abi::ffi::CSiftColDef, out_u1: *mut u64, out_u2: *mut u64, out_u3: *mut u64) -> u64;
    pub(super) fn sift_f2s_pg_w5a_store_time_cols(p0: *const c_void, out_i0: *mut i64, out_i1: *mut i64, out_i2: *mut i64, out_p0: *mut *mut SiftF2Store) -> u64;
    pub(super) fn sift_f2s_pg_f2_store_rel(p0: *const SiftF2Store, p1: *mut SiftF2Rel);
    pub(super) fn sift_f2s_pg_f2_rel_key_info(p0: *const SiftF2Rel, out_i0: *mut i64, out_i1: *mut i64);
    pub(super) fn sift_f2s_pg_part_set_read_page_part_set_read_page_if_unset(p0: *mut sift_pg_col::host::types::CSiftPart, p1: *mut SiftPartReadPage, u1: u64, out_p2: *mut *mut SiftPartReadPage, out_u2: *mut u64) -> u64;
    pub(super) fn sift_f2s_pg_part_set_read_page_part_swap_read_page(p0: *mut sift_pg_col::host::types::CSiftPart, p1: *mut SiftPartReadPage, u1: u64, out_p2: *mut *mut SiftPartReadPage, out_u2: *mut u64) -> u64;
    pub(super) fn sift_f2s_pg_part_granule_hdrlen(p0: *const sift_pg_col::host::types::CSiftPart) -> u64;
    pub(super) fn sift_f2s_pg_preagg_ngranules(p0: *const SiftPreaggPart) -> u64;
    pub(super) fn sift_f2s_pg_plan_scopes(plan: *const SiftPlanSnapshot, scopes: *mut *const sift_abi::ffi::CSiftManifestScopeRef, count: *mut i32);
    pub(super) fn sift_f2s_pg_partentry_has_l1_count(p0: *const SiftPartitionEntry) -> u64;
    pub(super) fn sift_f2s_pg_w5a_col_map_info(i0: i64, p0: *const SiftF2ColMap, out_i0: *mut i64, out_i1: *mut i64, out_i2: *mut i64, out_u1: *mut u64) -> u64;
    pub(super) fn sift_f2s_pg_store_is_table(p0: *const sift_pg_table::types::CSiftF2Store) -> u64;
    pub(super) fn sift_f2s_pg_scope_list_meas_slots(p0: *const SiftScopeListMeasures) -> u64;
    pub(super) fn sift_f2s_pg_f2_delta_attnum(i0: i64, p0: *const sift_pg_table::types::CSiftF2Store) -> u64;
    pub(super) fn sift_f2s_pg_col_def_value_lanes(p0: *const sift_abi::ffi::CSiftColDef) -> u64;
    pub(super) fn sift_f2s_pg_rowbuf_is_group(i0: i64, p0: *const sift_abi::HostRowBuf) -> u64;
    pub(super) fn sift_f2s_pg_u64set_has(p0: *const SiftU64Set, u1: u64) -> u64;
    pub(super) fn sift_f2s_pg_col_def_is_present(p0: *const sift_abi::ffi::CSiftColDef) -> u64;
    pub(super) fn sift_f2s_pg_scope_njournals(p0: *const SiftScopeSpec) -> u64;
    pub(super) fn sift_f2s_pg_f2s_int_type(u1: u64, u2: u64) -> u64;
    pub(super) fn sift_f2s_pg_preagg_dv_current(p0: *const SiftDerivedRecord, p1: *const sift_pg_base::abi::CSiftPartDesc) -> u64;
    pub(super) fn sift_f2s_pg_derived_is_slice(p0: *const SiftDerivedRecord) -> u64;
    pub(super) fn sift_f2s_pg_derived_granule_span(p0: *const SiftDerivedRecord) -> u64;
    pub(super) fn sift_f2s_pg_derived_payload_slot(p0: *const SiftDerivedRecord, u1: u64) -> u64;
    pub(super) fn sift_f2s_pg_pag_cell_size(p0: *const SiftPreaggCubeDesc) -> u64;
    pub(super) fn sift_f2s_pg_pdel_idx_may_hit_granule(p0: *const SiftPendDelIndex, p1: *const sift_abi::ffi::CSiftTidIndexEntry) -> u64;
    pub(super) fn sift_f2s_pg_pdel_idx_has(p0: *const SiftPendDelIndex, u1: u64) -> u64;
    pub(super) fn sift_f2s_pg_part_tid_excludes(p0: *const SiftPendDelIndex, p1: *const sift_pg_base::abi::CSiftPartDesc) -> u64;
    pub(super) fn sift_f2s_pg_changes(p0: *const c_void, u1: u64, out_p1: *mut *mut c_void) -> u64;
    pub(super) fn sift_f2s_pg_cdi_gran_remaps(p0: *const SiftColDeltaGranMap) -> u64;
    pub(super) fn sift_f2s_pg_f2_l0_bounds_wanted(p0: *const SiftF2Store, p1: *const SiftPartTailView, p2: *const SiftF2KeySet) -> u64;
    pub(super) fn sift_f2s_pg_scope_reconcile_should_rebuild(p0: *const SiftScopeReconcileCost) -> u64;
    pub(super) fn sift_f2s_pg_tail_blocks_from(p0: *const sift_abi::ffi::CSiftExtent, u1: u64, u2: u64) -> u64;
    pub(super) fn sift_f2s_pg_buffile_close_unwind(p0: *mut sift_abi::HostBufFile, u1: u64);
    pub(super) fn sift_f2s_pg_buf_file_delete_file_set(p0: *mut FileSet, p1: *const core::ffi::c_char);
    pub(super) fn sift_f2s_pg_file_close(i0: i64);
    pub(super) fn sift_f2s_pg_f2_spans_release(p0: *mut sift_pg_base::abi::CSiftF2Spans);
    pub(super) fn sift_f2s_pg_close(p0: *mut SiftDeltaReader);
    pub(super) fn sift_f2s_pg_fsm_note_orphans(p0: *mut sift_abi::HostRel);
    pub(super) fn sift_f2s_pg_delta_stats_merge(p0: *mut SiftDeltaStats, p1: *const SiftDeltaStats);
    pub(super) fn sift_f2s_pg_horizon_vacuum_read_end(p0: *mut sift_abi::HostRel);
    pub(super) fn sift_f2s_pg_horizon_read_unguard(p0: *mut sift_abi::HostRel, u1: u64);
    pub(super) fn sift_f2s_pg_f2_rel_hash(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostRel, p2: *const sift_abi::HostSnap, p3: *mut super::super::caches::CProbeEnv) -> u64;
    pub(super) fn sift_f2s_pg_worker_paced(p0: *const SiftScopeStorage, p1: *mut sift_abi::HostRel, p2: *mut crate::scope::store::unnamed::CParBgPolicyEnv) -> u64;
    pub(super) fn sift_f2s_pg_col_plan_memo_readiness_env(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostRel, p2: *mut sift_abi::HostSnap, out_u1: *mut u64, out_u2: *mut u64, out_u3: *mut u64, out_u4: *mut u64, out_u5: *mut u64, out_u6: *mut u64, out_u7: *mut u64) -> u64;
    pub(super) fn sift_f2s_pg_col_plan_memo_w6a_plan_memo_ctx(out_u1: *mut u64, out_u2: *mut u64, out_u3: *mut u64) -> u64;
    pub(super) fn sift_f2s_pg_explain_wanted(p0: *mut sift_abi::PgExplainState, out_u1: *mut u64, out_u2: *mut u64);
    pub(super) fn sift_f2s_pg_int_val(p0: *mut Integer) -> u64;
    pub(super) fn sift_f2s_pg_str_val(p0: *mut String, out_p1: *mut *mut core::ffi::c_char) -> u64;
    pub(super) fn sift_f2s_pg_cd_att_bit(i0: i64) -> u64;
    pub(super) fn sift_f2s_pg_syscache_register();
    pub(super) fn sift_f2s_pg_xact_callback_unnamed_register();
    pub(super) fn sift_f2s_pg_xact_touch_unnamed_xact_touch();
    pub(super) fn sift_f2s_pg_xact_callback_bridge_register_cbs();
    pub(super) fn sift_f2s_pg_horizon_vacuum_read_end_lockrel(u1: u64);
    pub(super) fn sift_f2s_pg_shm_register_before_exit_w6a_bridge_register_exit();
    pub(super) fn sift_f2s_pg_xact_touch_w6a_bridge_register_xact() -> u64;
    pub(super) fn sift_f2s_pg_shm_register_before_exit_w6b_par_worker_reg_exit();
    pub(super) fn sift_f2s_pg_cancel_on_dsm_detach(p0: *mut SiftParLeader, p1: *mut c_void, u1: u64);
    pub(super) fn sift_f2s_pg_shared_file_set_init(p0: *mut sift_abi::PgSharedFileSet, p1: *mut SiftParLeader);
    pub(super) fn sift_f2s_pg_shared_file_set_attach(p0: *mut sift_abi::PgSharedFileSet, p1: *mut c_void);
    pub(super) fn sift_f2s_pg_w6a_bridge_payload(out_p0: *mut *mut c_void);
    pub(super) fn sift_f2s_pg_f2s_bridge_lock_acquire(i0: i64, u1: u64, u2: u64);
    pub(super) fn sift_f2s_pg_lwlock_release(i0: i64, u1: u64);
    pub(super) fn sift_f2s_pg_condition_variable_prepare_to_sleep(i0: i64);
    pub(super) fn sift_f2s_pg_condition_variable_timed_sleep(i0: i64, i1: i64);
    pub(super) fn sift_f2s_pg_condition_variable_broadcast(i0: i64);
    pub(super) fn sift_f2s_pg_w6b_scan_progress(u1: u64, u2: u64) -> u64;
    pub(super) fn sift_f2s_pg_progress_build_rows(u1: u64, u2: u64, u3: u64) -> u64;
    pub(super) fn sift_f2s_pg_pgstat_progress_incr_param(p0: *mut sift_abi::HostRel);
    pub(super) fn sift_f2s_pg_pgstat_progress_parallel_incr_param();
    pub(super) fn sift_f2s_pg_w6b_progress_set_parts_total(i0: i64, p0: *mut sift_abi::HostRel) -> u64;
}
