use super::plan::order::{CSiftColSample, SampleVisitFn};
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPartDesc};
use crate::f2::storage::l0::ops::CL0Bounds;
use core::ffi::{c_char, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::cost_est::NativeOrderCol;

mod outputs;
pub(super) use outputs::*;

unsafe extern "C" {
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
    pub(super) fn f2r_cache_env(
        rel: *mut sift_abi::HostRel,
        out: *mut RootCacheEnv,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_cache_init(out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn f2r_cache_note(hit: bool) -> bool;
    pub(super) fn f2r_cache_adopt_in(child: *mut c_void, parent: *mut c_void);
    pub(super) fn f2r_cache_delete_context(cx: *mut c_void);
    pub(super) fn f2r_cache_resync_context(cx: *mut c_void);
    pub(super) fn f2r_cache_retire_context(cx: *mut c_void);
    pub(super) fn f2r_cache_commit() -> bool;
    pub(super) fn f2r_cache_room(bytes: usize) -> bool;
    pub(super) fn f2r_scope_map_size() -> usize;
    pub(super) fn f2r_cube_size() -> usize;
    pub(super) fn f2r_scope_map_key(map: *const c_void, out: *mut RootScopeMapKey);
    pub(super) fn f2r_read_scope_map(
        map: *const c_void,
        ord: i32,
        meta_gen: u64,
        maps: *mut c_void,
        dims: *mut c_void,
        bins: *mut c_void,
        out: *mut RootReadScopeMap,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_write_scope_map(
        map: *mut c_void,
        ord: i32,
        meta_gen: u64,
        schema_hash: u32,
        maps: *const c_void,
        dims: *const c_void,
        has_bins: bool,
        bins: *const c_void,
    );
    #[cfg(feature = "testing")]
    pub(super) fn f2r_test_init_hash(
        fcinfo: *mut sift_abi::HostCallInfo,
        out: *mut RootTestInitHash,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg(feature = "testing")]
    pub(super) fn f2r_test_reset(fcinfo: *mut sift_abi::HostCallInfo) -> bool;
    #[cfg(feature = "testing")]
    pub(super) fn f2r_test_track_xid(
        fcinfo: *mut sift_abi::HostCallInfo,
        out: *mut RootTestTrackXid,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg(feature = "testing")]
    pub(super) fn f2r_test_seal(
        fcinfo: *mut sift_abi::HostCallInfo,
        absolute: bool,
        out: *mut RootTestSeal,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_try_index_open(
        oid: u32,
        lock: bool,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_index_close(rel: *mut sift_abi::HostRel, unlock: bool);
    pub(super) fn f2r_inspect_index(
        oid: u32,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_seal_callback(unreg: bool, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn f2r_seal_open(
        oid: u32,
        out: *mut RootSealOpen,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_seal_visible(
        rel: *mut sift_abi::HostRel,
        xmin: u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_seal_close(rel: *mut sift_abi::HostRel, idx: *mut c_void);
    pub(super) fn f2r_seal_snapshot(
        rel: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_pop_snapshot();
    pub(super) fn f2r_rel_id(rel: *mut sift_abi::HostRel) -> u32;
    pub(super) fn f2r_upgrade_info(
        rel: *mut sift_abi::HostRel,
        out: *mut RootUpgradeInfo,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_rel_locator(rel: *mut sift_abi::HostRel, out: *mut RootRelLocator);
    pub(super) fn f2r_manifest_version(
        rel: *mut sift_abi::HostRel,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_try_meta_lock(
        rel: *mut sift_abi::HostRel,
        write: bool,
        out: *mut RootTryMetaLock,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_seal_init(
        rel: *mut sift_abi::HostRel,
        hash: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_extend_logged(
        rel: *mut sift_abi::HostRel,
        blocks: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_write_pages(
        rel: *mut sift_abi::HostRel,
        smgr: *mut c_void,
        fork: i32,
        use_wal: bool,
        build: unsafe extern "C" fn(*mut u8, *mut u8, *mut u8, *const c_void),
        arg: *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_new_format(
        am: i32,
        out: *mut RootNewFormat,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_error_note(
        error: *const c_void,
        msg: *mut u8,
        capacity: usize,
        out: *mut RootErrorNote,
    );
    pub(super) fn f2r_refresh_info(
        rel: *mut sift_abi::HostRel,
        out: *mut RootRefreshInfo,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_clear_refresh_error(
        rel: *mut sift_abi::HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_max_leaves() -> i32;
    pub(super) fn f2r_parse_options(
        rel: *mut sift_abi::HostRel,
        r: *mut c_void,
        names: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_hook_relops(
        rel: *mut sift_abi::HostRel,
        out: *mut RootHookRelops,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_rel_ids(rel: *mut sift_abi::HostRel, out: *mut RootRelIds);
    pub(super) fn f2r_physical_index(
        rel: *mut sift_abi::HostRel,
        out: *mut RootPhysicalIndex,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_rename_hash(
        sc: *const c_void,
        attno: i16,
        source: *const c_char,
        target: *const c_char,
        out: *mut RootRenameHash,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_schema_hash(
        rel: *mut sift_abi::HostRel,
        out: *mut RootSchemaHash,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_invalidate(rel: *mut sift_abi::HostRel, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn f2r_reconcile(
        rel: *mut sift_abi::HostRel,
        before: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_def_info(def: *const c_void, info: *mut c_void);
    pub(super) fn f2r_schema_def_info(schema: *const c_void, col: i32, info: *mut c_void);
    pub(super) fn f2r_scope_order(
        rel: *mut sift_abi::HostRel,
        r: *const c_void,
        out: *mut *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_build_rel(
        rel: *mut sift_abi::HostRel,
        ctx: *mut c_void,
        out: *mut RootBuildRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_publish_rel(
        rel: *mut sift_abi::HostRel,
        f: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_rel_sizes(out: *mut RootRelSizes);
    pub(super) fn f2r_key_values(
        r: *const c_void,
        f: *const c_void,
        vals: *mut c_void,
        tid: *const c_void,
        values: *const usize,
        isnull: *const bool,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_root_key(
        cx: *mut c_void,
        values: *const usize,
        att: i32,
        cached: *mut c_void,
        key: *const c_char,
        len: u32,
        out: *mut RootJsonKey,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_make_row(
        rel: *mut sift_abi::HostRel,
        f: *mut c_void,
        rowcxt: *mut c_void,
        tid: *const c_void,
        values: *const usize,
        isnull: *const bool,
        writing: bool,
        out: *mut RootMakeRow,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_bounds_spec(
        rel: *mut sift_abi::HostRel,
        out: *mut RootBoundsSpec,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_time_value(
        rel: *mut sift_abi::HostRel,
        heap: *mut sift_abi::HostRel,
        tup: *mut c_void,
        values: *const usize,
        isnull: *const bool,
        val: *mut c_void,
        col: i32,
        from_tuple: bool,
        out: *mut RootTimeValue,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_stage_row(
        rel: *mut sift_abi::HostRel,
        f: *const c_void,
        tid: *const c_void,
        out: *mut RootStageRow,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_index_size(
        rel: *mut sift_abi::HostRel,
        is_index: bool,
        out: *mut RootIndexSize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_column_name(
        rel: *mut sift_abi::HostRel,
        col: i32,
        buf: *mut c_char,
        capacity: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_emit_choice(
        rsi: *mut c_void,
        qname: *const c_char,
        choice: *const c_char,
        value: *const c_char,
        cost: *const c_char,
        why: *const c_char,
        off: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_scalar_int(
        rel: *mut sift_abi::HostRel,
        col: i32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_pin_part(
        rel: *mut sift_abi::HostRel,
        desc: *const CSiftPartDesc,
        part_id: u32,
        out: *mut *mut CSiftF2PartPin,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_unhold(pin: *mut CSiftF2PartPin);
    pub(super) fn f2r_emit_cluster(
        rsi: *mut c_void,
        idx: *mut c_void,
        col: i32,
        units: i64,
        zones: *mut c_void,
        n: i64,
        nbad: i64,
        width: f64,
        scored: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_parents(
        rel: *mut sift_abi::HostRel,
        idx: *mut c_void,
        tables: *mut u32,
        indexes: *mut u32,
        atts: *mut i16,
        out: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_open_parent(
        table_oid: u32,
        index_oid: u32,
        out: *mut RootOpenParent,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_lock_parent(
        rel: *mut sift_abi::HostRel,
        brief: bool,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_close_parent(rel: *mut sift_abi::HostRel, idx: *mut c_void, unlock: bool);
    pub(super) fn f2r_parent_index(
        rel: *mut sift_abi::HostRel,
        oid: u32,
        att: i16,
        enable_tracking: bool,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_route_parents(
        rel: *mut sift_abi::HostRel,
        idx: *mut c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_resolve(
        rel: *mut sift_abi::HostRel,
        idx: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_journal_info(
        rel: *mut sift_abi::HostRel,
        idx: *mut c_void,
        out: *mut RootJournalInfo,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_swap_origin(
        rel: *mut sift_abi::HostRel,
        idx: *mut c_void,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_native_order(
        rel: *mut sift_abi::HostRel,
        cols: *mut NativeOrderCol,
        out: *mut RootNativeOrder,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_def_fields(d: *const c_void, out: *mut RootDefFields);
    pub(super) fn f2r_visit_stored(
        rel: *mut sift_abi::HostRel,
        s: *const CSiftColSample,
        visit: SampleVisitFn,
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_scan_range(
        rel: *mut sift_abi::HostRel,
        snap: *mut c_void,
        slot: *mut c_void,
        start: u32,
        len: u32,
        range: i32,
        limit: i32,
        seen: i32,
        visit: SampleVisitFn,
        arg: *mut c_void,
        out: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_scan_open(
        rel: *mut sift_abi::HostRel,
        out: *mut RootScanOpen,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_scan_close(snap: *mut c_void, slot: *mut c_void);
    pub(super) fn f2r_copy_sample(
        rel: *mut sift_abi::HostRel,
        s: *mut CSiftColSample,
        budget: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_auto_paths(
        rel: *mut sift_abi::HostRel,
        idx: *mut c_void,
        sample: *const CSiftColSample,
        out: *mut RootAutoPaths,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_candidates(
        rel: *mut sift_abi::HostRel,
        idx: *mut c_void,
        candidates: *mut c_void,
        capacity: i32,
        out: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_sample_values(
        rel: *mut sift_abi::HostRel,
        s: *const CSiftColSample,
        hatts: *const i16,
        nc: i32,
        rows: u32,
        vals: *mut i64,
        nulls: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_set_key_order(
        rel: *mut sift_abi::HostRel,
        idx: *mut c_void,
        entity: i16,
        time_att: i16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_planner_indexes(
        root: *mut c_void,
        r: *mut c_void,
        out: *mut RootPlannerIndexes,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_withhold_order(ii: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn f2r_ordered_paths(
        r: *mut c_void,
        out: *mut RootOrderedPaths,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_compare_shape(ip: *mut c_void, ri: *mut c_void, out: *mut RootCompareShape);
    pub(super) fn f2r_compare_types(
        root: *mut c_void,
        r: *mut c_void,
        ip: *mut c_void,
        ri: *mut c_void,
        i: i32,
        out: *mut RootCompareTypes,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_compare_path(
        root: *mut c_void,
        ip: *mut c_void,
        ri: *mut c_void,
        count: i32,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_add_path(
        r: *mut c_void,
        path: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_cost_inputs(
        root: *mut c_void,
        path: *mut c_void,
        out: *mut RootCostInputs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_correlation(
        root: *mut c_void,
        path: *mut c_void,
        out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_column_clauses(
        root: *mut c_void,
        path: *mut c_void,
        col: i32,
        out: *mut RootColumnClauses,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_filter_clause(
        root: *mut c_void,
        ri: *mut c_void,
        fam: u32,
        out: *mut RootFilterClause,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_in_lists_cost(
        path: *mut c_void,
        items: *const *mut c_void,
        count: i32,
        out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_num_groups(
        root: *mut c_void,
        path: *mut c_void,
        items: *const *mut c_void,
        count: i32,
        out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_card_range(
        path: *mut c_void,
        irel: *mut c_void,
        out: *mut RootCardRange,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_array_values(
        constant: *mut c_void,
        values: *mut i64,
        capacity: i32,
        out: *mut RootArrayValues,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_point_clause(
        path: *mut c_void,
        pos: i32,
        out: *mut RootPointClause,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_pages_fetched(
        root: *mut c_void,
        path: *mut c_void,
        pages: f64,
        index_pages: f64,
    ) -> f64;
    pub(super) fn f2r_cost_visit();
    pub(super) fn f2r_register_track(
        xact: unsafe extern "C" fn(),
        subxact: unsafe extern "C" fn(u32),
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_note_tid(
        rel: *mut sift_abi::HostRel,
        tid: *const c_void,
        out: *mut RootNoteTid,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_take_tid(
        rel: *mut sift_abi::HostRel,
        tid: *const c_void,
        out: *mut RootTakeTid,
    );
    pub(super) fn f2r_begin_memo(
        rel: *mut sift_abi::HostRel,
        idx: *mut c_void,
        out: *mut RootBeginMemo,
    );
    pub(super) fn f2r_memo_valid(generation: u64) -> bool;
    pub(super) fn f2r_trigger(
        fcinfo: *mut sift_abi::HostCallInfo,
        out: *mut RootTrigger,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_track_target(
        cx: *mut c_void,
        idx: *mut c_void,
        heap: *mut sift_abi::HostRel,
        ia: *mut i16,
        ha: *mut i16,
        out: *mut RootTrackTarget,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_prepare_track(
        cx: *mut c_void,
        idx: *mut c_void,
        heap: *mut sift_abi::HostRel,
        out: *mut RootPrepareTrack,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_extract_key(
        td: *mut c_void,
        tid: *const c_void,
        idx: *mut c_void,
        cells: *mut c_void,
        key: *mut u8,
        info: *mut c_void,
        estate: *mut c_void,
        slot: *mut c_void,
        pred: *mut c_void,
        iatt: *const i16,
        hatt: *const i16,
        bounds: *mut CL0Bounds,
        direct: bool,
        is_new: bool,
        out: *mut RootExtractKey,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_free_track(
        slot: *mut c_void,
        estate: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_delete_recursive(old: *mut c_void, cx: *mut c_void);
    pub(super) fn f2r_open_track(
        oid: u32,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_mute_track(rel: *mut sift_abi::HostRel, entry: *mut c_void);
    pub(super) fn f2r_recursive_track(
        out: *mut RootRecursiveTrack,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_reset_track(
        entry: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_publish_track(
        entry: *mut c_void,
        state: *mut c_void,
        release: unsafe extern "C" fn(*mut c_void),
    );
    pub(super) fn f2r_live_target(
        oid: u32,
        out: *mut RootLiveTarget,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_copy_target(
        oid: u32,
        out: *mut RootCopyTarget,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_close_copy(rel: *mut sift_abi::HostRel, keep_lock: bool);
    pub(super) fn f2r_diff_context(
        cx: *mut c_void,
        idx: *mut c_void,
        live: bool,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_chain_tid(
        td: *mut c_void,
        roots: *mut c_void,
        out: *mut RootChainTid,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_stage_open(
        td: *mut c_void,
        ctx: *mut c_void,
        tid: *const c_void,
        oid: u32,
        out: *mut RootStageOpen,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_stage_close(rel: *mut sift_abi::HostRel, ctx: *mut c_void);
    pub(super) fn f2r_flush_delete(
        rel: *mut sift_abi::HostRel,
        stage: *mut c_void,
        tid: u64,
        out: *mut RootFlushDelete,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_stage_update(
        td: *mut c_void,
        idx: *mut c_void,
        stage: *mut c_void,
        range: *mut c_void,
        cx: *mut c_void,
        info: *mut c_void,
        estate: *mut c_void,
        slot: *mut c_void,
        pred: *mut c_void,
        tid: u64,
        queued: bool,
        direct: bool,
        kept: bool,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_reset_diff(slot: *mut c_void, cx: *mut c_void);
    pub(super) fn f2r_hear_info(
        rel: *mut sift_abi::HostRel,
        idx: *mut c_void,
        out: *mut RootHearInfo,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_origin_evidence(
        rel: *mut sift_abi::HostRel,
        idx: *mut c_void,
        check: bool,
        concurrent: bool,
        out: *mut RootOriginEvidence,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_hear_step(
        rel: *mut sift_abi::HostRel,
        idx: *mut c_void,
        out: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_install_hear(
        rel: *mut sift_abi::HostRel,
        idx: *mut c_void,
        concurrent: bool,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_hear_state(
        idx: *mut c_void,
        out: *mut RootHearState,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_remove_hear(idx: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn f2r_open_hear(
        idx: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_close_hear(rel: *mut sift_abi::HostRel);
    pub(super) fn f2r_seal_state(
        rel: *mut sift_abi::HostRel,
        out: *mut RootSealState,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_xid_bounds(
        heap: *mut sift_abi::HostRel,
        out: *mut RootXidBounds,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_snapshot_conflict(
        rel: *mut sift_abi::HostRel,
        xid: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_snapshot_info(snap: *mut c_void, out: *mut RootSnapshotInfo);
    pub(super) fn f2r_removable(
        heap: *mut sift_abi::HostRel,
        xmin: u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_enqueue_seal(rel: *mut sift_abi::HostRel, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(super) fn f2r_seal_eligibility(
        rel: *mut sift_abi::HostRel,
        heap: *mut sift_abi::HostRel,
        out: *mut RootSealEligibility,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_open_heap(
        rel: *mut sift_abi::HostRel,
        out: *mut RootOpenHeap,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2r_close_heap(rel: *mut sift_abi::HostRel);
    pub(super) fn f2r_readiness(
        rel: *mut sift_abi::HostRel,
        heap: *mut sift_abi::HostRel,
        snap: *mut c_void,
        flags: u32,
        xid: u32,
        out: *mut RootReadiness,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
