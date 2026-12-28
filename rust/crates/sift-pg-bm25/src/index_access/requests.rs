use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub(crate) trait Request: Default {
    unsafe fn call(&mut self, err: *mut SiftErrBuf) -> SiftStatus;
    unsafe fn invoke_infallible(mut self) -> Self {
        unsafe { self.call(core::ptr::null_mut()) };
        self
    }
    unsafe fn invoke(mut self) -> Result<Self, SiftError> {
        crate::guard::call_host(|err| unsafe { self.call(err) })?;
        Ok(self)
    }
    unsafe fn run(
        err: *mut SiftErrBuf,
        init: impl FnOnce(&mut Self),
        extract: impl FnOnce(&Self),
    ) -> SiftStatus {
        let mut request = Self::default();
        init(&mut request);
        let status = unsafe { request.call(err) };
        if status == SiftStatus::Ok {
            extract(&request);
        }
        status
    }
}
macro_rules! request {
    ($name:ident, $call:ident, $($field:ident : $ty:ty),+) => {
        #[derive(Default, Copy, Clone)]
        #[repr(C)]
        pub(crate) struct $name { $(pub $field: $ty),+ }
        unsafe extern "C" {
            fn $call(request: *mut $name, err: *mut SiftErrBuf) -> SiftStatus;
        }
        impl Request for $name {
            unsafe fn call(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
                unsafe { $call(self, err) }
            }
        }
    };
}
request!(CreateContext, bm25_pg_create_context, tracked: bool, parent: *mut sift_abi::HostMemCtx, name: *mut core::ffi::c_char, context: *mut sift_abi::HostMemCtx);
request!(ReportError, bm25_pg_report_error, code: i64, message: *mut core::ffi::c_char, detail: *mut core::ffi::c_char, hint: *mut core::ffi::c_char);
request!(Limit, bm25_pg_limit, kind: i64, value: u64);
request!(TestSetting, bm25_pg_test_setting, setting: i64);
request!(ResourceId, bm25_pg_resource_id, resource: i64);
request!(VisitPhase, bm25_pg_visit_phase, phase: i64);
request!(RelationName, bm25_pg_relation_name, relation: *mut sift_abi::HostRel, name: *mut core::ffi::c_char);
request!(IndexInfo, bm25_pg_index_info, relation: *mut sift_abi::HostRel, info: *mut sift_abi::PgIndexInfo);
request!(TextData, bm25_pg_text_data, length: i64, text: *mut u8, data: *mut u8);
request!(TextDatum, bm25_pg_text_datum, text: *mut u8, datum: u64);
request!(MakeText, bm25_pg_make_text, length: i64, data: *mut u8, text: *mut u8);
request!(BeginScan, bm25_pg_begin_scan, keys: i64, order_bys: i64, index: *mut sift_abi::HostRel, opaque: *mut c_void, scan: *mut u8);
request!(ScanOpaque, bm25_pg_scan_opaque, scan: *mut u8, opaque: *mut c_void);
request!(CopyKeys, bm25_pg_copy_keys, scan: *mut u8, keys: *mut u8);
request!(ScanInfo, bm25_pg_scan_info, count: i64, scan: *mut u8, index: *mut sift_abi::HostRel, heap: *mut sift_abi::HostRel, keys: *mut u8);
request!(ScanKey, bm25_pg_scan_key, position: i64, keys: *mut u8, key: *mut u8);
request!(SetTid, bm25_pg_set_tid, scan: *mut u8, block: u64, offset: u64);
request!(AddTuples, bm25_pg_add_tuples, recheck: bool, count: i64, bitmap: *mut u8, offsets: *mut u8, block: u64);
request!(CountScan, bm25_pg_count_scan, scan: *mut u8, index: *mut sift_abi::HostRel);
request!(IndexFlags, bm25_pg_index_flags, state: *mut u8, flags: u64, relid: u64);
request!(RegConfig, bm25_pg_reg_config, valid: bool, name: *mut core::ffi::c_char, oid: u64);
request!(ConfigMap, bm25_pg_config_map, token: i64, count: i64, config: u64, lookup_token: bool);
request!(Lexize, bm25_pg_lexize, token: i64, dictionary: i64, length: i64, count: i64, word: *mut c_void, lexemes: *mut c_void, result: *mut u8, config: u64);
request!(CacheAction, bm25_pg_cache_action, success: bool, action: i64, kind: i64, count: i64, context: *mut sift_abi::HostMemCtx, name: *mut core::ffi::c_char, callback: *mut u8, release: *mut c_void, reset: *mut c_void, value: u64);
request!(InitKeys, bm25_pg_init_keys, valid: bool, index: *mut sift_abi::HostRel, keys: *mut u8, analyzer: *mut c_void);
request!(KeyIndex, bm25_pg_key_index, keys: *mut u8, index: *mut sift_abi::HostRel);
request!(KeyOutput, bm25_pg_key_output, valid: bool, column: i64, keys: *mut u8, output: *mut u8);
request!(FormKeys, bm25_pg_form_keys, slot: *mut sift_abi::HostSlot, info: *mut sift_abi::PgIndexInfo, heap: *mut sift_abi::HostRel, estate: *mut c_void, values: *mut u64, nulls: *mut bool);
request!(HashKey, bm25_pg_hash_key, column: i64, keys: *mut u8, value: u64, hash: u64, seed: u64);
request!(ArrayInfo, bm25_pg_array_info, array: *mut u8, datum: u64, element: u64);
request!(IncludedColumns, bm25_pg_included_columns, keys: i64, count: i64, index: *mut sift_abi::HostRel, types: *mut u8, attributes: *mut u8);
request!(HeapColumns, bm25_pg_heap_columns, standard: bool, keys: i64, count: i64, index: *mut sift_abi::HostRel, heap: *mut sift_abi::HostRel, attributes: *mut u8, types: *mut u8);
request!(ReadAttributes, bm25_pg_read_attributes, rows: i64, columns: i64, heap: *mut sift_abi::HostRel, offsets: *mut u8, attributes: *mut u8, types: *mut u8, intlike: *mut c_void, values: *mut u64, status: *mut c_void, slot: *mut sift_abi::HostSlot, block: u64, use_table: bool);
request!(StagesRows, bm25_pg_stages_rows, enabled: bool, heap: *mut sift_abi::HostRel);
request!(LockConflicts, bm25_pg_lock_conflicts, wait: bool, conflict: bool, relation: u64);
request!(OpenText, bm25_pg_open_text, snapshot: bool, window: bool, index: *mut sift_abi::HostRel, heap: *mut sift_abi::HostRel, analyzer: *mut c_void, keys: *mut u8, state: *mut u8, context: *mut sift_abi::HostMemCtx, slot: *mut sift_abi::HostSlot, info: *mut sift_abi::PgIndexInfo);
request!(CloseText, bm25_pg_close_text, snapshot: bool, state: *mut u8, context: *mut sift_abi::HostMemCtx, slot: *mut sift_abi::HostSlot, estate: *mut c_void, heap: *mut sift_abi::HostRel);
request!(TextState, bm25_pg_text_state, state: *mut u8, heap: *mut sift_abi::HostRel, context: *mut sift_abi::HostMemCtx, keys: *mut u8, texts: *mut c_void, unique_keys: *mut c_void, has_keys: *mut c_void, order: *mut u8, value: u64);
request!(SetTextState, bm25_pg_set_text_state, state: *mut u8, info: *mut sift_abi::PgIndexInfo);
request!(FetchText, bm25_pg_fetch_text, found: bool, state: *mut u8, block: u64, offset: u64);
request!(TextKeys, bm25_pg_text_keys, state: *mut u8, values: *mut u64, nulls: *mut bool, context: *mut sift_abi::HostMemCtx, keys: *mut u8, analyzer: *mut c_void);
request!(FetchOrder, bm25_pg_fetch_order, state: *mut u8, block: u64, offset: u64, order: u64);
request!(StoreText, bm25_pg_store_text, unread: bool, has_key: bool, state: *mut u8, text: *mut u8, position: u64, key: u64, size: u64);
request!(InspectDatum, bm25_pg_inspect_datum, info: *mut sift_abi::PgIndexInfo, datum: u64);
request!(ToastSlice, bm25_pg_toast_slice, size: i64, offset: i64, length: i64, relation: *mut sift_abi::HostRel, buffer: *mut u8, output: *mut u8, value_id: u64);
request!(OutputKind, bm25_pg_output_kind, column: i64, kind: i64, keys: *mut u8);
request!(NumericText, bm25_pg_numeric_text, length: i64, data: *mut u8, text: *mut u8);
request!(ChunkSpace, bm25_pg_chunk_space, pointer: *mut c_void, size: u64);
request!(SortPut, bm25_pg_sort_put, sort: *mut u8, data: *mut u8, length: u64);
request!(SortGet, bm25_pg_sort_get, found: bool, cursor: bool, sort: *mut u8, data: *mut u8, length: u64);
request!(CheckHeap, bm25_pg_check_heap, heap: *mut sift_abi::HostRel);
request!(HeapTuples, bm25_pg_heap_tuples, tuples: f64, heap: *mut sift_abi::HostRel);
request!(BuildInfo, bm25_pg_build_info, concurrent: bool, workers: i64, info: *mut sift_abi::PgIndexInfo);
#[cfg(feature = "testing")]
request!(BuildProgress, bm25_pg_build_progress, phase: i64);
request!(BuildNotice, bm25_pg_build_notice, message: *mut core::ffi::c_char);
request!(KeySpace, bm25_pg_key_space, index: *mut sift_abi::HostRel, bytes: u64);
request!(DocumentSizes, bm25_pg_document_sizes, external: bool, count: i64, index: *mut sift_abi::HostRel, keys: *mut u8, values: *mut u64, nulls: *mut bool, sizes: *mut u8, columns: *mut u8, output: *mut u8);
request!(BuildOptions, bm25_pg_build_options, index: *mut sift_abi::HostRel, options: *mut u8);
request!(PublishDirectory, bm25_pg_publish_directory, count: i64, index: *mut sift_abi::HostRel, segments: *mut u8);
request!(BuildResult, bm25_pg_build_result, heap_tuples: f64, index_tuples: f64, result: *mut u8);
request!(RunHome, bm25_pg_run_home, worker: i64, context: *mut sift_abi::HostMemCtx, fileset: *mut u8, home: *mut c_void, shared: *mut u8, budget: u64);
request!(InitParallel, bm25_pg_init_parallel, concurrent: bool, leader_participates: bool, heap: *mut sift_abi::HostRel, index: *mut sift_abi::HostRel, leader: *mut u8, layout: *mut c_void, shared: *mut u8, scan: *mut u8, fileset: *mut u8, budget: u64);
request!(ParallelSize, bm25_pg_parallel_size, heap: *mut sift_abi::HostRel, leader: *mut u8, size: u64, offset: u64);
request!(PartitionSize, bm25_pg_partition_size, size: u64);
request!(ParallelScan, bm25_pg_parallel_scan, heap: *mut sift_abi::HostRel, scan: *mut u8);
request!(AdoptRuns, bm25_pg_adopt_runs, workers: i64, leader: *mut u8, home: *mut c_void, runs: *mut u8);
request!(SharedInfo, bm25_pg_shared_info, shared: *mut u8, leader: *mut u8, info: *mut sift_abi::PgIndexInfo);
request!(AddCounts, bm25_pg_add_counts, tuples: f64, indexed: f64, shared: *mut u8, count_worker: bool);
#[cfg(feature = "testing")]
request!(FinishParallel, bm25_pg_finish_parallel, leader: *mut u8);
request!(BeginWorker, bm25_pg_begin_worker, worker_id: i64, segment: *mut u8, toc: *mut c_void, worker: *mut u8, shared: *mut u8, part: *mut u8, heap: *mut sift_abi::HostRel, index: *mut sift_abi::HostRel, info: *mut sift_abi::PgIndexInfo);
request!(RangesInfo, bm25_pg_ranges_info, shared: *mut u8, info: *mut sift_abi::PgIndexInfo);
request!(WaitRanges, bm25_pg_wait_ranges, kind: i64, argument: i64, shared: *mut u8);
request!(RangeLock, bm25_pg_range_lock, action: i64, argument: i64, result: i64, shared: *mut u8);
request!(PublishRange, bm25_pg_publish_range, ready: bool, start: i64, end: i64, shared: *mut u8);
request!(RangeField, bm25_pg_range_field, flag: bool, action: i64, index: i64, field: i64, number: i64, shared: *mut u8, data: *mut u8, output: *mut u8, value: u64, size: u64);
request!(AttachQueue, bm25_pg_attach_queue, action: i64, worker: i64, shared: *mut u8, leader: *mut u8, queue: *mut u8, process: *mut sift_abi::handles::PgProc, segment: *mut sift_abi::handles::DsmSegment, handle: *mut sift_abi::handles::BackgroundWorkerHandle, size: u64);
request!(InitScan, bm25_pg_init_scan, flags: i64, count: i64, limit: i64, node: *mut sift_abi::PgNode, estate: *mut c_void, scan: *mut u8, context: *mut sift_abi::HostMemCtx, index: *mut sift_abi::HostRel, heap: *mut sift_abi::HostRel, slot: *mut sift_abi::HostSlot);
request!(InspectScan, bm25_pg_inspect_scan, flag: bool, scan: *mut u8, node: *mut sift_abi::PgNode, context: *mut sift_abi::HostMemCtx, temporary: *mut c_void, index: *mut sift_abi::HostRel, heap: *mut sift_abi::HostRel, slot: *mut sift_abi::HostSlot);
request!(Rescan, bm25_pg_rescan, scan: *mut u8, state: *mut u8);
request!(ExplainScan, bm25_pg_explain_scan, verbose: bool, analyze: bool, costs: bool, buffers: bool, kind: i64, count: i64, limit: i64, keys: i64, rows: i64, mode: i64, node: *mut sift_abi::PgNode, scan: *mut u8, state: *mut u8, explain: *mut c_void, info: *mut sift_abi::PgIndexInfo, value: u64);
request!(FillSlot, bm25_pg_fill_slot, score: f64, max_score: f64, scan: *mut u8, slot: *mut sift_abi::HostSlot);
request!(ScanExpression, bm25_pg_scan_expression, valid: bool, matched: bool, score: f64, max_score: f64, action: i64, scan: *mut u8, result: *mut u8);
request!(CountSlot, bm25_pg_count_slot, found: bool, index: i64, count: i64, scan: *mut u8, counts: *mut u8, slot: *mut sift_abi::HostSlot);
request!(CountTuples, bm25_pg_count_tuples, count: i64, scan: *mut u8);
request!(FetchEpq, bm25_pg_fetch_epq, found: bool, scan: *mut u8);
request!(ScanAction, bm25_pg_scan_action, is_null: bool, is_array: bool, action: i64, index: i64, count: i64, scan: *mut u8, state: *mut u8, data: *mut u8, result: *mut u8, value: u64, size: u64);
request!(SemiInfo, bm25_pg_semi_info, index: i64, column: i64, attribute: i64, scan: *mut u8, estate: *mut c_void, snapshot: *mut sift_abi::HostSnap, context: *mut sift_abi::HostMemCtx, quals: *mut sift_abi::PgList, key: *mut u8, relid: u64);
request!(SemiBegin, bm25_pg_semi_begin, column: i64, heap: *mut sift_abi::HostRel, quals: *mut sift_abi::PgList, estate: *mut c_void, snapshot: *mut sift_abi::HostSnap, scan: *mut u8, qual: *mut c_void, type_id: u64);
request!(SemiNext, bm25_pg_semi_next, found: bool, valid: bool, column: i64, index: i64, scan: *mut u8, slot: *mut sift_abi::HostSlot, context: *mut sift_abi::HostMemCtx, qual: *mut c_void, value: u64);
request!(SemiEnd, bm25_pg_semi_end, scan: *mut u8);
request!(AppendAttribute, bm25_pg_append_attribute, column: i64, kind: i64, scan: *mut u8, data: *mut u8);
request!(KeyAction, bm25_pg_key_action, flag: bool, score: f64, action: i64, index: i64, scan: *mut u8, slot: *mut sift_abi::HostSlot, key: *mut u8, data: *mut u8, output: *mut u8, context: *mut sift_abi::HostMemCtx, value: u64, size: u64);
request!(FallbackInit, bm25_pg_fallback_init, valid: bool, action: i64, count: i64, scan: *mut u8, heap_slot: *mut c_void, load_slot: *mut c_void, row_slot: *mut c_void, context: *mut sift_abi::HostMemCtx, node: *mut sift_abi::PgNode);
request!(BindClause, bm25_pg_bind_clause, valid: bool, flag: bool, k1: f64, b: f64, action: i64, index: i64, scan: *mut u8, clause: *mut c_void, data: *mut u8, value: u64, type_id: u64);
request!(FallbackScan, bm25_pg_fallback_scan, valid: bool, matched: bool, score: f64, max_score: f64, action: i64, count: i64, scan: *mut u8, slot: *mut sift_abi::HostSlot, context: *mut sift_abi::HostMemCtx, data: *mut u8, value: u64);
request!(PlanClauses, bm25_pg_plan_clauses, capacity: i64, count: i64, root: *mut sift_abi::HostPlannerInfo, relation: *mut sift_abi::HostRel, clauses: *mut c_void, security_levels: *mut c_void, pseudo: *mut c_void, reads_score: *mut c_void, security_level: u64);
request!(InspectClause, bm25_pg_inspect_clause, valid: bool, flag: bool, index: i64, kind: i64, relation: *mut sift_abi::HostRel, clauses: *mut c_void, document: *mut c_void, query: *mut core::ffi::c_char, expression: *mut sift_abi::PgNode, args: *mut u8, output: *mut u8, oid: u64);
request!(ScoreReferences, bm25_pg_score_references, count: i64, root: *mut sift_abi::HostPlannerInfo, relation: *mut sift_abi::HostRel, target: *mut sift_abi::PgNode, expressions: *mut c_void, refs: *mut c_void, output: *mut u8, node: *mut sift_abi::PgNode);
request!(MakeScan, bm25_pg_make_scan, root: *mut sift_abi::HostPlannerInfo, relation: *mut sift_abi::HostRel, target: *mut sift_abi::PgNode, clauses: *mut c_void, expressions: *mut c_void, scan: *mut u8, output: *mut u8);
request!(SetExpressions, bm25_pg_set_expressions, scan: *mut u8, keys: *mut u8, queries: *mut c_void, weights: *mut u8, filters: *mut c_void, scores: *mut u8);
request!(CostScan, bm25_pg_cost_scan, total_cost: f64, tuples: f64, rows: f64, operator_cost: f64, root: *mut sift_abi::HostPlannerInfo, relation: *mut sift_abi::HostRel, tuple_cost_bits: u64);
request!(PublishPath, bm25_pg_publish_path, startup: f64, total: f64, relation: *mut sift_abi::HostRel);
request!(ProbeBegin, bm25_pg_probe_begin, copy_slot: bool, heap: *mut sift_abi::HostRel, index: *mut sift_abi::HostRel, info: *mut sift_abi::PgIndexInfo, estate: *mut c_void, slot: *mut sift_abi::HostSlot, fetch: *mut c_void, keys: *mut u8);
request!(ProbeEnd, bm25_pg_probe_end, fetch: *mut c_void);
request!(ProbeFetch, bm25_pg_probe_fetch, heap: *mut sift_abi::HostRel, fetch: *mut c_void);
request!(ProbeClear, bm25_pg_probe_clear, slot: *mut sift_abi::HostSlot, fetch: *mut c_void);
request!(ProbeRow, bm25_pg_probe_row, found: bool, count: i64, heap: *mut sift_abi::HostRel, index: *mut sift_abi::HostRel, info: *mut sift_abi::PgIndexInfo, estate: *mut c_void, slot: *mut sift_abi::HostSlot, fetch: *mut c_void, keys: *mut u8, output: *mut u8, block: u64, offset: u64, xid: u64, token: u64, check_existing: bool);
request!(UniqueError, bm25_pg_unique_error, building: bool, heap: *mut sift_abi::HostRel, index: *mut sift_abi::HostRel, detail: *mut core::ffi::c_char);
request!(Directory, bm25_pg_directory, index: *mut sift_abi::HostRel, meta: *mut u8, directory: *mut c_void, flags: u64);
request!(ColumnInfo, bm25_pg_column_info, column: i64, index: *mut sift_abi::HostRel, name: *mut core::ffi::c_char, type_id: u64);
request!(FacetStat, bm25_pg_facet_stat, kind: i64, count: u64);
request!(RlsOpen, bm25_pg_rls_open, heap: *mut sift_abi::HostRel, snapshot: *mut sift_abi::HostSnap, context: *mut sift_abi::HostMemCtx, state: *mut u8);
request!(RlsVersion, bm25_pg_rls_version, state: *mut u8, block: u64, offset: u64, version: u64);
request!(RlsQuery, bm25_pg_rls_query, action: i64, state: *mut u8, query: *mut core::ffi::c_char, count: u64);
request!(RlsClose, bm25_pg_rls_close, state: *mut u8, visibility: *mut u8, slot: *mut sift_abi::HostSlot, query: *mut core::ffi::c_char);
request!(FacetRecheck, bm25_pg_facet_recheck, action: i64, count: i64, heap: *mut sift_abi::HostRel, index: *mut sift_abi::HostRel, context: *mut sift_abi::HostMemCtx, recheck: *mut u8, visibility: *mut u8, slot: *mut sift_abi::HostSlot, query: *mut core::ffi::c_char, state: *mut u8, value: u64);
request!(FacetSort, bm25_pg_facet_sort, valid: bool, action: i64, column: i64, count: i64, kind: i64, descriptor: *mut sift_abi::PgTupleDesc, ops: *mut u8, slot: *mut sift_abi::HostSlot, sort: *mut u8, data: *mut u8, value: u64, size: u64, oid: u64);
request!(FindStore, bm25_pg_find_store, found: bool, leaf: i64, column: i64, heap: *mut sift_abi::HostRel, index: *mut sift_abi::HostRel, store: *mut u8, ops: *mut u8, context: *mut sift_abi::HostMemCtx, relation: *mut sift_abi::HostRel, data: *mut u8);
request!(FetchTag, bm25_pg_fetch_tag, found: bool, column: i64, recheck: *mut u8, tag: *mut c_void, tid: u64);
request!(FunctionArgs, bm25_pg_function_args, call: *mut c_void, args: *mut u8);
request!(FunctionExtra, bm25_pg_function_extra, call: *mut c_void, extra: *mut u8);
request!(KeyEqual, bm25_pg_key_equal, equal: bool, type_id: u64, collation: u64, left: u64, right: u64);
request!(QuietCheck, bm25_pg_quiet_check, valid: bool, flag: bool, kind: i64, count: i64, args: *mut u8, query: *mut core::ffi::c_char, result: *mut u8, function: u64, oid: u64, value: u64);
request!(Conjunction, bm25_pg_conjunction, kind: i64, count: i64, node: *mut sift_abi::PgNode, args: *mut u8, oid: u64);
request!(ListOid, bm25_pg_list_oid, index: i64, list: *mut sift_abi::PgList, oid: u64);
request!(Selectivity, bm25_pg_selectivity, tuples: f64, capacity: i64, count: i64, root: *mut sift_abi::HostPlannerInfo, relation: *mut sift_abi::HostRel, indexes: *mut c_void, output: *mut u8);
request!(Restriction, bm25_pg_restriction, valid: bool, relid: i64, root: *mut sift_abi::HostPlannerInfo, args: *mut u8, rel: *mut c_void, expr: *mut sift_abi::PgNode, query: *mut core::ffi::c_char, vardata: *mut c_void);
request!(ReleaseStats, bm25_pg_release_stats, stats: *mut u8);
request!(InspectSupport, bm25_pg_inspect_support, request: *mut c_void, info: *mut sift_abi::PgIndexInfo);
request!(KeyedRelation, bm25_pg_keyed_relation, valid: bool, relid: i64, root: *mut sift_abi::HostPlannerInfo, expression: *mut sift_abi::PgNode, oid: u64, type_id: u64);
request!(Simplify, bm25_pg_simplify, request: *mut c_void, args: *mut u8, function: u64, collation: u64);
request!(IndexCondition, bm25_pg_index_condition, request: *mut c_void, args: *mut u8, query: *mut core::ffi::c_char, operator: u64, collation: u64);
request!(SupportStats, bm25_pg_support_stats, request: *mut c_void, rel: *mut c_void, expr: *mut sift_abi::PgNode, query: *mut core::ffi::c_char, vardata: *mut c_void);
request!(SetSelectivity, bm25_pg_set_selectivity, selectivity: f64, request: *mut c_void);
request!(BuildInfoRows, bm25_pg_build_info_rows, call: *mut c_void, store: *mut u8, descriptor: *mut sift_abi::PgTupleDesc, context: *mut sift_abi::HostMemCtx, values: *mut u64, nulls: *mut bool, data: *mut u8, result: *mut u8);
request!(ListIndexes, bm25_pg_list_indexes, capacity: i64, count: i64, relation: *mut sift_abi::HostRel, indexes: *mut c_void);
request!(IndexKeys, bm25_pg_index_keys, index: *mut sift_abi::HostRel, keys: *mut u8, descriptor: *mut sift_abi::PgTupleDesc);
