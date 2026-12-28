use crate::crt::errctx_extlock::CCheckStepFn;
use core::ffi::c_char;
use sift_abi::handles::{
    Aggref, ArrayType, BackgroundWorker, BufferAccessStrategyData, BufferUsage, BulkWriteState,
    Expr, LOCKTAG, LWLock, LockData, MaintainResult, PGIOAlignedBlock, ParallelContext, PartRow,
    PlanState, Query, ResourceOwnerData, ReturnSetInfo, SiftAnalyzer, SiftAnalyzerConfig,
    SiftApiRel, SiftApiSpace, SiftArgState, SiftBoundValue, SiftCacheKind, SiftCheck, SiftCombHdr,
    SiftCombQueue, SiftCrtDsaAttachReq, SiftDependEdge, SiftDependScan, SiftDirChange,
    SiftDirSnapshot, SiftErr, SiftExtentList, SiftFacetRecheck, SiftHybridBatch, SiftHybridStats,
    SiftIndexStats, SiftMaintClaim, SiftMetaLeaseSlot, SiftMetaReads, SiftOwnerSql, SiftParBarrier,
    SiftParRange, SiftPhaseInputs, SiftRefusalNote, SiftResource, SiftShmDHashCtrl, SiftSpool,
    SiftStoreSchema, SiftTidBridge, SiftToken, StatusRow, TBMPrivateIterator, TIDBitmap,
    TableScanDescData, WalUsage, XLogReaderState,
};
sift_pg_base::pg_extern! {
    pub(super) fn sift_crt_pg_error_context(what: *const c_char, name: *const c_char, segmented: bool, segment: u64);
    pub(super) fn sift_crt_pg_ctype_c(collid: u32) -> bool;
    pub(super) fn sift_crt_pg_deterministic(collid: u32) -> bool;
    pub(super) fn sift_crt_pg_lock_count(locks: *const LockData) -> i32;
    pub(super) fn sift_crt_pg_lock_entry(locks: *const LockData, index: i32, pid: *mut i32) -> u32;
    pub(super) fn sift_crt_pg_lock_free(locks: *mut LockData);
    pub(super) fn sift_crt_pg_set_latch(procno: i32);
    pub(super) fn sift_crt_pg_backoff(tries: i32);
    pub(super) fn sift_crt_pg_worker_type() -> *const c_char;
    pub(super) fn sift_crt_pg_stamp_worker(worker: *mut BackgroundWorker, build: *const c_char);
    pub(super) fn sift_crt_pg_worker_build() -> *const c_char;
    pub(super) fn sift_crt_pg_track_seal(claim: *const SiftMaintClaim) -> bool;
}
use sift_abi::{
    HostMemCtx, HostRel, HostWriteTarget, PgErrorData, PgExplainState, PgNode, SiftErrBuf,
    SiftStatus,
};
macro_rules! pg_actions {
    ($($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),*);)*) => {
        unsafe extern "C" {
            $(
                $(#[$attr])*
                pub(super) fn $name($($arg: $ty,)* err: *mut SiftErrBuf) -> SiftStatus;
            )*
        }
    };
}
macro_rules! pg_queries {
    ($($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),*);)*) => {
        unsafe extern "C" {
            $(
                $(#[$attr])*
                pub(super) fn $name($($arg: $ty),*) -> u64;
            )*
        }
    };
}
pg_actions! {
    sift_crt_pg_alloc(p0: *mut sift_abi::HostMemCtx, u0: u64, out_ret: *mut u64);
    sift_crt_pg_alloc_zero(p0: *mut HostMemCtx, u0: u64, out_ret: *mut u64);
    sift_crt_pg_resize_huge(p0: *mut sift_abi::HostMemCtx, p1: *mut u8, u0: u64, out_ret: *mut u64);
    sift_crt_pg_alloc_aligned(p0: *mut sift_abi::HostMemCtx, u0: u64, u1: u64, u2: u64, out_ret: *mut u64);
    sift_crt_pg_resize(p0: *mut HostWriteTarget, u0: u64, out_ret: *mut u64);
    sift_crt_pg_strdup(p0: *mut core::ffi::c_char, out_ret: *mut u64);
    sift_crt_pg_alloc_owner(p0: *mut HostWriteTarget, u0: u64, out_ret: *mut u64);
    sift_crt_pg_create_allocset(p0: *mut HostMemCtx, p1: *mut core::ffi::c_char, out_ret: *mut u64);
    sift_crt_pg_create_generation(p0: *mut HostMemCtx, p1: *mut core::ffi::c_char, out_ret: *mut u64);
    sift_crt_pg_create_cache_root(out_ret: *mut u64);
    sift_crt_pg_create_cache_child(p0: *mut HostMemCtx, p1: *mut core::ffi::c_char, out_ret: *mut u64);
    sift_crt_pg_create_slab(u0: u64, out_u1: *mut u64, out_ret: *mut u64);
    sift_crt_pg_bms_add(p0: *mut sift_abi::PgBitmapset, u0: u64, out_ret: *mut u64);
    sift_crt_pg_cache_oldest(p0: *mut SiftCacheKind, out_ret: *mut u64);
    sift_crt_pg_evict_one(p0: *mut SiftCacheKind, out_ret: *mut u64);
    sift_crt_pg_evict_all(p0: *mut SiftCacheKind);
    sift_crt_pg_enter_owner(p0: *mut *mut ResourceOwnerData, out_ret: *mut u64);
    sift_crt_pg_create_buffile(p0: *mut sift_abi::HostMemCtx, out_ret: *mut u64);
    sift_crt_pg_seek_block(p0: *mut sift_abi::HostBufFile, i1: i64);
    sift_crt_pg_quote_ident(p0: *mut sift_abi::HostRel, out_ret: *mut u64);
    sift_crt_pg_init_srf(p0: *mut sift_abi::HostCallInfo, out_ret: *mut u64);
    sift_crt_pg_put_values(p0: *mut ReturnSetInfo, p1: *mut u64, p2: *mut bool);
    sift_crt_pg_progress_open(u0: u64, inputs: *mut u8, out_ret: *mut u64);
    sift_crt_pg_end_scan_tx();
    sift_crt_pg_alloc_local(out_ret: *mut u64);
    sift_crt_pg_begin_stream(p0: *mut sift_abi::HostRel, p1: *mut BufferAccessStrategyData, p2: *mut u8, p3: *mut u8, u0: u64, u1: u64, out_ret: *mut u64);
    sift_crt_pg_default_class(u0: u64, out_ret: *mut u64);
    sift_crt_pg_extend_zeroed(p0: *mut sift_abi::HostRel, p1: *mut BufferAccessStrategyData, u0: u64, out_ret: *mut u64);
    sift_crt_pg_check_direct(step: CCheckStepFn, arg: *mut u8);
    sift_crt_pg_cstring_text(p0: *mut core::ffi::c_char, out_ret: *mut u64);
    sift_crt_pg_numeric_uint(u0: u64, out_ret: *mut u64);
    sift_crt_pg_text_csv(p0: *mut core::ffi::c_char, out_ret: *mut u64);
    sift_crt_pg_numeric_sub(u0: u64, u1: u64, out_ret: *mut u64);
    sift_crt_pg_numeric_in(p0: *mut core::ffi::c_char, out_ret: *mut u64);
    sift_crt_pg_result_row(p0: *mut sift_abi::HostCallInfo, p1: *mut u64, p2: *mut bool, out_ret: *mut u64);
    sift_crt_pg_open_group(p0: *mut PgExplainState, p1: *mut core::ffi::c_char, p2: *mut core::ffi::c_char, u0: u64);
    sift_crt_pg_close_group(p0: *mut PgExplainState, p1: *mut core::ffi::c_char, p2: *mut core::ffi::c_char, u0: u64);
    sift_crt_pg_explain_text(p0: *mut PgExplainState, p1: *mut core::ffi::c_char, p2: *mut core::ffi::c_char);
    sift_crt_pg_explain_int(p0: *mut PgExplainState, p1: *mut core::ffi::c_char, p2: *mut core::ffi::c_char, i1: i64);
    sift_crt_pg_explain_uint(p0: *mut PgExplainState, p1: *mut core::ffi::c_char, p2: *mut core::ffi::c_char, u0: u64);
    sift_crt_pg_explain_float(p0: *mut PgExplainState, p1: *mut core::ffi::c_char, p2: *mut core::ffi::c_char, u0: u64, i1: i64);
    sift_crt_pg_bm25_stats(p0: *mut sift_abi::HostRel, p1: *mut SiftIndexStats);
    sift_crt_pg_f2_stats(p0: *mut sift_abi::HostRel, p1: *mut SiftIndexStats);
    sift_crt_pg_col_stats(p0: *mut sift_abi::HostRel, p1: *mut SiftIndexStats);
    sift_crt_pg_open_index(u0: u64, i1: i64, out_ret: *mut u64);
    sift_crt_pg_phase_total(p0: *mut sift_abi::HostRel, p1: *mut core::ffi::c_char, p2: *mut SiftBoundValue);
    sift_crt_pg_test_wait(i1: i64);
    sift_crt_pg_gate_verify();
    sift_crt_pg_run_phase(i1: i64);
    sift_crt_pg_disk_limit(u0: u64);
    sift_crt_pg_notice(p0: *mut core::ffi::c_char);
    sift_crt_pg_row_visible(u0: u64, u1: u64, out_ret: *mut u64);
    sift_crt_pg_walk_freelist(p0: *mut sift_abi::HostRel, p1: *mut u8, p2: *mut u8, out_ret: *mut u64);
    sift_crt_pg_read_page(index: *mut HostRel, dst: *mut u8, block: u32, gen_id: u64, kind: i32, used: *mut u32);
    sift_crt_pg_peek_meta(index: *mut HostRel, held: i32, dst: *mut u8, is_new: *mut bool, valid: *mut bool, kind: *mut u16, used: *mut u32);
    sift_crt_pg_removable(p0: *mut sift_abi::HostRel, u0: u64, out_ret: *mut u64);
    sift_crt_pg_nblocks(p0: *mut sift_abi::HostRel, out_ret: *mut u64);
    sift_crt_pg_visit_extent(p0: *mut u8, p1: *mut u8, p2: *mut core::ffi::c_char, u0: u64, u1: u64, u2: u64, u3: u64);
    sift_crt_pg_read_dir(p0: *mut sift_abi::HostRel, out_ret: *mut u64);
    sift_crt_pg_read_view(p0: *mut sift_abi::HostRel, out_ret: *mut u64);
    sift_crt_pg_col_failure(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::PgErrorData);
    sift_crt_pg_track_step(p0: *mut sift_abi::HostRel, out_ret: *mut u64);
    sift_crt_pg_maint_step(p0: *mut sift_abi::HostRel, p1: *mut SiftMaintClaim, out_ret: *mut u64);
    sift_crt_pg_quarantine_info(p0: *mut sift_abi::HostRel, p1: *mut i32, p2: *mut core::ffi::c_char, u0: u64, out_ret: *mut u64);
    sift_crt_pg_rescan(p0: *mut sift_abi::HostRel);
    sift_crt_pg_derived_request(p0: *mut sift_abi::HostRel);
    sift_crt_pg_request_worker(p0: *mut sift_abi::HostRel, u0: u64);
    sift_crt_pg_rescan_one(oid: u32);
    sift_crt_pg_restart_derived(index: *mut HostRel, restart: *mut bool);
    sift_crt_pg_derived_wants_restart(index: *mut HostRel, restart: *mut bool);
    sift_crt_pg_run_step(step: CCheckStepFn, arg: *mut u8, cx: *mut sift_abi::HostMemCtx, error: *mut *mut PgErrorData, code: *mut i32);
    sift_crt_pg_status_row(candidate: *mut u8, row: *mut u8, cx: *mut HostMemCtx, rollback: bool, error: *mut *mut sift_abi::PgErrorData, result: *mut u64);
    sift_crt_pg_extent_add(p0: *mut SiftExtentList, u0: u64);
    sift_crt_pg_write_bytes(p0: *mut u8, p1: *mut u8, p2: *mut u8, u0: u64);
    sift_crt_pg_spool_write(p0: *mut SiftSpool, p1: *mut u8, u0: u64);
    sift_crt_pg_next_buffer(p0: *mut sift_abi::HostReadStream, u0: u64, out_u1: *mut u64, out_i0: *mut i64);
    sift_crt_pg_read_buffer(index: *mut HostRel, block: u32, timed: bool, elapsed: *mut u64, buffer: *mut i32);
    sift_crt_pg_page_data(index: *mut HostRel, gen_id: u64, lock: bool, buf: i32, end: usize, data: *mut *const u8);
    sift_crt_pg_wait_latch(u0: u64, i0: i64);
    sift_crt_pg_lower_ascii(u0: u64, out_ret: *mut u64);
    sift_crt_pg_log_reuse(p0: *mut sift_abi::HostRel, u0: u64, u1: u64, out_ret: *mut u64);
    sift_crt_pg_log_pages(p0: *mut sift_abi::HostRel, p1: *mut i32, p2: *mut core::ffi::c_char, i0: i64);
    sift_crt_pg_depend_begin(p0: *mut SiftDependScan, u0: u64, u1: u64, u2: u64);
    sift_crt_pg_depend_next(p0: *mut SiftDependScan, p1: *mut SiftDependEdge, out_ret: *mut u64);
    sift_crt_pg_depend_end(p0: *mut SiftDependScan);
    sift_crt_pg_owner_sql(p0: *mut SiftOwnerSql, u0: u64);
    sift_crt_pg_first_attr(u0: u64, out_u1: *mut u64, out_ret: *mut u64);
    sift_crt_pg_lwlock_acquire(p0: *mut LWLock, i1: i64);
    sift_crt_pg_lock_vacuum(p0: *mut sift_abi::HostRel);
    sift_crt_pg_lock_extension(p0: *mut sift_abi::HostRel);
    sift_crt_pg_init_catalog();
    sift_crt_pg_arrive_wait(p0: *mut SiftParBarrier, u0: u64);
    sift_crt_pg_sleep_joined(p0: *mut SiftParBarrier, u0: u64);
    sift_crt_pg_wait_workers(p0: *mut ParallelContext);
    sift_crt_pg_rethrow(p0: *mut PgErrorData);
    sift_crt_pg_lock_partition(p0: *mut sift_abi::HostRel, u0: u64, u1: u64, i1: i64, i2: i64, out_ret: *mut u64);
    sift_crt_pg_reads_met(p0: *mut u8, p1: *mut sift_abi::HostRel, out_ret: *mut u64);
    sift_crt_pg_worker_ok(index: *mut sift_abi::HostRel, job: i32, start: i64);
    sift_crt_pg_update_reads(p0: *mut sift_abi::HostRel, p1: *mut u8, p2: *mut SiftMetaReads, i0: i64);
    sift_crt_pg_check_removable(p0: *mut sift_abi::HostRel, u0: u64, out_ret: *mut u64);
    sift_crt_pg_oldest_xid(p0: *mut sift_abi::HostRel, out_ret: *mut u64);
    sift_crt_pg_extend_batch(p0: *mut sift_abi::HostRel, u0: u64, out_ret: *mut u64);
    sift_crt_pg_check_table(p0: *mut SiftCheck, u0: u64);
    sift_crt_pg_check_derived(p0: *mut SiftCheck, u0: u64);
    sift_crt_pg_check_col(p0: *mut SiftCheck, u0: u64, u1: u64);
    sift_crt_pg_check_bm25(p0: *mut SiftCheck, u0: u64, u1: u64);
    sift_crt_pg_register_worker(p0: *mut core::ffi::c_char, p1: *mut core::ffi::c_char, p2: *mut u8, u0: u64, u1: u64, out_ret: *mut u64);
    sift_crt_pg_check_maintain(u0: u64, u1: u64, out_ret: *mut u64);
    sift_crt_pg_invalidations(out_p0: *mut *mut u32, out_ret: *mut u64);
    sift_crt_pg_scan_indexes(p0: *mut sift_abi::HostRel, p1: *mut u64, u0: u64, i1: i64, out_ret: *mut u64);
    sift_crt_pg_class_info(u0: u64, u3: u64, out_p0: *mut *mut ArrayType, out_u1: *mut u64, out_u2: *mut u64, out_ret: *mut u64);
    sift_crt_pg_index_list(p0: *mut sift_abi::HostRel, out_p0: *mut *mut u32, out_ret: *mut u64);
    sift_crt_pg_index_options(p0: *mut sift_abi::HostRel, p2: *mut u8, out_p1: *mut *mut u8, out_p2: *mut *mut u8, out_u0: *mut u64, out_ret: *mut u64);
    sift_crt_pg_may_inspect(u0: u64, u1: u64, out_ret: *mut u64);
    sift_crt_pg_must_exist(u0: u64, out_ret: *mut u64);
    sift_crt_pg_acl_mask(u0: u64, u1: u64, out_ret: *mut u64);
    sift_crt_pg_agg_name(agg: *const Aggref, name: *mut u64);
    sift_crt_pg_not_owner(u0: u64);
    sift_crt_pg_access_denied(u0: u64);
    sift_crt_pg_open_relation(u0: u64, i1: i64, out_ret: *mut u64);
    sift_crt_pg_try_relation(u0: u64, i1: i64, out_ret: *mut u64);
    sift_crt_pg_open_table(u0: u64, i1: i64, out_ret: *mut u64);
    sift_crt_pg_try_index(u0: u64, i1: i64, out_ret: *mut u64);
    sift_crt_pg_lock_oid(u0: u64, i1: i64, out_ret: *mut u64);
    sift_crt_pg_unlock_oid(oid: u64, lock: i64);
    sift_crt_pg_try_lock_oid(u0: u64, i1: i64, out_ret: *mut u64);
    sift_crt_pg_prevent_write(p0: *mut core::ffi::c_char);
    sift_crt_pg_superuser(u0: u64, out_ret: *mut u64);
    sift_crt_pg_is_owner(u0: u64, u1: u64, out_ret: *mut u64);
    sift_crt_pg_acl_check(u0: u64, u1: u64, u2: u64, out_ret: *mut u64);
    sift_crt_pg_inspect_target(u0: u64, out_p0: *mut *mut core::ffi::c_char, out_p1: *mut *mut core::ffi::c_char, out_u0: *mut u64, out_u1: *mut u64, out_ret: *mut u64);
    sift_crt_pg_check_trigger(p0: *mut sift_abi::HostCallInfo, p1: *mut core::ffi::c_char, out_ret: *mut u64);
    sift_crt_pg_append_text(p0: *mut sift_abi::ffi::CStringInfoData, u0: u64);
    sift_crt_pg_text_len(p1: *mut core::ffi::c_char, u0: u64, out_ret: *mut u64);
    sift_crt_pg_json_calls(p0: *mut sift_abi::PgNode, out_ret: *mut u64);
    sift_crt_pg_json_swap(p0: *mut Query);
    sift_crt_pg_arg_meta(p0: *mut sift_abi::HostCallInfo, u0: u64, u1: u64, u2: u64, out_ret: *mut u64);
    sift_crt_pg_copy_datum(u0: u64, u1: u64, i1: i64, out_ret: *mut u64);
    sift_crt_pg_compare_datum(p0: *mut SiftArgState, u0: u64, out_ret: *mut u64);
    sift_crt_pg_arg_init(p0: *mut sift_abi::HostCallInfo, out_ret: *mut u64);
    sift_crt_pg_arg_bytea(p0: *mut sift_abi::HostCallInfo, out_ret: *mut u64);
    sift_crt_pg_estimate_datum(u0: u64, u1: u64, u2: u64, i1: i64, out_ret: *mut u64);
    sift_crt_pg_serialize_datum(p0: *mut core::ffi::c_char, u0: u64, u1: u64, u2: u64, i1: i64, out_ret: *mut u64);
    sift_crt_pg_restore_datum(p0: *mut core::ffi::c_char, out_p0: *mut *mut core::ffi::c_char, out_u0: *mut u64, out_ret: *mut u64);
    sift_crt_pg_analyzer_config(p0: *mut sift_abi::HostRel, p1: *mut SiftAnalyzerConfig);
    sift_crt_pg_analyzer_create(p0: *mut SiftAnalyzerConfig, out_ret: *mut u64);
    sift_crt_pg_tokens(p0: *mut SiftAnalyzer, p1: *mut core::ffi::c_char, p2: *mut SiftToken, u0: u64, out_ret: *mut u64);
    sift_crt_pg_facet_begin(p0: *mut SiftFacetRecheck, p1: *mut sift_abi::HostRel, p2: *mut sift_abi::HostRel, p3: *mut sift_abi::HostSnap, u0: u64);
    sift_crt_pg_facet_verify(p0: *mut SiftFacetRecheck, p1: *mut sift_abi::ffi::CItemPointerData, p2: *mut u8, u0: u64, out_ret: *mut u64);
    sift_crt_pg_facet_end(p0: *mut SiftFacetRecheck);
    sift_crt_pg_tbm_begin(p0: *mut TIDBitmap, out_ret: *mut u64);
    sift_crt_pg_tbm_next(p0: *mut TBMPrivateIterator, p1: *mut u32, p2: *mut bool, p3: *mut u16, p4: *mut i32, out_ret: *mut u64);
    sift_crt_pg_tbm_end(p0: *mut TBMPrivateIterator);
    sift_crt_pg_filter_build(p0: *mut core::ffi::c_char);
    sift_crt_pg_record_reuse(p0: *mut sift_abi::HostRel, p1: *mut core::ffi::c_char, u0: u64);
    sift_crt_pg_replay_reuse(p0: *mut sift_abi::ffi::CRelFileLocator, u0: u64);
    sift_crt_pg_invalid_reuse(u0: u64);
    sift_crt_pg_postwal_fault();
    sift_crt_pg_reuse_data(p0: *mut XLogReaderState, out_p1: *mut *mut core::ffi::c_char, out_u0: *mut u64, out_ret: *mut u64);
    sift_crt_pg_epoch_hold(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::HostMemCtx, out_ret: *mut u64);
    sift_crt_pg_apply_batch(p0: *mut u8, p1: *mut u8, p2: *mut SiftCombHdr, u0: u64, out_p3: *mut *mut PgErrorData, out_ret: *mut u64);
    sift_crt_pg_grow_lease(p0: *mut u8, p1: *mut u8, p2: *mut SiftMetaLeaseSlot, u0: u64, i0: i64, out_u1: *mut u64, out_ret: *mut u64);
    sift_crt_pg_check_interrupts();
    sift_crt_pg_form_tuple(p0: *mut sift_abi::HostCallInfo, p1: *mut u64, p2: *mut bool, p3: *mut sift_abi::PgTupleDesc, out_ret: *mut u64);
    sift_crt_pg_limit_defaults(p0: *mut SiftResource, p1: *mut SiftPhaseInputs, out_ret: *mut u64);
    sift_crt_pg_phase_inputs(p0: *mut SiftPhaseInputs);
    sift_crt_pg_resource_bound(p0: *mut SiftPhaseInputs, p1: *mut SiftBoundValue, i1: i64);
    sift_crt_pg_bulk_start(p0: *mut sift_abi::HostRel, i1: i64, out_ret: *mut u64);
    sift_crt_pg_bulk_write(p0: *mut BulkWriteState, p1: *mut PGIOAlignedBlock, u0: u64);
    sift_crt_pg_bulk_finish(p0: *mut BulkWriteState);
    sift_crt_pg_bulk_buffer(p0: *mut BulkWriteState, out_ret: *mut u64);
    sift_crt_pg_reserve_blocks(p0: *mut sift_abi::HostRel, p1: *mut core::ffi::c_char, p2: *mut core::ffi::c_char);
    sift_crt_pg_reserve_below(p0: *mut sift_abi::HostRel, u0: u64, u1: u64, u2: u64, i1: i64, out_u3: *mut u64, out_ret: *mut u64);
    sift_crt_pg_store_release(p0: *mut sift_abi::HostRel, p1: *mut sift_abi::ffi::CSiftExtent, i1: i64);
    sift_crt_pg_publish_dir(p0: *mut HostWriteTarget, p1: *mut SiftDirChange);
    sift_crt_pg_new_locked(p0: *mut sift_abi::HostRel, u0: u64, out_ret: *mut u64);
    sift_crt_pg_parallel_create(p0: *mut core::ffi::c_char, i1: i64, out_u0: *mut u64, out_u1: *mut u64, out_ret: *mut u64);
    sift_crt_pg_parallel_init(p0: *mut ParallelContext, p1: *mut u64, u0: u64, i1: i64, out_ret: *mut u64);
    sift_crt_pg_toc_insert(p0: *mut ParallelContext, u0: u64, u1: u64, out_ret: *mut u64);
    sift_crt_pg_toc_lookup(p0: *mut u8, u0: u64, u1: u64, out_ret: *mut u64);
    sift_crt_pg_parallel_launch(p0: *mut ParallelContext, out_ret: *mut u64);
    sift_crt_pg_parallel_attach(p0: *mut ParallelContext, what: *const core::ffi::c_char, index: *mut sift_abi::HostRel);
    sift_crt_pg_parallel_destroy(p0: *mut ParallelContext);
    sift_crt_pg_pop_snapshot(out_ret: *mut u64);
    sift_crt_pg_drop_snapshot(p0: *mut sift_abi::HostSnap, out_ret: *mut u64);
    sift_crt_pg_exit_parallel(out_ret: *mut u64);
    sift_crt_pg_enter_parallel(out_ret: *mut u64);
    sift_crt_pg_worker_activity(toc: *mut u8);
    sift_crt_pg_worker_snapshot(u0: u64, out_ret: *mut u64);
    sift_crt_pg_push_snapshot(out_ret: *mut u64);
    sift_crt_pg_serialize_snapshot(p0: *mut sift_abi::HostSnap, p1: *mut core::ffi::c_char, out_ret: *mut u64);
    sift_crt_pg_snapshot_space(p0: *mut sift_abi::HostSnap, out_ret: *mut u64);
    sift_crt_pg_register_snapshot(p0: *mut core::ffi::c_char, out_ret: *mut u64);
    sift_crt_pg_unregister_snapshot(p0: *mut sift_abi::HostSnap, out_ret: *mut u64);
    sift_crt_pg_instr_accum(p0: *mut BufferUsage, p1: *mut WalUsage, i2: i64, out_ret: *mut u64);
    sift_crt_pg_instr_start();
    sift_crt_pg_instr_end(p0: *mut BufferUsage, p1: *mut WalUsage);
    sift_crt_pg_build_info(p0: *mut sift_abi::HostRel, u0: u64, out_ret: *mut u64);
    sift_crt_pg_space(p0: *mut SiftApiRel, p1: *mut SiftApiSpace, out_ret: *mut u64);
    sift_crt_pg_long_words(p0: *mut SiftApiRel, out_ret: *mut u64);
    sift_crt_pg_parts(p0: *mut SiftApiRel, p1: *mut PartRow);
    sift_crt_pg_maintain(p0: *mut SiftApiRel, p1: *mut MaintainResult, u0: u64, out_ret: *mut u64);
    sift_crt_pg_status(p0: *mut SiftApiRel, p1: *mut StatusRow, p2: *mut SiftApiSpace, out_ret: *mut u64);
    sift_crt_pg_derived_maintain(p1: *mut MaintainResult, u0: u64);
    sift_crt_pg_derived_base(p0: *mut sift_abi::HostRel, u0: u64, out_ret: *mut u64);
    sift_crt_pg_derived_status(p0: *mut StatusRow, p1: *mut sift_abi::HostRel, p2: *mut sift_abi::HostRel, p3: *mut sift_abi::HostRel);
    sift_crt_pg_pace_enter(u0: u64, i1: i64, out_ret: *mut u64);
    sift_crt_pg_pace_pay();
    sift_crt_pg_unapplied(p0: *mut sift_abi::HostRel, u0: u64, out_ret: *mut u64);
    sift_crt_pg_backlog(p0: *mut SiftApiRel, out_ret: *mut u64);
    sift_crt_pg_start_tx();
    sift_crt_pg_scan_begin(p0: *mut sift_abi::HostRel, out_ret: *mut u64);
    sift_crt_pg_scan_next(p0: *mut TableScanDescData, p1: *mut u8, out_ret: *mut u64);
    sift_crt_pg_scan_end(p0: *mut TableScanDescData);
    sift_crt_pg_index_info(u0: u64, out_u1: *mut u64, out_u2: *mut u64, out_ret: *mut u64);
    sift_crt_pg_conflicts(p0: *mut LOCKTAG, i1: i64, out_ret: *mut u64);
    sift_crt_pg_backend_status(i1: i64, out_u0: *mut u64, out_u1: *mut u64, out_u2: *mut u64, out_u3: *mut u64, out_i2: *mut i64);
    sift_crt_pg_backend_count(out_ret: *mut u64);
    sift_crt_pg_lock_status(out_ret: *mut u64);
    sift_crt_pg_index_predicate(p0: *mut u8, u0: u64, u1: u64, out_ret: *mut u64);
    sift_crt_pg_expr_type(p0: *mut PgNode, out_ret: *mut u64);
    sift_crt_pg_key_fits(u0: u64, u1: u64, i1: i64, out_ret: *mut u64);
    sift_crt_pg_qual_copy(p0: *mut PgNode, out_ret: *mut u64);
    sift_crt_pg_copy_opexpr(p0: *mut PgNode, out_p0: *mut *mut PgNode, out_p1: *mut *mut PgNode, out_p2: *mut *mut PgNode, out_u0: *mut u64, out_i1: *mut i64);
    sift_crt_pg_qual_array(p0: *mut PgNode, p1: *mut sift_abi::PgNode, p2: *mut sift_abi::PgNode, out_ret: *mut u64);
    sift_crt_pg_deconstruct_array(p0: *mut ArrayType, u0: u64, u1: u64, i1: i64, out_p0: *mut *mut u64, out_p1: *mut *mut bool, out_i1: *mut i64);
    sift_crt_pg_qual_left(p0: *mut PgNode, p1: *mut PgNode, out_ret: *mut u64);
    sift_crt_pg_qual_right(p0: *mut PgNode, out_ret: *mut u64);
    sift_crt_pg_par_take(p0: *mut u8, p1: *mut u8, u0: u64, out_ret: *mut u64);
    sift_crt_pg_par_give(p0: *mut u8, p1: *mut u8, u0: u64);
    sift_crt_pg_par_done(p0: *mut u8, p1: *mut u8, out_ret: *mut u64);
    sift_crt_pg_par_next(p0: *mut u8, p1: *mut u8, p2: *mut u32, p3: *mut SiftErr, out_ret: *mut u64);
    sift_crt_pg_par_finish(p0: *mut u8, p1: *mut u8);
    sift_crt_pg_par_ranges(p0: *mut u8, p1: *mut u8, p2: *mut SiftParRange, u0: u64);
    sift_crt_pg_par_rethrow(p0: *mut sift_abi::HostRel, p1: *mut SiftErr);
    sift_crt_pg_hybrid_scan(p0: *mut u8, p1: *mut u8, p2: *mut u8, p3: *mut u8);
    sift_crt_pg_hybrid_bridge(p0: *mut u8, p1: *mut u8, p2: *mut SiftTidBridge, p3: *mut u8, p4: *mut u8, p5: *mut SiftHybridStats);
    sift_crt_pg_hybrid_heap(p0: *mut u8, p1: *mut u8, u0: u64, u1: u64, out_ret: *mut u64);
    sift_crt_pg_hybrid_batch(p0: *mut u8, p1: *mut u8, p2: *mut SiftHybridBatch, p3: *mut u64);
    sift_crt_pg_hybrid_hit(p0: *mut u8, p1: *mut u8, p2: *mut u64, p3: *mut f32, out_ret: *mut u64);
    sift_crt_pg_hybrid_page(p0: *mut u8, p1: *mut u8, p2: *mut u32, p3: *mut u64, out_ret: *mut u64);
    sift_crt_pg_hybrid_sink(p0: *mut u8, p1: *mut u8, p2: *mut SiftHybridBatch);
}
pg_queries! {
    sift_crt_pg_parent(p0: *const HostMemCtx);
    sift_crt_pg_first_child(p0: *const HostMemCtx);
    sift_crt_pg_next_child(p0: *const HostMemCtx);
    sift_crt_pg_context_name(p0: *const HostMemCtx);
    sift_crt_pg_switch_context(p0: *const sift_abi::HostMemCtx);
    sift_crt_pg_track_lookup();
    sift_crt_pg_notices();
    sift_crt_pg_mvcc(p0: *const sift_abi::HostSnap);
    sift_crt_pg_log_server(p0: *const core::ffi::c_char);
    sift_crt_pg_log(msg: *const u8, detail: *const u8, hint: *const u8);
    sift_crt_pg_parallel_worker();
    sift_crt_pg_phase_count();
    sift_crt_pg_resource_count();
    sift_crt_pg_progress_slots();
    sift_crt_pg_bounds_version();
    sift_crt_pg_bounds_digest();
    sift_crt_pg_phases();
    sift_crt_pg_resources();
    sift_crt_pg_labels();
    sift_crt_pg_agg_phase();
    sift_crt_pg_agg_resource();
    sift_crt_pg_progress_mutant();
    sift_crt_pg_read_usage(p0: *const u64, p1: *const u64);
    sift_crt_pg_relation_info(p0: *const sift_abi::HostRel, p1: *const core::ffi::c_char);
    sift_crt_pg_dir_info(p0: *const SiftDirSnapshot, p1: *const u8);
    sift_crt_pg_memo_slot();
    sift_crt_pg_meta_size();
    sift_crt_pg_module_version();
    sift_crt_pg_memo_begin();
    sift_crt_pg_opclass_slot();
    sift_crt_pg_memo_valid(p0: *const u64);
    sift_crt_pg_locator(p0: *const sift_abi::HostRel, p1: *const u8);
    sift_crt_pg_explain_text_format(p0: *const PgExplainState);
    sift_crt_pg_verbose(p0: *const sift_abi::PgExplainState);
    sift_crt_pg_explain_state(p0: *const PgExplainState);
    sift_crt_pg_take_refusals(p0: *const SiftRefusalNote);
    sift_crt_pg_plan_index(p0: *const PlanState);
    sift_crt_pg_lock_held();
    sift_crt_pg_combiner_layout(p0: *const u8);
    sift_crt_pg_lock_id(p0: *const sift_abi::HostRel, p1: *const u8);
    sift_crt_pg_no_xmin();
    #[cfg(not(feature = "testing"))]
    sift_crt_pg_planner();
    sift_crt_pg_rel_paths();
    sift_crt_pg_join_paths();
    sift_crt_pg_upper_paths();
    sift_crt_pg_executor_run();
    #[cfg(feature = "testing")]
    sift_crt_pg_test_plan();
    #[cfg(feature = "testing")]
    sift_crt_pg_census_run();
    #[cfg(feature = "testing")]
    sift_crt_pg_census_util();
    sift_crt_pg_standby_xmin();
    sift_crt_pg_can_interrupt();
    sift_crt_pg_dir_unlocked();
    sift_crt_pg_barrier(p0: *const SiftParBarrier, p1: *const u8);
    sift_crt_pg_worker_context(p0: *const core::ffi::c_char);
    sift_crt_pg_spin_init(p0: *const u8);
    sift_crt_pg_hold_interrupts();
    sift_crt_pg_resume_interrupts();
    sift_crt_pg_interrupts();
    sift_crt_pg_epoch_stats();
    sift_crt_pg_max_backends();
    sift_crt_pg_dhash_fields(p0: *const SiftShmDHashCtrl, p1: *const u8);
    sift_crt_pg_release_view(index: *mut sift_abi::HostRel, snap: *mut SiftDirSnapshot);
    sift_crt_pg_queue_fields(p0: *const SiftCombQueue, p1: *const u8);
    sift_crt_pg_lease_fields(p0: *const SiftMetaLeaseSlot, p1: *const u8);
    sift_crt_pg_shm_layout(p1: *const u8);
    sift_crt_pg_attach_dsa(p0: *const SiftCrtDsaAttachReq, p1: *const SiftShmDHashCtrl);
    sift_crt_pg_rel_info(oid: u32, fields: *mut u64);
    sift_crt_pg_quarantine(p1: *const u64);
    sift_crt_pg_shm_wait();
    sift_crt_pg_shm_wait_done();
    sift_crt_pg_set_desc(p0: *const ReturnSetInfo);
    sift_crt_pg_attr_types(p0: *const sift_abi::PgTupleDesc, p1: *const u32);
    sift_crt_pg_schema_column(schema: *const SiftStoreSchema, att: i16);
    sift_crt_pg_opfamily(schema: *const SiftStoreSchema, att: i16);
    sift_crt_pg_const_fields(p0: *const PgNode, p1: *const u64);
    sift_crt_pg_var_fields(p0: *const PgNode, p1: *const u64);
    sift_crt_pg_clause_kind(p0: *const PgNode);
    sift_crt_pg_opno(p0: *const PgNode);
    sift_crt_pg_strip_lhs(p0: *const PgNode, p1: *const PgNode);
    sift_crt_pg_array_fields(p0: *const PgNode, p1: *const u64);
    sift_crt_pg_null_test(p0: *const PgNode, p1: *const Expr);
    sift_crt_pg_arg(p0: *const sift_abi::HostCallInfo, i0: i64);
    sift_crt_pg_arg_null(p0: *const sift_abi::HostCallInfo, i0: i64);
    sift_crt_pg_arg_type(p0: *const sift_abi::HostCallInfo, i0: i64);
    sift_crt_pg_collation(p0: *const sift_abi::HostCallInfo);
    sift_crt_pg_index_ready(p0: *const sift_abi::HostRel);
    #[cfg(feature = "testing")]
    sift_crt_pg_limit_rows();
    #[cfg(feature = "testing")]
    sift_crt_pg_defaults();
    #[cfg(feature = "testing")]
    sift_crt_pg_effective();
    #[cfg(feature = "testing")]
    sift_crt_pg_limit_count();
}

unsafe extern "C" {
    pub(crate) fn sift_crt_pg_cache_check(
        value: *mut i32,
        extra: *mut *mut sift_abi::handles::GucExtra,
        source: i32,
    ) -> bool;
    pub(crate) fn sift_crt_pg_session_check(
        value: *mut *mut core::ffi::c_char,
        extra: *mut *mut sift_abi::handles::GucExtra,
        source: i32,
    ) -> bool;
    #[cfg(feature = "testing")]
    pub(crate) fn sift_crt_pg_limits_check(
        value: *mut *mut core::ffi::c_char,
        extra: *mut *mut sift_abi::handles::GucExtra,
        source: i32,
    ) -> bool;
}
