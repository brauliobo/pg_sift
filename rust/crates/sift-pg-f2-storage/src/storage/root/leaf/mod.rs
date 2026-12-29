use super::plan::order::{CSiftColSample, SampleVisitFn};
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPartDesc};
use crate::f2::storage::l0::ops::CL0Bounds;
use core::ffi::{c_char, c_void};
use sift_abi::{
    HostCallInfo, HostMemCtx, HostPlannerInfo, HostRel, HostSlot, HostSnap, HostTransactionStage,
    PgExecutorState, SiftErrBuf, SiftStatus,
};
use sift_f2_wire::cost_est::NativeOrderCol;
mod outputs;
pub(super) use outputs::*;
unsafe extern "C" {
    #[cfg(feature = "testing")]
    pub(super) fn f2r_test_init_hash(
        fcinfo: *mut HostCallInfo,
        out: *mut RootTestInitHash,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg(feature = "testing")]
    pub(super) fn f2r_test_reset(fcinfo: *mut HostCallInfo) -> bool;
    #[cfg(feature = "testing")]
    pub(super) fn f2r_test_track_xid(
        fcinfo: *mut HostCallInfo,
        out: *mut RootTestTrackXid,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg(feature = "testing")]
    pub(super) fn f2r_test_seal(
        fcinfo: *mut HostCallInfo,
        absolute: bool,
        out: *mut RootTestSeal,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_write_pages(
        rel: *mut HostRel,
        smgr: *mut c_void,
        fork: i32,
        use_wal: bool,
        build: unsafe extern "C" fn(*mut u8, *mut u8, *mut u8, *const c_void),
        arg: *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_register_track(
        xact: unsafe extern "C" fn(),
        subxact: unsafe extern "C" fn(u32),
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_publish_track(
        entry: *mut c_void,
        state: *mut c_void,
        release: unsafe extern "C" fn(*mut c_void),
    );
}
sift_pg_base::pg_extern! {
    pub(super) fn f2r_count_hits();
    pub(super) fn f2r_count_refreshes();
    pub(super) fn f2r_count_builds();
    pub(super) fn f2r_count_private_builds();
    pub(super) fn f2r_count_partlists_read();
    pub(super) fn f2r_visit_fingerprint();
    pub(super) fn f2r_visit_admit_directory();
    pub(super) fn f2r_visit_load();
    pub(super) fn f2r_visit_plan_scope_map_get();
    pub(super) fn f2r_visit_plan_scope_map_put();
    pub(super) fn f2r_count_unique_warm_fp_part(delta: u64);
    pub(super) fn f2r_count_scope_map_compare(delta: u64);
    pub(super) fn f2r_read_leaf_dir();
    pub(super) fn f2r_cache_note(hit: bool) -> bool;
    pub(super) fn f2r_scope_map_size() -> usize;
    pub(super) fn f2r_cube_size() -> usize;
    pub(super) fn f2r_scope_map_key(map: *const c_void, out: *mut RootScopeMapKey);
    pub(super) fn f2r_write_scope_map(map: *mut c_void, ord: i32, meta_gen: u64, schema_hash: u32, maps: *const sift_abi::handles::SiftScopeMapMeasures, dims: *const sift_abi::handles::SiftF2ScopeLayout, has_bins: bool, bins: *const sift_abi::handles::SiftScopeBaseBins);
    pub(super) fn f2r_pop_snapshot();
    pub(super) fn f2r_error_note(error: *const sift_abi::PgErrorData, msg: *mut u8, capacity: usize, out: *mut RootErrorNote);
    pub(super) fn f2r_max_leaves() -> i32;
    pub(super) fn f2r_rel_ids(rel: *mut HostRel, out: *mut RootRelIds);
    pub(super) fn f2r_def_info(def: *const c_void, info: *mut sift_abi::PgIndexInfo);
    pub(super) fn f2r_schema_def_info(schema: *const sift_abi::handles::SiftColSchema, col: i32, info: *mut sift_abi::PgIndexInfo);
    pub(super) fn f2r_rel_sizes(out: *mut RootRelSizes);
    pub(super) fn f2r_unhold(pin: *mut CSiftF2PartPin);
    pub(super) fn f2r_close_parent(rel: *mut HostRel, idx: *mut sift_abi::HostRel, unlock: bool);
    pub(super) fn f2r_def_fields(d: *const c_void, out: *mut RootDefFields);
    pub(super) fn f2r_scan_close(snap: *mut HostSnap, slot: *mut HostSlot);
    pub(super) fn f2r_compare_shape(ip: *mut sift_abi::handles::IndexPath, ri: *mut sift_abi::handles::RestrictInfo, out: *mut RootCompareShape);
    pub(super) fn f2r_pages_fetched(root: *mut sift_abi::HostPlannerInfo, path: *mut sift_abi::handles::IndexPath, pages: f64, index_pages: f64) -> f64;
    pub(super) fn f2r_cost_visit();
    pub(super) fn f2r_take_tid(rel: *mut HostRel, tid: *const c_void, out: *mut RootTakeTid);
    pub(super) fn f2r_begin_memo(rel: *mut HostRel, idx: *mut sift_abi::HostRel, out: *mut RootBeginMemo);
    pub(super) fn f2r_memo_valid(generation: u64) -> bool;
    pub(super) fn f2r_delete_recursive(old: *mut sift_abi::HostMemCtx, cx: *mut sift_abi::HostMemCtx);
    pub(super) fn f2r_mute_track(rel: *mut HostRel, entry: *mut c_void);
    pub(super) fn f2r_close_copy(rel: *mut HostRel, keep_lock: bool);
    pub(super) fn f2r_stage_close(rel: *mut HostRel, ctx: *mut sift_abi::handles::SiftErrCtx);
    pub(super) fn f2r_reset_diff(slot: *mut sift_abi::HostSlot, cx: *mut sift_abi::HostMemCtx);
    pub(super) fn f2r_snapshot_info(snap: *mut HostSnap, out: *mut RootSnapshotInfo);
}
sift_pg_base::pg_status! {
    pub(super) fn f2r_cache_env(rel: *mut HostRel, out: *mut RootCacheEnv);
    pub(super) fn f2r_cache_init(out: *mut *mut HostMemCtx);
    pub(super) fn f2r_read_scope_map(map: *const c_void, ord: i32, meta_gen: u64, maps: *mut c_void, dims: *mut c_void, bins: *mut c_void, out: *mut RootReadScopeMap);
    pub(super) fn f2r_inspect_index(oid: u32, out: *mut *mut sift_abi::HostRel);
    pub(super) fn f2r_seal_callback(unreg: bool);
    pub(super) fn f2r_seal_open(oid: u32, out: *mut RootSealOpen);
    pub(super) fn f2r_seal_visible(rel: *mut HostRel, xmin: u32, out: *mut bool);
    pub(super) fn f2r_seal_snapshot(rel: *mut HostRel);
    pub(super) fn f2r_upgrade_info(rel: *mut HostRel, out: *mut RootUpgradeInfo);
    pub(super) fn f2r_manifest_version(rel: *mut HostRel, out: *mut u64);
    pub(super) fn f2r_try_meta_lock(rel: *mut HostRel, write: bool, out: *mut RootTryMetaLock);
    pub(super) fn f2r_seal_init(rel: *mut HostRel, hash: u32);
    pub(super) fn f2r_extend_logged(rel: *mut HostRel, blocks: u32);
    pub(super) fn f2r_new_format(am: i32, out: *mut RootNewFormat);
    pub(super) fn f2r_refresh_info(rel: *mut HostRel, out: *mut RootRefreshInfo);
    pub(super) fn f2r_clear_refresh_error(rel: *mut HostRel);
    pub(super) fn f2r_parse_options(rel: *mut HostRel, r: *mut c_void, names: *mut *mut c_char);
    pub(super) fn f2r_hook_relops(rel: *mut HostRel, out: *mut RootHookRelops);
    pub(super) fn f2r_physical_index(rel: *mut HostRel, out: *mut RootPhysicalIndex);
    pub(super) fn f2r_rename_hash(sc: *const c_void, attno: i16, source: *const c_char, target: *const c_char, out: *mut RootRenameHash);
    pub(super) fn f2r_schema_hash(rel: *mut HostRel, out: *mut RootSchemaHash);
    pub(super) fn f2r_invalidate(rel: *mut HostRel);
    pub(super) fn f2r_reconcile(rel: *mut HostRel, before: usize);
    pub(super) fn f2r_scope_order(rel: *mut HostRel, r: *const c_void, out: *mut *const c_char);
    pub(super) fn f2r_build_rel(rel: *mut HostRel, ctx: *mut c_void, out: *mut RootBuildRel);
    pub(super) fn f2r_publish_rel(rel: *mut HostRel, f: *mut c_void);
    pub(super) fn f2r_key_values(r: *const c_void, f: *const c_void, vals: *mut c_void, tid: *const c_void, values: *const usize, isnull: *const bool, out: *mut u64);
    pub(super) fn f2r_root_key(cx: *mut HostMemCtx, values: *const usize, att: i32, cached: *mut c_void, key: *const c_char, len: u32, out: *mut RootJsonKey);
    pub(super) fn f2r_make_row(rel: *mut HostRel, f: *mut c_void, rowcxt: *mut HostMemCtx, tid: *const c_void, values: *const usize, isnull: *const bool, writing: bool, out: *mut RootMakeRow);
    pub(super) fn f2r_bounds_spec(rel: *mut HostRel, out: *mut RootBoundsSpec);
    pub(super) fn f2r_time_value(rel: *mut HostRel, heap: *mut HostRel, tup: *mut sift_abi::handles::HeapTupleData, values: *const usize, isnull: *const bool, val: *mut u8, col: i32, from_tuple: bool, out: *mut RootTimeValue);
    pub(super) fn f2r_stage_row(rel: *mut HostRel, f: *const c_void, tid: *const c_void, out: *mut RootStageRow);
    pub(super) fn f2r_index_size(rel: *mut HostRel, is_index: bool, out: *mut RootIndexSize);
    pub(super) fn f2r_column_name(rel: *mut HostRel, col: i32, buf: *mut c_char, capacity: usize);
    pub(super) fn f2r_emit_choice(rsi: *mut sift_abi::handles::ReturnSetInfo, qname: *const c_char, choice: *const c_char, value: *const c_char, cost: *const c_char, why: *const c_char, off: *const c_char);
    pub(super) fn f2r_scalar_int(rel: *mut HostRel, col: i32, out: *mut bool);
    pub(super) fn f2r_pin_part(rel: *mut HostRel, desc: *const CSiftPartDesc, part_id: u32, out: *mut *mut CSiftF2PartPin);
    pub(super) fn f2r_emit_cluster(rsi: *mut sift_abi::handles::ReturnSetInfo, idx: *mut sift_abi::HostRel, col: i32, units: i64, zones: *mut c_void, n: i64, nbad: i64, width: f64, scored: bool);
    pub(super) fn f2r_parents(rel: *mut HostRel, idx: *mut sift_abi::HostRel, tables: *mut u32, indexes: *mut u32, atts: *mut i16, out: *mut i32);
    pub(super) fn f2r_open_parent(table_oid: u32, index_oid: u32, out: *mut RootOpenParent);
    pub(super) fn f2r_lock_parent(rel: *mut HostRel, brief: bool, out: *mut bool);
    pub(super) fn f2r_parent_index(rel: *mut HostRel, oid: u32, att: i16, enable_tracking: bool, out: *mut *mut sift_abi::HostRel);
    pub(super) fn f2r_route_parents(rel: *mut HostRel, idx: *mut sift_abi::HostRel, out: *mut bool);
    pub(super) fn f2r_resolve(rel: *mut HostRel, idx: *mut sift_abi::HostRel);
    pub(super) fn f2r_journal_info(rel: *mut HostRel, idx: *mut sift_abi::HostRel, out: *mut RootJournalInfo);
    pub(super) fn f2r_swap_origin(rel: *mut HostRel, idx: *mut sift_abi::HostRel, out: *mut u32);
    pub(super) fn f2r_native_order(rel: *mut HostRel, cols: *mut NativeOrderCol, out: *mut RootNativeOrder);
    pub(super) fn f2r_visit_stored(rel: *mut HostRel, s: *const CSiftColSample, visit: SampleVisitFn, arg: *mut c_void);
    pub(super) fn f2r_scan_range(rel: *mut HostRel, snap: *mut HostSnap, slot: *mut HostSlot, start: u32, len: u32, range: i32, limit: i32, seen: i32, visit: SampleVisitFn, arg: *mut c_void, out: *mut i32);
    pub(super) fn f2r_scan_open(rel: *mut HostRel, out: *mut RootScanOpen);
    pub(super) fn f2r_copy_sample(rel: *mut HostRel, s: *mut CSiftColSample, budget: usize);
    pub(super) fn f2r_auto_paths(rel: *mut HostRel, idx: *mut sift_abi::HostRel, sample: *const CSiftColSample, out: *mut RootAutoPaths);
    pub(super) fn f2r_candidates(rel: *mut HostRel, idx: *mut sift_abi::HostRel, candidates: *mut c_void, capacity: i32, out: *mut i32);
    pub(super) fn f2r_sample_values(rel: *mut HostRel, s: *const CSiftColSample, hatts: *const i16, nc: i32, rows: u32, vals: *mut i64, nulls: *mut bool);
    pub(super) fn f2r_set_key_order(rel: *mut HostRel, idx: *mut sift_abi::HostRel, entity: i16, time_att: i16);
    pub(super) fn f2r_planner_indexes(root: *mut HostPlannerInfo, r: *mut c_void, out: *mut RootPlannerIndexes);
    pub(super) fn f2r_withhold_order(ii: *mut c_void);
    pub(super) fn f2r_ordered_paths(r: *mut c_void, out: *mut RootOrderedPaths);
    pub(super) fn f2r_compare_types(root: *mut sift_abi::HostPlannerInfo, r: *mut c_void, ip: *mut c_void, ri: *mut c_void, i: i32, out: *mut RootCompareTypes);
    pub(super) fn f2r_compare_path(root: *mut HostPlannerInfo, ip: *mut c_void, ri: *mut c_void, count: i32, out: *mut *mut c_void);
    pub(super) fn f2r_add_path(r: *mut c_void, path: *mut sift_abi::PgNode);
    pub(super) fn f2r_cost_inputs(root: *mut HostPlannerInfo, path: *mut sift_abi::PgNode, out: *mut RootCostInputs);
    pub(super) fn f2r_correlation(root: *mut sift_abi::HostPlannerInfo, path: *mut sift_abi::PgNode, out: *mut f64);
    pub(super) fn f2r_column_clauses(root: *mut sift_abi::HostPlannerInfo, path: *mut sift_abi::PgNode, col: i32, out: *mut RootColumnClauses);
    pub(super) fn f2r_filter_clause(root: *mut sift_abi::HostPlannerInfo, ri: *mut c_void, fam: u32, out: *mut RootFilterClause);
    pub(super) fn f2r_in_lists_cost(path: *mut sift_abi::PgNode, items: *const *mut c_void, count: i32, out: *mut f64);
    pub(super) fn f2r_num_groups(root: *mut sift_abi::HostPlannerInfo, path: *mut sift_abi::PgNode, items: *const *mut c_void, count: i32, out: *mut f64);
    pub(super) fn f2r_card_range(path: *mut sift_abi::PgNode, irel: *mut sift_abi::HostRel, out: *mut RootCardRange);
    pub(super) fn f2r_array_values(constant: *mut sift_abi::PgNode, values: *mut i64, capacity: i32, out: *mut RootArrayValues);
    pub(super) fn f2r_point_clause(path: *mut sift_abi::PgNode, pos: i32, out: *mut RootPointClause);
    pub(super) fn f2r_note_tid(rel: *mut HostRel, tid: *const c_void, out: *mut RootNoteTid);
    pub(super) fn f2r_trigger(fcinfo: *mut HostCallInfo, out: *mut RootTrigger);
    pub(super) fn f2r_track_target(cx: *mut sift_abi::HostMemCtx, idx: *mut sift_abi::HostRel, heap: *mut HostRel, ia: *mut i16, ha: *mut i16, out: *mut RootTrackTarget);
    pub(super) fn f2r_prepare_track(cx: *mut sift_abi::HostMemCtx, idx: *mut sift_abi::HostRel, heap: *mut HostRel, out: *mut RootPrepareTrack);
    pub(super) fn f2r_extract_key(td: *mut sift_abi::PgTupleDesc, tid: *const c_void, idx: *mut sift_abi::HostRel, cells: *mut c_void, key: *mut u8, info: *mut sift_abi::PgIndexInfo, estate: *mut PgExecutorState, slot: *mut sift_abi::HostSlot, pred: *mut c_void, iatt: *const i16, hatt: *const i16, bounds: *mut CL0Bounds, direct: bool, is_new: bool, out: *mut RootExtractKey);
    pub(super) fn f2r_free_track(slot: *mut sift_abi::HostSlot, estate: *mut PgExecutorState);
    pub(super) fn f2r_open_track(oid: u32, out: *mut *mut sift_abi::HostRel);
    pub(super) fn f2r_recursive_track(out: *mut RootRecursiveTrack);
    pub(super) fn f2r_reset_track(entry: *mut c_void, out: *mut *mut c_void);
    pub(super) fn f2r_live_target(oid: u32, out: *mut RootLiveTarget);
    pub(super) fn f2r_copy_target(oid: u32, out: *mut RootCopyTarget);
    pub(super) fn f2r_diff_context(cx: *mut sift_abi::HostMemCtx, idx: *mut sift_abi::HostRel, live: bool, out: *mut *mut sift_abi::HostMemCtx);
    pub(super) fn f2r_chain_tid(td: *mut sift_abi::PgTupleDesc, roots: *mut c_void, out: *mut RootChainTid);
    pub(super) fn f2r_stage_open(td: *mut sift_abi::PgTupleDesc, ctx: *mut c_void, tid: *const c_void, oid: u32, out: *mut RootStageOpen);
    pub(super) fn f2r_flush_delete(rel: *mut HostRel, stage: *mut HostTransactionStage, tid: u64, out: *mut RootFlushDelete);
    pub(super) fn f2r_stage_update(td: *mut sift_abi::PgTupleDesc, idx: *mut sift_abi::HostRel, stage: *mut HostTransactionStage, range: *mut c_void, cx: *mut HostMemCtx, info: *mut sift_abi::PgIndexInfo, estate: *mut PgExecutorState, slot: *mut HostSlot, pred: *mut c_void, tid: u64, queued: bool, direct: bool, kept: bool, out: *mut bool);
    pub(super) fn f2r_hear_info(rel: *mut HostRel, idx: *mut sift_abi::HostRel, out: *mut RootHearInfo);
    pub(super) fn f2r_origin_evidence(rel: *mut HostRel, idx: *mut sift_abi::HostRel, check: bool, concurrent: bool, out: *mut RootOriginEvidence);
    pub(super) fn f2r_hear_step(rel: *mut HostRel, idx: *mut sift_abi::HostRel, out: *mut i32);
    pub(super) fn f2r_install_hear(rel: *mut HostRel, idx: *mut sift_abi::HostRel, concurrent: bool, out: *mut bool);
    pub(super) fn f2r_hear_state(idx: *mut sift_abi::HostRel, out: *mut RootHearState);
    pub(super) fn f2r_remove_hear(idx: *mut sift_abi::HostRel);
    pub(super) fn f2r_open_hear(idx: *mut sift_abi::HostRel, out: *mut *mut sift_abi::HostRel);
    pub(super) fn f2r_seal_state(rel: *mut HostRel, out: *mut RootSealState);
    pub(super) fn f2r_xid_bounds(heap: *mut HostRel, out: *mut RootXidBounds);
    pub(super) fn f2r_removable(heap: *mut HostRel, xmin: u32, out: *mut bool);
    pub(super) fn f2r_enqueue_seal(rel: *mut HostRel);
    pub(super) fn f2r_seal_eligibility(rel: *mut HostRel, heap: *mut HostRel, out: *mut RootSealEligibility);
    pub(super) fn f2r_readiness(rel: *mut HostRel, heap: *mut HostRel, snap: *mut HostSnap, flags: u32, xid: u32, out: *mut RootReadiness);
}
pub(super) use crate::host::{
    sift_cache_adopt_in as f2r_cache_adopt_in, sift_cache_commit as f2r_cache_commit,
    sift_cache_delete_context as f2r_cache_delete_context,
    sift_cache_resync_context as f2r_cache_resync_context,
    sift_cache_retire_context as f2r_cache_retire_context, sift_cache_room as f2r_cache_room,
};
#[inline]
pub(super) unsafe fn f2r_try_index_open(
    oid: u32,
    lock: bool,
    out: *mut *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use sift_pg_base::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::server::try_index_open(
                oid,
                if lock { ACCESS_SHARE_LOCK } else { NO_LOCK },
            )
        })
    } {
        Ok(rel) => {
            unsafe { *out = rel };
            SiftStatus::Ok
        }
        Err(e) => crate::guard::write_err_buf(err, &e),
    }
}
#[inline]
pub(super) unsafe fn f2r_index_close(rel: *mut HostRel, unlock: bool) {
    use sift_pg_base::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};
    unsafe {
        sift_pg_base::pg::externs::index_close(
            rel,
            if unlock { ACCESS_SHARE_LOCK } else { NO_LOCK },
        );
    }
}
#[inline]
pub(super) unsafe fn f2r_seal_close(rel: *mut HostRel, idx: *mut HostRel) {
    use sift_pg_base::abi::consts::ACCESS_SHARE_LOCK;
    unsafe {
        sift_pg_base::pg::externs::index_close(idx, ACCESS_SHARE_LOCK);
        sift_pg_base::pg::externs::table_close(rel, ACCESS_SHARE_LOCK);
    }
}
#[inline]
pub(super) unsafe fn f2r_rel_id(rel: *mut HostRel) -> u32 {
    unsafe { sift_pg_base::sys::pg_relation_id(rel.cast()) }
}
#[inline]
pub(super) unsafe fn f2r_rel_locator(rel: *mut HostRel, out: *mut RootRelLocator) {
    let layout = sift_pg_base::sys::pg_layout();
    let base = rel.cast::<u8>();
    unsafe {
        (*out).spc_oid = base.byte_add(layout.relation_spc).cast::<u32>().read();
        (*out).db_oid = base.byte_add(layout.relation_db).cast::<u32>().read();
        (*out).rel_number = base.byte_add(layout.relation_number).cast::<u32>().read();
        (*out).temporary = sift_pg_base::sys::pg_pg_class_persistence(
            sift_pg_base::sys::pg_relation_class(rel.cast()),
        ) == b't';
    }
}
#[inline]
pub(super) unsafe fn f2r_close_hear(rel: *mut HostRel) {
    unsafe { sift_pg_base::pg::externs::table_close(rel, sift_pg_base::abi::consts::NO_LOCK) };
}
#[inline]
pub(super) unsafe fn f2r_close_heap(rel: *mut HostRel) {
    unsafe {
        sift_pg_base::pg::externs::table_close(rel, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK);
    }
}
#[inline]
pub(super) unsafe fn f2r_snapshot_conflict(
    rel: *mut HostRel,
    xid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let _ = crate::host::sift_wal_snapshot_conflict(
                rel,
                sift_abi::pg::INVALID_BLOCK_NUMBER,
                xid,
            );
        })
    } {
        Ok(()) => SiftStatus::Ok,
        Err(e) => crate::guard::write_err_buf(err, &e),
    }
}
#[inline]
pub(super) unsafe fn f2r_open_heap(
    rel: *mut HostRel,
    out: *mut RootOpenHeap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let idx = sift_pg_base::sys::pg_relation_index(rel.cast());
            let heap = sift_pg_base::pg::server::table_open(
                sift_pg_base::sys::pg_pg_index_indrelid(idx),
                sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
            );
            let valid = sift_pg_base::sys::pg_pg_index_isvalid(idx);
            (heap, valid)
        })
    } {
        Ok((heap, valid)) => {
            unsafe {
                (*out).heap = heap;
                (*out).valid = valid;
            }
            SiftStatus::Ok
        }
        Err(e) => crate::guard::write_err_buf(err, &e),
    }
}
