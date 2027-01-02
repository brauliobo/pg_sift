use core::ffi::{c_char, c_void};
use sift_abi::{HostCallInfo, HostMemCtx, HostRel, HostSlot, HostSnap, PgExecutorState, SiftErrBuf, SiftStatus};
mod order_pg;
pub(crate) use order_pg::sift_f2_index_choices;
pub(super) use order_pg::{
    f2r_add_path, f2r_array_values, f2r_auto_paths, f2r_candidates, f2r_card_range, f2r_close_parent,
    f2r_column_clauses, f2r_column_name, f2r_compare_path, f2r_compare_shape, f2r_compare_types, f2r_copy_sample,
    f2r_correlation, f2r_cost_inputs, f2r_cost_visit, f2r_emit_choice, f2r_emit_cluster, f2r_filter_clause,
    f2r_in_lists_cost, f2r_index_size, f2r_journal_info, f2r_lock_parent, f2r_native_order, f2r_num_groups,
    f2r_open_parent, f2r_ordered_paths, f2r_pages_fetched, f2r_parent_index, f2r_parents, f2r_pin_part,
    f2r_planner_indexes, f2r_point_clause, f2r_route_parents, f2r_sample_values, f2r_scalar_int, f2r_scan_close,
    f2r_scan_open, f2r_scan_range, f2r_set_key_order, f2r_swap_origin, f2r_unhold, f2r_visit_stored,
    f2r_withhold_order,
};
pub use order_pg::{install_f2_ord_plan, sift_pg_f1_col_set_option};
mod outputs;
pub(super) use crate::buf_page_pg::track::{
    f2r_begin_memo, f2r_chain_tid, f2r_copy_target, f2r_diff_context, f2r_extract_key, f2r_flush_delete,
    f2r_live_target, f2r_memo_valid, f2r_mute_track, f2r_note_tid, f2r_prepare_track, f2r_publish_track,
    f2r_recursive_track, f2r_register_track, f2r_reset_diff, f2r_reset_track, f2r_stage_close, f2r_stage_open,
    f2r_stage_update, f2r_take_tid, f2r_track_target, f2r_trigger,
};
pub(crate) use outputs::*;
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
    pub(super) fn f2r_def_info(def: *const c_void, info: *mut sift_abi::PgIndexInfo);
    pub(super) fn f2r_schema_def_info(schema: *const sift_abi::handles::SiftColSchema, col: i32, info: *mut sift_abi::PgIndexInfo);
    pub(super) fn f2r_rel_sizes(out: *mut RootRelSizes);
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
    pub(super) fn f2r_new_format(am: i32, out: *mut RootNewFormat);
    pub(super) fn f2r_refresh_info(rel: *mut HostRel, out: *mut RootRefreshInfo);
    pub(super) fn f2r_clear_refresh_error(rel: *mut HostRel);
    pub(super) fn f2r_parse_options(rel: *mut HostRel, r: *mut c_void, names: *mut *mut c_char);
    pub(super) fn f2r_hook_relops(rel: *mut HostRel, out: *mut RootHookRelops);
    pub(super) fn f2r_rename_hash(sc: *const c_void, attno: i16, source: *const c_char, target: *const c_char, out: *mut RootRenameHash);
    pub(super) fn f2r_schema_hash(rel: *mut HostRel, out: *mut RootSchemaHash);
    pub(super) fn f2r_reconcile(rel: *mut HostRel, before: usize);
    pub(super) fn f2r_scope_order(rel: *mut HostRel, r: *const c_void, out: *mut *const c_char);
    pub(super) fn f2r_build_rel(rel: *mut HostRel, ctx: *mut c_void, out: *mut RootBuildRel);
    pub(super) fn f2r_publish_rel(rel: *mut HostRel, f: *mut c_void);
    pub(super) fn f2r_key_values(r: *const c_void, f: *const c_void, vals: *mut c_void, tid: *const c_void, values: *const usize, isnull: *const bool, out: *mut u64);
    pub(super) fn f2r_root_key(cx: *mut HostMemCtx, values: *const usize, att: i32, cached: *mut c_void, key: *const c_char, len: u32, out: *mut RootJsonKey);
    pub(super) fn f2r_make_row(rel: *mut HostRel, f: *mut c_void, rowcxt: *mut HostMemCtx, tid: *const c_void, values: *const usize, isnull: *const bool, writing: bool, out: *mut RootMakeRow);
    pub(super) fn f2r_bounds_spec(rel: *mut HostRel, out: *mut RootBoundsSpec);
    pub(super) fn f2r_time_value(rel: *mut HostRel, heap: *mut HostRel, tup: *mut sift_pg_sys::pg::HeapTupleData, values: *const usize, isnull: *const bool, val: *mut u8, col: i32, from_tuple: bool, out: *mut RootTimeValue);
    pub(super) fn f2r_stage_row(rel: *mut HostRel, f: *const c_void, tid: *const c_void, out: *mut RootStageRow);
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
sift_pg_base::pg_try_status_fns! {
    pub(super) f2r_try_index_open(oid: u32, lock: bool, out: *mut *mut HostRel) => {
        *out = sift_pg_base::pg::server::try_index_open(oid, if lock { sift_pg_base::abi::consts::ACCESS_SHARE_LOCK } else { sift_pg_base::abi::consts::NO_LOCK });
    };
    pub(super) f2r_snapshot_conflict(rel: *mut HostRel, xid: u64) => {
        let _ = (crate::host::bindings().crt.sift_wal_snapshot_conflict)(rel, sift_abi::pg::INVALID_BLOCK_NUMBER, xid);
    };
    pub(super) f2r_open_heap(rel: *mut HostRel, out: *mut RootOpenHeap) => {
        let idx = sift_pg_base::sys::pg_relation_index(rel.cast());
        (*out).heap = sift_pg_base::pg::server::table_open(sift_pg_base::sys::pg_pg_index_indrelid(idx), sift_pg_base::abi::consts::ACCESS_SHARE_LOCK);
        (*out).valid = sift_pg_base::sys::pg_pg_index_isvalid(idx);
    };
    pub(super) f2r_invalidate(rel: *mut HostRel) => {
        sift_pg_base::pg::externs::CacheInvalidateRelcache(rel);
    };
    pub(super) f2r_physical_index(rel: *mut HostRel, out: *mut RootPhysicalIndex) => {
        if sift_pg_base::sys::pg_pg_class_relkind(sift_pg_base::sys::pg_relation_class(rel.cast())) != b'I'
            && sift_pg_base::pg::server::RelationGetNumberOfBlocksInFork(rel, 0) != 0
        {
            (*out).physical = true;
            (*out).oid = sift_pg_base::sys::pg_relation_id(rel.cast());
        }
    };
    pub(super) f2r_free_track(slot: *mut HostSlot, estate: *mut PgExecutorState) => {
        if !slot.is_null() { sift_pg_base::pg::server::ExecDropSingleTupleTableSlot(slot); }
        if !estate.is_null() { sift_pg_base::pg::externs::FreeExecutorState(estate); }
    };
    pub(super) f2r_open_track(oid: u32, out: *mut *mut HostRel) => {
        *out = sift_pg_base::pg::server::index_open(oid, sift_pg_base::abi::consts::ROW_EXCLUSIVE_LOCK);
    };
    pub(super) f2r_extend_logged(rel: *mut HostRel, blocks: u32) => {
        crate::manifest::rt::io_meta::sift_blk_extend_logged(&*rel, blocks);
    };
}
sift_pg_base::pg_plain_fns! {
    pub(super) f2r_rel_ids(rel: *mut HostRel, out: *mut RootRelIds) -> () => {
        (*out).relid = sift_pg_base::sys::pg_relation_id(rel.cast());
        (*out).subid = sift_pg_sys::pg::GetCurrentSubTransactionId();
    };
    pub(super) f2r_delete_recursive(cx: *mut HostMemCtx) -> () => {
        sift_pg_base::pg::externs::MemoryContextDelete(cx);
    };
    pub(super) f2r_close_copy(rel: *mut HostRel, keep_lock: bool) -> () => {
        sift_pg_base::pg::externs::relation_close(rel, if keep_lock { sift_pg_base::abi::consts::NO_LOCK } else { sift_pg_base::abi::consts::ROW_EXCLUSIVE_LOCK });
    };
    pub(super) f2r_index_close(rel: *mut HostRel, unlock: bool) -> () => sift_pg_base::pg::externs::index_close(rel, if unlock { sift_pg_base::abi::consts::ACCESS_SHARE_LOCK } else { sift_pg_base::abi::consts::NO_LOCK });
    pub(super) f2r_seal_close(rel: *mut HostRel, idx: *mut HostRel) -> () => { sift_pg_base::pg::externs::index_close(idx, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK); sift_pg_base::pg::externs::table_close(rel, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK); };
    pub(super) f2r_rel_id(rel: *mut HostRel) -> u32 => sift_pg_base::sys::pg_relation_id(rel.cast());
    pub(super) f2r_close_hear(rel: *mut HostRel) -> () => sift_pg_base::pg::externs::table_close(rel, sift_pg_base::abi::consts::NO_LOCK);
    pub(super) f2r_close_heap(rel: *mut HostRel) -> () => sift_pg_base::pg::externs::table_close(rel, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK);
    pub(super) f2r_rel_locator(rel: *mut HostRel, out: *mut RootRelLocator) -> () => {
        let l = sift_pg_base::sys::pg_layout();
        let b = rel.cast::<u8>();
        (*out).spc_oid = b.byte_add(l.relation_spc).cast::<u32>().read_unaligned();
        (*out).db_oid = b.byte_add(l.relation_db).cast::<u32>().read_unaligned();
        (*out).rel_number = b.byte_add(l.relation_number).cast::<u32>().read_unaligned();
        (*out).temporary = sift_pg_base::sys::pg_pg_class_persistence(sift_pg_base::sys::pg_relation_class(rel.cast())) == b't';
    };
}
