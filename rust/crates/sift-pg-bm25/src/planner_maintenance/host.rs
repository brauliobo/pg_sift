use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

macro_rules! record {
    ($name:ident, $($field:ident: $ty:ty),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Default)]
        #[repr(C)]
        pub(crate) struct $name { $(pub $field: $ty),+ }
    };
}

macro_rules! leaf {
    ($func:ident($($arg:ident: $ty:ty),*) -> $ret:ty) => {
        pub(crate) fn $func($($arg: $ty),*) -> $ret {
            unsafe extern "C" {
                #[link_name = concat!("bm25_pg_", stringify!($func))]
                fn $func($($arg: $ty),*) -> $ret;
            }
            unsafe { $func($($arg),*) }
        }
    };
}

macro_rules! guarded {
    ($func:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?) => {
        pub(crate) fn $func($($arg: $ty),*) -> Result<guarded!(@type $($ret)?), SiftError> {
            unsafe extern "C" {
                #[link_name = concat!("bm25_pg_", stringify!($func))]
                fn $func($($arg: $ty,)* $(out: *mut $ret,)? err: *mut SiftErrBuf) -> SiftStatus;
            }
            $(let mut out = <$ret>::default();)?
            host_status!($func, $($arg,)* $(&raw mut out as *mut $ret,)?)?;
            Ok(guarded!(@out $(out $ret)?))
        }
    };
    (@type) => { () };
    (@type $ret:ty) => { $ret };
    (@out) => { () };
    (@out $v:ident $ret:ty) => { $v };
}

macro_rules! checked {
    ($func:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?) => {
        pub(crate) fn $func($($arg: $ty),*) -> guarded!(@type $($ret)?) {
            unsafe extern "C" {
                #[link_name = concat!("bm25_pg_", stringify!($func))]
                fn $func($($arg: $ty,)* $(out: *mut $ret,)? err: *mut SiftErrBuf) -> SiftStatus;
            }
            $(let mut out = <$ret>::default();)?
            unsafe {
                crate::query_api::checked_call(|eb| $func($($arg,)* $(&raw mut out as *mut $ret,)? eb))
            };
            guarded!(@out $(out $ret)?)
        }
    };
}

record!(NodeInfo, child: *mut c_void, detail: *mut c_void, extra: *mut c_void, lists: *mut c_void, right: *mut c_void, tag: i64, kind: i64, number: i64, level: i64, oid: u64, value: u64, collation: u64, is_null: bool, float_cast: bool, row_test: bool, use_or: bool, simple_agg: bool, junk: bool, parallel_safe: bool, constant_qual: bool, parallel_aware: bool, count_all: bool, count_any: bool, rows: f64, startup: f64, total: f64);
leaf!(node_info(node:*mut c_void) -> NodeInfo);
record!(JoinWbuf, base: *mut c_void, stride: u64);
guarded!(join_wbuf() -> JoinWbuf);
record!(ReadLane, data: *mut c_void, buffer: i64, page_type: u64, generation: u64, used: u64, valid: bool);
guarded!(read_lane(index: *mut sift_abi::HostRel, block: u64, mode: i64) -> ReadLane);
record!(ReadHeader, data: *mut c_void, buffer: i64, page_type: u64, pages: u64, used: u64, valid: bool);
guarded!(read_header(index: *mut sift_abi::HostRel, block: u64, generation: u64) -> ReadHeader);
guarded!(write_summary(index: *mut sift_abi::HostRel, summary: *mut c_void, buffer: i64, extend: bool));
guarded!(lane_iter(context: *mut c_void, index: *mut sift_abi::HostRel, entry: *mut c_void, reader: *mut c_void) -> *mut c_void);
record!(LaneNext, data: *mut c_void, used: u64, valid: bool, skipped: bool, more: bool);
guarded!(lane_next(iter: *mut c_void, page: *mut c_void, size: u64) -> LaneNext);
guarded!(lane_delete(index: *mut sift_abi::HostRel, entry: *mut c_void, reader: *mut c_void, state: *mut c_void, callback: *mut c_void, arg: *mut c_void, stats: *mut c_void, size: u64) -> i64);
leaf!(bool_arg(fcinfo: *mut sift_abi::HostCallInfo) -> bool);
guarded!(filter_page(filter: *mut c_void, arg: *mut c_void, data: *mut c_void, count: i64) -> bool);
record!(WbufOptions, options: *mut c_void, narrow: bool, positions: bool, fields: bool);
leaf!(wbuf_options(index: *mut sift_abi::HostRel) -> WbufOptions);
record!(WbufLimit, limit: u64, unique: bool);
leaf!(wbuf_limit(index: *mut sift_abi::HostRel) -> WbufLimit);
guarded!(wbuf_cache(index: *mut sift_abi::HostRel, size: u64) -> *mut c_void);
record!(BufferPage, page: *mut c_void, data: *mut c_void, used: u64);
leaf!(buffer_page(buffer: i64) -> BufferPage);
leaf!(set_used(page: *mut c_void, used: u64) -> ());
record!(EditPage, edit: *mut c_void, page: *mut c_void, data: *mut c_void, used: u64);
guarded!(edit_page(format: u64, buffer: i64) -> EditPage);
record!(PageView, data: *mut c_void, used: u64);
leaf!(page_view(page: *mut c_void) -> PageView);
record!(InsertInfo, cache: *mut c_void, context: *mut c_void, amcache: *mut c_void, index_context: *mut c_void, relid: u64, unique: bool, positions: bool, narrow: bool, speculating: bool);
leaf!(insert_info(index: *mut sift_abi::HostRel, info: *mut c_void) -> InsertInfo);
leaf!(set_insert_cache(info: *mut c_void, cache: *mut c_void) -> ());
leaf!(set_index_cache(index: *mut sift_abi::HostRel, cache: *mut c_void) -> ());
checked!(heap_committed(relation: *mut sift_abi::HostRel, tid: *mut c_void) -> bool);
checked!(alloc_doc_keys(context: *mut c_void) -> *mut c_void);
leaf!(insert_cache(info: *mut c_void) -> *mut c_void);
leaf!(decoded(index: *mut sift_abi::HostRel, snap: *mut c_void, generation: u64) -> u64);
record!(NoteDecoded, now: i64, naptime: i64, oid: u64, enabled: bool);
guarded!(note_decoded(index: *mut sift_abi::HostRel, generation: u64, docs: u64) -> NoteDecoded);
record!(WorkerConnect, start: i64, relid: u64, stay: bool);
guarded!(worker_connect(arg: u64, kind: i64) -> WorkerConnect);
checked!(worker_tracker(context: *mut c_void, budget: u64) -> *mut c_void);
checked!(record_failure(index: *mut sift_abi::HostRel, error: *mut c_void));
guarded!(warn_index(index: *mut sift_abi::HostRel, error: *mut c_void));
checked!(warn_failure(kind: *mut c_void, name: *mut c_void, index: *mut sift_abi::HostRel, error: *mut c_void, damaged: bool));
checked!(run_subxact(index: *mut sift_abi::HostRel, writer: *mut c_void, callback: *mut c_void, arg: *mut c_void) -> *mut c_void);
record!(WorkerLimits, workers: i64, restricted: bool);
leaf!(worker_limits() -> WorkerLimits);
leaf!(range_bytes() -> i64);
#[cfg(feature = "testing")]
checked!(watch_memory(context: *mut c_void));
checked!(inner_tracker(context: *mut c_void, budget: u64) -> *mut c_void);
record!(WorkerBegin, shared: *mut c_void, index: *mut sift_abi::HostRel);
checked!(worker_begin(worker: *mut c_void, toc: *mut c_void, segment: *mut c_void) -> WorkerBegin);
leaf!(shared_size() -> u64);
checked!(init_shared(leader: *mut c_void, index: *mut sift_abi::HostRel, writer: *mut c_void, entries: *mut c_void, cuts: *mut c_void, nsegs: i64, ncuts: i64, workers: i64) -> *mut c_void);
guarded!(claim_segment(index: *mut sift_abi::HostRel, generation: u64, wait: bool) -> bool);
guarded!(release_segment(index: *mut sift_abi::HostRel, generation: u64));
record!(PromoteTracker, tracker: *mut c_void, temp_limit: i64, positions: bool);
checked!(promote_tracker(context: *mut c_void, budget: u64) -> PromoteTracker);
record!(MergeLimits, temp_limit: i64, max_bytes: u64, wide: bool);
guarded!(merge_limits(index: *mut sift_abi::HostRel) -> MergeLimits);
record!(MergeOptions, fanin: i64, rewrite_pct: i64, vacuum_segments: i64, input_limit: i64, buffer_limit: u64, budget: u64);
leaf!(merge_options(index: *mut sift_abi::HostRel, goal: i64) -> MergeOptions);
leaf!(merge_bound(fanin: i64, readers: i64) -> i64);
leaf!(advance_version(snap: *mut c_void) -> ());
leaf!(visit_merge_phase(claim: bool) -> ());
record!(MergeTracker, tracker: *mut c_void, inputs: *mut c_void, k1: f64, b: f64);
checked!(merge_tracker(index: *mut sift_abi::HostRel, context: *mut c_void, budget: u64) -> MergeTracker);
#[cfg(feature = "testing")]
record!(IoUsage, hits: i64, reads: i64, dirtied: i64, written: i64, temp_reads: i64, allocated: i64, temp_writes: u64, wal: u64);
#[cfg(feature = "testing")]
leaf!(io_usage(context: *mut c_void) -> IoUsage);
record!(QueueLimits, entries: i64, irreducible: i64);
leaf!(queue_limits(index: *mut sift_abi::HostRel, queue: *mut c_void) -> QueueLimits);
checked!(warn_exhausted(index: *mut sift_abi::HostRel, bytes: u64, count: i64, total: i64));
record!(OpenClaim, index: *mut sift_abi::HostRel, generation: u64);
guarded!(open_claim(call_info: *mut sift_abi::HostCallInfo) -> OpenClaim);
leaf!(list_len(list: *mut c_void) -> usize);
leaf!(list_nth(list: *mut c_void, pos: usize) -> *mut c_void);
leaf!(list_nth_int(list: *mut c_void, pos: usize) -> i32);
leaf!(list_nth_oid(list: *mut c_void, pos: usize) -> u32);
leaf!(list_set_nth(list: *mut c_void, pos: usize, value: *mut c_void) -> ());
leaf!(list_set_nth_int(list: *mut c_void, pos: usize, value: i32) -> ());
guarded!(make_set(data: *mut c_void, count: i64) -> *mut c_void);
record!(Catalog, am: u32, match_op: u32, match_func: u32, match_idx_func: u32, score_func: u32, max_score_func: u32);
guarded!(catalog() -> Catalog);
record!(Settings, filter_pushdown: i32, work_mem: i32, max_parallel_workers_per_gather: i32, cpu_operator_cost: f64, cpu_tuple_cost: f64, random_page_cost: f64, seq_page_cost: f64, parallel_setup_cost: f64, enable_scan: bool, parallel_scan: bool, rls_scores: bool, enable_bitmapscan: bool);
leaf!(settings() -> Settings);
guarded!(semi_bad(node: *mut c_void) -> bool);
record!(RelInfo, restricts: *mut c_void, indexes: *mut c_void, joins: *mut c_void, eclasses: *mut c_void, parents: *mut c_void, lateral: *mut c_void, relids: *mut c_void, kind: i64, relid: u64);
leaf!(rel_info(rel: *mut sift_abi::HostRelOptInfo) -> RelInfo);
record!(RelStats, parent: *mut c_void, kind: i64, workers: i64, pages: u64, tuples: f64, visible: f64, rows: f64, parallel: bool);
leaf!(rel_stats(rel: *mut sift_abi::HostRelOptInfo) -> RelStats);
record!(RelPaths, paths: *mut c_void, partial: *mut c_void);
leaf!(rel_paths(rel: *mut sift_abi::HostRelOptInfo) -> RelPaths);
record!(RootInfo, baserels: *mut c_void, joins: *mut c_void, classes: *mut c_void, targets: *mut c_void, having: *mut c_void, pathkeys: *mut c_void, security: u64, limit: f64, fraction: f64);
leaf!(root_info(root: *mut sift_abi::HostPlannerInfo) -> RootInfo);
record!(IdxInfo, keys: *mut c_void, expressions: *mut c_void, rel: *mut sift_abi::HostRelOptInfo, predicate: *mut c_void, nkeys: i64, columns: i64, height: i64, oid: u64, relid: u64, am: u64, pages: u64, tablespace: u64, tuples: f64, hypothetical: bool, bitmap: bool, pred_ok: bool);
leaf!(idx_info(index: *mut sift_abi::HostIndexOptInfo) -> IdxInfo);
record!(RangeInfo, rel: *mut sift_abi::HostRelOptInfo, restricts: *mut c_void, kind: i64, rtekind: i64, relkind: i64, max_set: i64, oid: u64, pages: u64, tuples: f64, rows: f64, inherit: bool);
leaf!(range_info(root: *mut sift_abi::HostPlannerInfo, rti: u64) -> RangeInfo);
record!(JoinInfo, min_left: *mut c_void, left: *mut c_void, min_right: *mut c_void, right: *mut c_void, kind: i64);
leaf!(join_info(join: *mut c_void) -> JoinInfo);
record!(ClassInfo, members: *mut c_void, families: *mut c_void, has_const: bool, broken: bool);
leaf!(class_info(class: *mut c_void) -> ClassInfo);
record!(MemberInfo, expr: *mut c_void, datatype: u64, child: bool);
leaf!(member_info(member: *mut c_void) -> MemberInfo);
record!(IndexClauseInfo, quals: *mut c_void, column: i64);
leaf!(index_clause_info(clause: *mut c_void) -> IndexClauseInfo);
record!(IndexKey, key: i64, relid: u64, oid: u64, family: u64);
leaf!(index_key(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo, index: *mut sift_abi::HostIndexOptInfo) -> IndexKey);
record!(QualInfo, array: *mut c_void, operator: u64, family: u64, collation: u64, datatype: u64, value: u64, valid: bool, scalar_array: bool);
checked!(qual_info(index: *mut sift_abi::HostIndexOptInfo, qual: *mut c_void) -> QualInfo);
checked!(compare_values(func: *mut c_void, collation: u64, lhs: u64, rhs: u64) -> i64);
record!(Correlation, cache: i64, value: f64);
checked!(correlation(tuple: *mut c_void) -> Correlation);
guarded!(index_paths(root: *mut sift_abi::HostPlannerInfo, relation: *mut sift_abi::HostRelOptInfo, indexes: *mut c_void) -> *mut c_void);
record!(IndexCost, total: f64, pages: f64);
guarded!(index_cost(root: *mut sift_abi::HostPlannerInfo, path: *mut c_void) -> IndexCost);
guarded!(depend_on(root: *mut sift_abi::HostPlannerInfo, oid: u64));
leaf!(or_args(node: *mut c_void) -> *mut c_void);
guarded!(score_refs(node: *mut c_void, found: *mut c_void, relid: u64) -> *mut c_void);
guarded!(path_members(key: *mut c_void, rel: *mut sift_abi::HostRelOptInfo) -> *mut c_void);
leaf!(descending(key: *mut c_void) -> bool);
record!(QueryLimit, count: *mut c_void, offset: *mut c_void, simple: bool);
leaf!(query_limit(root: *mut sift_abi::HostPlannerInfo) -> QueryLimit);
record!(SortKey, operator: u64, family: u64, collation: u64, nulls_first: bool);
guarded!(sort_key(key: *mut c_void, datatype: u64) -> SortKey);
guarded!(add_param(stmt: *mut c_void, datatype: u64) -> i64);
leaf!(limit_hint() -> i64);
guarded!(array_expr(elements: *mut c_void, collation: u64) -> *mut c_void);
record!(ClauseCost, per_tuple: f64, tuples: f64, rows: f64, selectivity: f64);
guarded!(clause_cost(root: *mut sift_abi::HostPlannerInfo, relation: *mut c_void, clauses: *mut c_void) -> ClauseCost);
leaf!(any_rows() -> i64);
guarded!(custom_path(rel: *mut sift_abi::HostRelOptInfo, private_data: *mut c_void, flags: u64, count: bool) -> *mut c_void);
leaf!(set_path_cost(path: *mut c_void, keys: *mut c_void, children: *mut c_void, workers: i64, rows: f64, startup: f64, total: f64, safe: bool, aware: bool) -> ());
leaf!(set_private_cost(path: *mut c_void, private_data: *mut c_void, workers: i64, rows: f64, startup: f64, total: f64, safe: bool, aware: bool) -> ());
leaf!(relation_oid(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo) -> u64);
guarded!(attach_child(path: *mut c_void, child: *mut c_void, first: *mut c_void, second: *mut c_void, startup: f64, total: f64));
record!(GenericCost, startup: f64, total: f64, selectivity: f64, pages: f64);
checked!(generic_cost(root: *mut sift_abi::HostPlannerInfo, path: *mut c_void, loops: f64) -> GenericCost);
record!(TableStats, pages: u64, oid: u64, tablespace: u64, index_pages: u64, rows: f64, tuples: f64, total_pages: f64);
leaf!(table_stats(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo, index: *mut sift_abi::HostIndexOptInfo) -> TableStats);
checked!(add_agg(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo, path: *mut c_void, target: *mut c_void, estimate: f64));
guarded!(custom_scan(root: *mut sift_abi::HostPlannerInfo, targets: *mut c_void, scan_targets: *mut c_void, private_data: *mut c_void, exprs: *mut c_void, plans: *mut c_void, rti: u64, oid: u64, flags: u64, count: bool) -> *mut c_void);
record!(RelTarget, exprs: *mut c_void, relid: u64);
leaf!(rel_target(rel: *mut sift_abi::HostRelOptInfo) -> RelTarget);
guarded!(replace_paths(relation: *mut sift_abi::HostRelOptInfo, best: *mut c_void, keyed: *mut c_void, partial: *mut c_void));
leaf!(set_paths(rel: *mut sift_abi::HostRelOptInfo, paths: *mut c_void) -> ());
guarded!(move_bitmap_qual(scan: *mut c_void, qual: *mut c_void));
leaf!(modify_targets(plan: *mut c_void) -> *mut c_void);
guarded!(mutate_returning(plan: *mut c_void, expr: *mut c_void) -> *mut c_void);
leaf!(set_returning(plan: *mut c_void, lists: *mut c_void) -> ());
record!(Statement, tree: *mut c_void, subplans: *mut c_void, installed: bool);
guarded!(statement(stmt: *mut c_void) -> Statement);
record!(Children, left: *mut c_void, right: *mut c_void);
leaf!(children(plan: *mut c_void) -> Children);
record!(JoinPaths, relids: *mut c_void, outer_lateral: *mut c_void, inner_lateral: *mut c_void, outer_path: *mut c_void, inner_path: *mut c_void, kind: i64);
leaf!(join_paths(join: *mut c_void, outer: *mut c_void, inner: *mut c_void) -> JoinPaths);
record!(RelQuery, returning: *mut c_void, relids: *mut c_void, rtekind: i64, relkind: i64, kind: i64, command: i64, sample: u64, oid: u64, lateral: u64, inherit: bool, dummy: bool, has_returning: bool, rowmarks: bool);
leaf!(rel_query(root: *mut sift_abi::HostPlannerInfo, relation: *mut sift_abi::HostRelOptInfo, entry: *mut c_void) -> RelQuery);
record!(RootRels, context: *mut c_void, baserels: *mut c_void, size: i64);
leaf!(root_rels(root: *mut sift_abi::HostPlannerInfo) -> RootRels);
record!(SimpleRel, rel: *mut sift_abi::HostRelOptInfo, paths: *mut c_void, cheapest: *mut c_void, kind: i64);
leaf!(simple_rel(root: *mut sift_abi::HostPlannerInfo, pos: i64) -> SimpleRel);
checked!(semi_paths(root: *mut sift_abi::HostPlannerInfo, join: *mut c_void, outer: *mut c_void, inner: *mut c_void, extra: *mut c_void, kind: i64));
record!(AggQuery, group: *mut c_void, targets: *mut c_void, exprs: *mut c_void, relids: *mut c_void, oid: u64, eligible: bool);
leaf!(agg_query(root: *mut sift_abi::HostPlannerInfo, input: *mut c_void, output: *mut c_void) -> AggQuery);
record!(Inherited, kind: i64, inherit: bool);
leaf!(inherited(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo) -> Inherited);
record!(QueryInfo, rtable: *mut c_void, ctes: *mut c_void, actions: *mut c_void, targets: *mut c_void, returning: *mut c_void, command: i64, rowmarks: bool);
leaf!(query_info(query: *mut c_void) -> QueryInfo);
record!(ScoreSubquery, found: bool, query: *mut c_void);
checked!(score_subquery(entry: *mut c_void) -> ScoreSubquery);
leaf!(set_offset(query: *mut c_void, offset: *mut c_void) -> ());
guarded!(materialize_score(cte: *mut c_void));
guarded!(find_scores(node: *mut c_void) -> *mut c_void);
leaf!(set_targets(query: *mut c_void, targets: *mut c_void) -> ());
leaf!(cte_query(cte: *mut c_void) -> *mut c_void);
record!(InspectTarget, target: *mut c_void, exprs: *mut c_void, shared: bool);
checked!(inspect_target(path: *mut c_void, copy: bool) -> InspectTarget);
record!(VerifyArgs, result: u64, oid: u64, columnar: bool, heap: bool);
guarded!(verify_args(call_info: *mut sift_abi::HostCallInfo) -> VerifyArgs);
record!(Corpus, docs: u64, length: u64);
leaf!(corpus(snap: *mut c_void) -> Corpus);
leaf!(first_arg(fcinfo: *mut sift_abi::HostCallInfo) -> u64);
record!(Metadata, minor: u64, high_water: u64, docs: u64, length: u64);
leaf!(metadata(snap: *mut c_void) -> Metadata);
checked!(verify(check: *mut c_void, index: *mut sift_abi::HostRel, context: *mut c_void, heap: bool));
checked!(heap_check(index: *mut sift_abi::HostRel, heap: *mut sift_abi::HostRel, info: *mut c_void, snapshot: *mut c_void, row_context: *mut c_void, state: *mut c_void, context: *mut c_void));
checked!(check_options(index: *mut sift_abi::HostRel, snapshot: *mut c_void, config: *mut c_void, layout: u64));
record!(WorkerHistory, code: i64, timestamp: i64, retry: i64, failures: u64, message: *mut c_void);
leaf!(worker_history(snapshot: *mut c_void, success: bool) -> WorkerHistory);
#[cfg(feature = "testing")]
guarded!(test_index(call_info: *mut sift_abi::HostCallInfo, exclusive: bool) -> *mut sift_abi::HostRel);
#[cfg(feature = "testing")]
record!(BlobArg, data: *mut c_void, len: u64);
#[cfg(feature = "testing")]
guarded!(blob_arg(call_info: *mut sift_abi::HostCallInfo) -> BlobArg);
#[cfg(feature = "testing")]
record!(TextArg, data: *mut c_void, len: u64);
#[cfg(feature = "testing")]
guarded!(text_arg(call_info: *mut sift_abi::HostCallInfo) -> TextArg);
#[cfg(feature = "testing")]
record!(PositionArgs, count: i64, value: u64);
#[cfg(feature = "testing")]
leaf!(position_args(call_info: *mut sift_abi::HostCallInfo) -> PositionArgs);
#[cfg(feature = "testing")]
guarded!(bytea(data: *mut c_void, len: u64) -> u64);
#[cfg(feature = "testing")]
record!(WalkArgs, data: *mut c_void, a: i64, b: i64, c: i64, d: i64, len: u64);
#[cfg(feature = "testing")]
checked!(walk_args(call_info: *mut sift_abi::HostCallInfo) -> WalkArgs);
#[cfg(feature = "testing")]
record!(BridgeArgs, query: *mut c_void, array: *mut c_void, limit: i64, oid: u64, len: u64, flags: u64);
#[cfg(feature = "testing")]
checked!(bridge_args(call_info: *mut sift_abi::HostCallInfo) -> BridgeArgs);
#[cfg(feature = "testing")]
leaf!(read_stats(output: *mut c_void, reset: bool) -> ());
#[cfg(feature = "testing")]
leaf!(build_peak(shared: *mut c_void, bytes: u64, peak: u64, part: i64) -> ());
#[cfg(feature = "testing")]
record!(TestMerge, fail: i64, participant: bool);
#[cfg(feature = "testing")]
leaf!(test_merge() -> TestMerge);
#[cfg(feature = "testing")]
leaf!(watch_merge(context: *mut c_void) -> ());
#[cfg(feature = "testing")]
guarded!(cancel_merge());
leaf!(analyzer(doc: *mut c_void) -> *mut c_void);
record!(SortStats, space: u64, k1: f64, b: f64, quick: bool);
leaf!(sort_stats(index: *mut sift_abi::HostRel, sort: *mut c_void) -> SortStats);
