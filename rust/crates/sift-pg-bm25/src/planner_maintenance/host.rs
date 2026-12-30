use core::ffi::{c_int, c_void};
use sift_abi::{
    HostCallInfo, HostIndexOptInfo, HostMemCtx, HostMemTracker, HostPlannerInfo, HostRel,
    HostRelOptInfo, HostSnap, HostWriteTarget, PgBitmapset, PgErrorData, PgList, PgNode,
    SiftErrBuf, SiftStatus,
};
use sift_host::SiftError;
use sift_pg_base::{pg, sys};
macro_rules! record {
    ($name:ident, $($field:ident: $ty:ty),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Default)]
        #[repr(C)]
        pub(crate) struct $name { $(pub $field: $ty),+ }
    };
}
macro_rules! leaf {
    ($func:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty) => {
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
    ($func:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?) => {
        pub(crate) fn $func($($arg: $ty),*) -> Result<guarded!(@type $($ret)?), SiftError> {
            unsafe extern "C" {
                #[link_name = concat!("bm25_pg_", stringify!($func))]
                fn $func($($arg: $ty,)* $(out: *mut $ret,)? err: *mut SiftErrBuf) -> SiftStatus;
            }
            $(let mut out = <$ret>::default();)?
            unsafe { host_status!($func, $($arg,)* $(&raw mut out as *mut $ret,)?) }?;
            Ok(guarded!(@out $(out $ret)?))
        }
    };
    (@type) => { () };
    (@type $ret:ty) => { $ret };
    (@out) => { () };
    (@out $v:ident $ret:ty) => { $v };
}
macro_rules! checked {
    ($func:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?) => {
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
record!(NodeInfo, child: *mut PgNode, detail: *mut c_void, extra: *mut PgList, lists: *mut PgList, right: *mut c_void, tag: i64, kind: i64, number: i64, level: i64, oid: u64, value: u64, collation: u64, is_null: bool, float_cast: bool, row_test: bool, use_or: bool, simple_agg: bool, junk: bool, parallel_safe: bool, constant_qual: bool, parallel_aware: bool, count_all: bool, count_any: bool, rows: f64, startup: f64, total: f64);
leaf!(node_info(node: *mut PgNode) -> NodeInfo);
record!(JoinWbuf, base: *mut c_void, stride: u64);
guarded!(join_wbuf() -> JoinWbuf);
record!(ReadLane, data: *mut c_void, buffer: i64, page_type: u64, generation: u64, used: u64, valid: bool);
guarded!(read_lane(index: *mut HostRel, block: u64, mode: i64) -> ReadLane);
record!(ReadHeader, data: *mut c_void, buffer: i64, page_type: u64, pages: u64, used: u64, valid: bool);
guarded!(read_header(index: *mut HostRel, block: u64, generation: u64) -> ReadHeader);
guarded!(write_summary(index: *mut HostRel, summary: *mut c_void, buffer: i64, extend: bool));
guarded!(
    lane_iter(
        context: *mut HostMemCtx,
        index: *mut HostRel,
        entry: *mut c_void,
        reader: *mut c_void,
    ) -> *mut c_void
);
record!(LaneNext, data: *mut c_void, used: u64, valid: bool, skipped: bool, more: bool);
guarded!(lane_next(iter: *mut c_void, page: *mut c_void, size: u64) -> LaneNext);
guarded!(
    lane_delete(
        index: *mut HostRel,
        entry: *mut c_void,
        reader: *mut c_void,
        state: *mut c_void,
        callback: *mut c_void,
        arg: *mut c_void,
        stats: *mut c_void,
        size: u64,
    ) -> i64
);
leaf!(bool_arg(fcinfo: *mut HostCallInfo) -> bool);
pub(crate) fn filter_page(
    filter: *mut c_void,
    arg: *mut c_void,
    data: *mut c_void,
    count: i64,
) -> Result<bool, SiftError> {
    // SAFETY: Caller passes a valid `SiftWbufPageFilter` function pointer and page buffer.
    unsafe {
        pg::pg_try_call(|| {
            let f: unsafe extern "C" fn(*mut u8, *mut u8, c_int) -> bool =
                *(&raw const filter).cast();
            f(arg.cast(), data.cast(), count as c_int)
        })
    }
}
record!(WbufOptions, options: *mut c_void, narrow: bool, positions: bool, fields: bool);
leaf!(wbuf_options(index: *mut HostRel) -> WbufOptions);
record!(WbufLimit, limit: u64, unique: bool);
leaf!(wbuf_limit(index: *mut HostRel) -> WbufLimit);
pub(crate) fn wbuf_cache(index: *mut HostRel, size: u64) -> Result<*mut c_void, SiftError> {
    // SAFETY: `index` is a live `Relation`; `rd_amcache` and `rd_indexcxt` offsets come from `pg_layout`.
    unsafe {
        let slot = index
            .byte_add(sys::pg_layout().relation_cache)
            .cast::<*mut u8>();
        let cur = slot.read();
        if !cur.is_null() {
            return Ok(cur.cast());
        }
        pg::pg_try_call(|| {
            let cx = sys::pg_relation_indexcxt(index.cast());
            let alloc = pg::server::MemoryContextAllocZero(cx, size as usize);
            slot.write(alloc);
            alloc.cast()
        })
    }
}
record!(BufferPage, page: *mut c_void, data: *mut c_void, used: u64);
pub(crate) fn buffer_page(buffer: i64) -> BufferPage {
    unsafe extern "C" {
        fn sift_peek_pg_page(out: *mut *mut u8, buf: i64);
    }
    let mut page = core::ptr::null_mut();
    // SAFETY: `buffer` is a valid pinned PostgreSQL buffer.
    unsafe {
        sift_peek_pg_page(&raw mut page, buffer);
        let pv = page_view(page.cast());
        BufferPage {
            page: page.cast(),
            data: pv.data,
            used: pv.used,
        }
    }
}
pub(crate) fn set_used(page: *mut c_void, used: u64) {
    // SAFETY: `page` is a writable PostgreSQL page header.
    unsafe {
        sys::pg_set_page_hdr_lower(
            page.cast(),
            (sift_pg_base::abi::consts::SIFT_PAGE_DATA_OFFSET + used as usize) as u16,
        );
    }
}
record!(EditPage, edit: *mut c_void, page: *mut c_void, data: *mut c_void, used: u64);
guarded!(edit_page(format: u64, buffer: i64) -> EditPage);
record!(PageView, data: *mut c_void, used: u64);
pub(crate) fn page_view(page: *mut c_void) -> PageView {
    // SAFETY: `page` is a live PostgreSQL page with initialized `pd_lower`.
    unsafe {
        let off = sift_pg_base::abi::consts::SIFT_PAGE_DATA_OFFSET;
        let lower = u64::from(sys::pg_page_hdr_lower(page.cast()));
        PageView {
            data: page.byte_add(off),
            used: lower.wrapping_sub(off as u64),
        }
    }
}
record!(InsertInfo, cache: *mut c_void, context: *mut HostMemCtx, amcache: *mut HostMemCtx, index_context: *mut HostMemCtx, relid: u64, unique: bool, positions: bool, narrow: bool, speculating: bool);
leaf!(insert_info(index: *mut HostRel, info: *mut c_void) -> InsertInfo);
leaf!(set_insert_cache(info: *mut c_void, cache: *mut c_void) -> ());
pub(crate) fn set_index_cache(index: *mut HostRel, cache: *mut c_void) {
    // SAFETY: `index` is a live `Relation` and `relation_cache` is the offset of `rd_amcache`.
    unsafe {
        index
            .byte_add(sys::pg_layout().relation_cache)
            .cast::<*mut u8>()
            .write(cache.cast());
    }
}
checked!(heap_committed(relation: *mut HostRel, tid: *mut c_void) -> bool);
checked!(alloc_doc_keys(context: *mut HostMemCtx) -> *mut c_void);
leaf!(insert_cache(info: *mut c_void) -> *mut c_void);
leaf!(
    decoded(
        index: *mut HostRel,
        snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
        generation: u64,
    ) -> u64
);
record!(NoteDecoded, now: i64, naptime: i64, oid: u64, enabled: bool);
guarded!(note_decoded(index: *mut HostRel, generation: u64, docs: u64) -> NoteDecoded);
record!(WorkerConnect, start: i64, relid: u64, stay: bool);
guarded!(worker_connect(arg: u64, kind: i64) -> WorkerConnect);
checked!(worker_tracker(context: *mut c_void, budget: u64) -> *mut HostMemTracker);
checked!(record_failure(index: *mut HostRel, error: *mut PgErrorData));
unsafe extern "C" {
    fn bm25_pg_warn_failure(
        kind: *const u8,
        name: *const u8,
        index: *mut HostRel,
        error: *mut PgErrorData,
        damaged: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pub(crate) fn warn_index(index: *mut HostRel, error: *mut PgErrorData) -> Result<(), SiftError> {
    // SAFETY: `index` is a live `Relation` and `error` is a live `ErrorData`.
    unsafe {
        let name = pg::externs::sift_r3_host_rel_name(index);
        host_status!(
            bm25_pg_warn_failure,
            c"sift".as_ptr().cast(),
            name.cast(),
            index,
            error,
            false
        )
    }
}
pub(crate) fn warn_failure(
    kind: *mut c_void,
    name: *mut c_void,
    index: *mut HostRel,
    error: *mut PgErrorData,
    damaged: bool,
) {
    // SAFETY: Caller supplies valid C strings and live PG handles.
    unsafe {
        crate::query_api::checked_call(|eb| {
            bm25_pg_warn_failure(kind.cast(), name.cast(), index, error, damaged, eb)
        });
    }
}
checked!(
    run_subxact(
        index: *mut HostRel,
        writer: *mut HostWriteTarget,
        callback: *mut c_void,
        arg: *mut c_void,
    ) -> *mut PgErrorData
);
record!(WorkerLimits, workers: i64, restricted: bool);
pub(crate) fn worker_limits() -> WorkerLimits {
    unsafe extern "C" {
        static max_parallel_maintenance_workers: core::ffi::c_int;
    }
    // SAFETY: Reading PostgreSQL GUC and non-throwing backend state helpers.
    unsafe {
        WorkerLimits {
            workers: i64::from(max_parallel_maintenance_workers),
            restricted: sift_pg_base::pg::externs::sift_in_vacuum()
                || sift_pg_base::pg::externs::sift_xid_unassignable(),
        }
    }
}
pub(crate) fn range_bytes() -> i64 {
    #[cfg(feature = "testing")]
    {
        unsafe extern "C" {
            static sift_test_range_bytes: core::ffi::c_int;
        }
        // SAFETY: Reading test knob global in testing build.
        unsafe { i64::from(sift_test_range_bytes) }
    }
    #[cfg(not(feature = "testing"))]
    {
        0
    }
}
#[cfg(feature = "testing")]
pub(crate) fn watch_memory(context: *mut HostMemCtx) {
    // SAFETY: `context` is a live `MemoryContext`.
    unsafe { crate::planner_maintenance::exports_plan::mem_watch(context) };
}
checked!(inner_tracker(context: *mut c_void, budget: u64) -> *mut HostMemTracker);
record!(WorkerBegin, shared: *mut c_void, index: *mut HostRel);
checked!(worker_begin(worker: *mut c_void, toc: *mut c_void, segment: *mut c_void) -> WorkerBegin);
leaf!(shared_size() -> u64);
checked!(
    init_shared(
        leader: *mut sift_abi::HostParallelLeader,
        index: *mut HostRel,
        writer: *mut HostWriteTarget,
        entries: *mut c_void,
        cuts: *mut c_void,
        nsegs: i64,
        ncuts: i64,
        workers: i64,
    ) -> *mut c_void
);
guarded!(claim_segment(index: *mut HostRel, generation: u64, wait: bool) -> bool);
guarded!(release_segment(index: *mut HostRel, generation: u64));
record!(PromoteTracker, tracker: *mut HostMemTracker, temp_limit: i64, positions: bool);
checked!(promote_tracker(context: *mut c_void, budget: u64) -> PromoteTracker);
record!(MergeLimits, temp_limit: i64, max_bytes: u64, wide: bool);
pub(crate) fn merge_limits(index: *mut HostRel) -> Result<MergeLimits, SiftError> {
    #[cfg(feature = "testing")]
    unsafe extern "C" {
        static sift_test_merge_max_kb: c_int;
    }
    #[cfg(feature = "testing")]
    let max_bytes = {
        let kb = unsafe { sift_test_merge_max_kb };
        if kb > 0 {
            (kb as u64) * 1024
        } else {
            super::step::MERGE_MAX_BYTES
        }
    };
    #[cfg(not(feature = "testing"))]
    let max_bytes = super::step::MERGE_MAX_BYTES;
    unsafe {
        let temp_limit = i64::from(pg::externs::temp_file_limit);
        let wide = pg::pg_try_call(|| {
            crate::bm25::sift_store_meta_has_flag(
                index,
                sift_pg_base::abi::consts::SIFT_META_BM25_64BIT,
            )
        })?;
        Ok(MergeLimits {
            temp_limit,
            max_bytes,
            wide,
        })
    }
}
record!(MergeOptions, fanin: i64, rewrite_pct: i64, vacuum_segments: i64, input_limit: i64, buffer_limit: u64, budget: u64);
leaf!(merge_options(index: *mut HostRel, goal: i64) -> MergeOptions);
leaf!(merge_bound(fanin: i64, readers: i64) -> i64);
leaf!(advance_version(snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot) -> ());
leaf!(visit_merge_phase(claim: bool) -> ());
record!(MergeTracker, tracker: *mut HostMemTracker, inputs: *mut c_void, k1: f64, b: f64);
checked!(merge_tracker(index: *mut HostRel, context: *mut c_void, budget: u64) -> MergeTracker);
#[cfg(feature = "testing")]
record!(IoUsage, hits: i64, reads: i64, dirtied: i64, written: i64, temp_reads: i64, allocated: i64, temp_writes: u64, wal: u64);
#[cfg(feature = "testing")]
leaf!(io_usage(context: *mut HostMemCtx) -> IoUsage);
record!(QueueLimits, entries: i64, irreducible: i64);
leaf!(queue_limits(index: *mut HostRel, queue: *mut c_void) -> QueueLimits);
checked!(warn_exhausted(index: *mut HostRel, bytes: u64, count: i64, total: i64));
record!(OpenClaim, index: *mut HostRel, generation: u64);
guarded!(open_claim(call_info: *mut HostCallInfo) -> OpenClaim);
pub(crate) fn list_len(list: *mut PgList) -> usize {
    // SAFETY: `list` is NIL or a live PostgreSQL `List`.
    unsafe { sift_pg_base::pg::list_len(list) }
}
pub(crate) fn list_iter(list: *mut PgList) -> pg::ast::PgListPtrIter<PgNode> {
    // SAFETY: `list` is NIL or a live pointer `List`.
    unsafe { pg::ast::list_iter_ptr(list.cast()) }
}
pub(crate) fn list_ptr_at(list: *mut PgList, pos: usize) -> *mut PgNode {
    list_iter(list).nth(pos).unwrap_or(core::ptr::null_mut())
}
pub(crate) fn list_pair(list: *mut PgList) -> (*mut PgNode, *mut PgNode) {
    let mut it = list_iter(list);
    (
        it.next().unwrap_or(core::ptr::null_mut()),
        it.next().unwrap_or(core::ptr::null_mut()),
    )
}
pub(crate) fn list_int_at(list: *mut c_void, pos: usize) -> i32 {
    // SAFETY: `list` is NIL or a live `T_IntList`.
    unsafe { pg::ast::list_iter_int(list.cast()) }
        .nth(pos)
        .unwrap_or(0)
}
pub(crate) fn list_oid_first(list: *mut PgList) -> u32 {
    // SAFETY: `list` is NIL or a live `T_OidList`.
    unsafe { pg::ast::list_iter_oid(list.cast()) }
        .next()
        .unwrap_or(0)
}
pub(crate) fn list_set_nth(list: *mut PgList, pos: usize, value: *mut PgNode) {
    // SAFETY: `list` is a live writable pointer `List`.
    unsafe {
        if let Some(cell) = sift_pg_base::sys::pg_list_nth_cell(list.cast(), pos) {
            cell.byte_add(sift_pg_base::sys::pg_layout().cell_ptr)
                .cast::<*mut PgNode>()
                .write(value);
        }
    }
}
pub(crate) fn list_set_nth_int(list: *mut c_void, pos: usize, value: i32) {
    // SAFETY: `list` is a live writable `T_IntList`.
    unsafe {
        if let Some(cell) = sift_pg_base::sys::pg_list_nth_cell(list.cast(), pos) {
            cell.byte_add(sift_pg_base::sys::pg_layout().cell_int)
                .cast::<i32>()
                .write(value);
        }
    }
}
pub(crate) fn make_set(data: *mut c_void, count: i64) -> Result<*mut PgNode, SiftError> {
    unsafe extern "C" {
        fn bm25_make_bytea_try(
            p: *const u8,
            n: usize,
            out: *mut u64,
            err: *mut SiftErrBuf,
        ) -> SiftStatus;
    }
    let datum = if count != 0 {
        let len = (count as usize) * core::mem::size_of::<i64>();
        sift_pg_base::guard::host_out(0u64, |out, err| unsafe {
            bm25_make_bytea_try(data.cast(), len, out, err)
        })?
    } else {
        0
    };
    // SAFETY: `datum` is a valid bytea datum when `count != 0`; `makeConst` runs inside `pg_try_call`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::server::makeConst(
                sift_abi::pg::BYTEAOID,
                -1,
                0,
                -1,
                datum,
                count == 0,
                false,
            )
            .cast()
        })
    }
}
record!(Catalog, am: u32, match_op: u32, match_func: u32, match_idx_func: u32, score_func: u32, max_score_func: u32);
guarded!(catalog() -> Catalog);
record!(Settings, filter_pushdown: i32, work_mem: i32, max_parallel_workers_per_gather: i32, cpu_operator_cost: f64, cpu_tuple_cost: f64, random_page_cost: f64, seq_page_cost: f64, parallel_setup_cost: f64, enable_scan: bool, parallel_scan: bool, rls_scores: bool, enable_bitmapscan: bool);
pub(crate) fn settings() -> Settings {
    unsafe extern "C" {
        static sift_filter_pushdown: core::ffi::c_int;
        static cpu_operator_cost: f64;
        static cpu_tuple_cost: f64;
        static random_page_cost: f64;
        static seq_page_cost: f64;
        static parallel_setup_cost: f64;
        static sift_enable_scan: bool;
        static sift_parallel_scan: bool;
        static sift_rls_scores: bool;
        static enable_bitmapscan: bool;
    }
    // SAFETY: Reading PostgreSQL and sift GUC globals on the backend thread.
    unsafe {
        Settings {
            filter_pushdown: sift_filter_pushdown,
            work_mem: sift_pg_base::pg::externs::work_mem,
            max_parallel_workers_per_gather:
                sift_pg_base::pg::externs::max_parallel_workers_per_gather,
            cpu_operator_cost,
            cpu_tuple_cost,
            random_page_cost,
            seq_page_cost,
            parallel_setup_cost,
            enable_scan: sift_enable_scan,
            parallel_scan: sift_parallel_scan,
            rls_scores: sift_rls_scores,
            enable_bitmapscan,
        }
    }
}
pub(crate) fn semi_bad(node: *mut PgNode) -> Result<bool, SiftError> {
    unsafe extern "C" fn walker(n: *mut sift_pg_base::sys::Node, ctx: *mut u8) -> bool {
        if n.is_null() {
            return false;
        }
        // SAFETY: `n` is a live PostgreSQL `Node`.
        unsafe {
            let tag = sift_pg_base::sys::pg_node_tag(n);
            let lay = sift_pg_base::sys::pg_layout();
            if tag == lay.t_sublink || tag == lay.t_subplan || tag == lay.t_param {
                return true;
            }
            sift_pg_base::pg::externs::expression_tree_walker_impl(n, walker, ctx)
        }
    }
    // SAFETY: `node` is a live PostgreSQL `Node`; PG walker calls run inside `pg_try_call`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::server::contain_volatile_functions(node)
                || walker(node.cast(), core::ptr::null_mut())
        })
    }
}
record!(RelInfo, restricts: *mut PgList, indexes: *mut PgList, joins: *mut PgList, eclasses: *mut PgBitmapset, parents: *mut PgBitmapset, lateral: *mut c_void, relids: *mut PgBitmapset, kind: i64, relid: u64);
pub(crate) fn rel_info(rel: *mut HostRelOptInfo) -> RelInfo {
    let r = rel.cast::<sift_pg_base::sys::RelOptInfo>();
    // SAFETY: `rel` is a live PostgreSQL `RelOptInfo`.
    unsafe {
        RelInfo {
            restricts: sift_pg_base::sys::pg_relopt_baserestrictinfo(r).cast(),
            indexes: sift_pg_base::sys::pg_relopt_indexlist(r).cast(),
            joins: sift_pg_base::sys::pg_relopt_joininfo(r).cast(),
            eclasses: sift_pg_base::sys::pg_relopt_eclass_indexes(r).cast(),
            parents: sift_pg_base::sys::pg_relopt_top_parent_relids(r).cast(),
            lateral: sift_pg_base::sys::pg_relopt_lateral_relids(r).cast(),
            relids: sift_pg_base::sys::pg_relopt_relids(r).cast(),
            kind: i64::from(sift_pg_base::sys::pg_relopt_reloptkind(r)),
            relid: u64::from(sift_pg_base::sys::pg_relopt_relid(r)),
        }
    }
}
record!(RelStats, parent: *mut c_void, kind: i64, workers: i64, pages: u64, tuples: f64, visible: f64, rows: f64, parallel: bool);
leaf!(rel_stats(rel: *mut HostRelOptInfo) -> RelStats);
record!(RelPaths, paths: *mut PgList, partial: *mut PgList);
leaf!(rel_paths(rel: *mut HostRelOptInfo) -> RelPaths);
record!(RootInfo, baserels: *mut PgBitmapset, joins: *mut PgList, classes: *mut PgList, targets: *mut PgNode, having: *mut PgNode, pathkeys: *mut PgList, security: u64, limit: f64, fraction: f64);
leaf!(root_info(root: *mut HostPlannerInfo) -> RootInfo);
record!(IdxInfo, keys: *mut c_void, expressions: *mut PgList, rel: *mut HostRelOptInfo, predicate: *mut c_void, nkeys: i64, columns: i64, height: i64, oid: u64, relid: u64, am: u64, pages: u64, tablespace: u64, tuples: f64, hypothetical: bool, bitmap: bool, pred_ok: bool);
leaf!(idx_info(index: *mut HostIndexOptInfo) -> IdxInfo);
record!(RangeInfo, rel: *mut HostRelOptInfo, restricts: *mut PgList, kind: i64, rtekind: i64, relkind: i64, max_set: i64, oid: u64, pages: u64, tuples: f64, rows: f64, inherit: bool);
leaf!(range_info(root: *mut HostPlannerInfo, rti: u64) -> RangeInfo);
record!(JoinInfo, min_left: *mut PgBitmapset, left: *mut PgBitmapset, min_right: *mut PgBitmapset, right: *mut PgBitmapset, kind: i64);
leaf!(join_info(join: *mut PgNode) -> JoinInfo);
record!(ClassInfo, members: *mut PgList, families: *mut PgList, has_const: bool, broken: bool);
leaf!(class_info(class: *mut PgNode) -> ClassInfo);
record!(MemberInfo, expr: *mut PgNode, datatype: u64, child: bool);
leaf!(member_info(member: *mut PgNode) -> MemberInfo);
record!(IndexClauseInfo, quals: *mut PgList, column: i64);
leaf!(index_clause_info(clause: *mut PgNode) -> IndexClauseInfo);
record!(IndexKey, key: i64, relid: u64, oid: u64, family: u64);
leaf!(
    index_key(
        root: *mut HostPlannerInfo,
        rel: *mut HostRelOptInfo,
        index: *mut HostIndexOptInfo,
    ) -> IndexKey
);
record!(QualInfo, array: *mut c_void, operator: u64, family: u64, collation: u64, datatype: u64, value: u64, valid: bool, scalar_array: bool);
checked!(qual_info(index: *mut HostIndexOptInfo, qual: *mut PgNode) -> QualInfo);
checked!(compare_values(func: *mut c_void, collation: u64, lhs: u64, rhs: u64) -> i64);
record!(Correlation, cache: i64, value: f64);
checked!(correlation(tuple: *mut c_void) -> Correlation);
guarded!(
    index_paths(
        root: *mut HostPlannerInfo,
        relation: *mut HostRelOptInfo,
        indexes: *mut PgList,
    ) -> *mut PgList
);
record!(IndexCost, total: f64, pages: f64);
guarded!(index_cost(root: *mut HostPlannerInfo, path: *mut PgNode) -> IndexCost);
guarded!(depend_on(root: *mut HostPlannerInfo, oid: u64));
leaf!(or_args(node: *mut PgNode) -> *mut PgList);
guarded!(score_refs(node: *mut PgNode, found: *mut PgList, relid: u64) -> *mut PgList);
guarded!(path_members(key: *mut PgNode, rel: *mut HostRelOptInfo) -> *mut PgList);
leaf!(descending(key: *mut PgNode) -> bool);
record!(QueryLimit, count: *mut PgNode, offset: *mut PgNode, simple: bool);
leaf!(query_limit(root: *mut HostPlannerInfo) -> QueryLimit);
record!(SortKey, operator: u64, family: u64, collation: u64, nulls_first: bool);
guarded!(sort_key(key: *mut PgNode, datatype: u64) -> SortKey);
guarded!(add_param(stmt: *mut c_void, datatype: u64) -> i64);
leaf!(limit_hint() -> i64);
guarded!(array_expr(elements: *mut PgList, collation: u64) -> *mut PgNode);
record!(ClauseCost, per_tuple: f64, tuples: f64, rows: f64, selectivity: f64);
guarded!(
    clause_cost(
        root: *mut HostPlannerInfo,
        relation: *mut c_void,
        clauses: *mut PgList,
    ) -> ClauseCost
);
leaf!(any_rows() -> i64);
guarded!(
    custom_path(
        rel: *mut HostRelOptInfo,
        private_data: *mut PgList,
        flags: u64,
        count: bool,
    ) -> *mut PgNode
);
leaf!(
    set_path_cost(
        path: *mut PgNode,
        keys: *mut PgList,
        children: *mut PgList,
        workers: i64,
        rows: f64,
        startup: f64,
        total: f64,
        safe: bool,
        aware: bool,
    ) -> ()
);
leaf!(
    set_private_cost(
        path: *mut PgNode,
        private_data: *mut PgList,
        workers: i64,
        rows: f64,
        startup: f64,
        total: f64,
        safe: bool,
        aware: bool,
    ) -> ()
);
leaf!(relation_oid(root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo) -> u64);
guarded!(
    attach_child(
        path: *mut PgNode,
        child: *mut PgNode,
        first: *mut PgNode,
        second: *mut PgNode,
        startup: f64,
        total: f64,
    )
);
record!(GenericCost, startup: f64, total: f64, selectivity: f64, pages: f64);
checked!(generic_cost(root: *mut HostPlannerInfo, path: *mut PgNode, loops: f64) -> GenericCost);
record!(TableStats, pages: u64, oid: u64, tablespace: u64, index_pages: u64, rows: f64, tuples: f64, total_pages: f64);
leaf!(
    table_stats(
        root: *mut HostPlannerInfo,
        rel: *mut HostRelOptInfo,
        index: *mut HostIndexOptInfo,
    ) -> TableStats
);
checked!(
    add_agg(
        root: *mut HostPlannerInfo,
        rel: *mut HostRelOptInfo,
        path: *mut PgNode,
        target: *mut c_void,
        estimate: f64,
    )
);
guarded!(
    custom_scan(
        root: *mut HostPlannerInfo,
        targets: *mut PgList,
        scan_targets: *mut PgList,
        private_data: *mut PgList,
        exprs: *mut PgList,
        plans: *mut c_void,
        rti: u64,
        oid: u64,
        flags: u64,
        count: bool,
    ) -> *mut PgNode
);
record!(RelTarget, exprs: *mut PgList, relid: u64);
leaf!(rel_target(rel: *mut HostRelOptInfo) -> RelTarget);
guarded!(
    replace_paths(
        relation: *mut HostRelOptInfo,
        best: *mut PgNode,
        keyed: *mut PgNode,
        partial: *mut PgNode,
    )
);
leaf!(set_paths(rel: *mut HostRelOptInfo, paths: *mut PgList) -> ());
guarded!(move_bitmap_qual(scan: *mut PgNode, qual: *mut PgNode));
leaf!(modify_targets(plan: *mut PgNode) -> *mut PgList);
guarded!(mutate_returning(plan: *mut PgNode, expr: *mut PgNode) -> *mut c_void);
leaf!(set_returning(plan: *mut PgNode, lists: *mut c_void) -> ());
record!(Statement, tree: *mut PgNode, subplans: *mut PgList, installed: bool);
guarded!(statement(stmt: *mut c_void) -> Statement);
record!(Children, left: *mut PgNode, right: *mut PgNode);
leaf!(children(plan: *mut PgNode) -> Children);
record!(JoinPaths, relids: *mut PgBitmapset, outer_lateral: *mut c_void, inner_lateral: *mut c_void, outer_path: *mut c_void, inner_path: *mut c_void, kind: i64);
leaf!(
    join_paths(
        join: *mut c_void,
        outer: *mut HostRelOptInfo,
        inner: *mut HostRelOptInfo,
    ) -> JoinPaths
);
record!(RelQuery, returning: *mut PgNode, relids: *mut PgBitmapset, rtekind: i64, relkind: i64, kind: i64, command: i64, sample: u64, oid: u64, lateral: u64, inherit: bool, dummy: bool, has_returning: bool, rowmarks: bool);
leaf!(
    rel_query(
        root: *mut HostPlannerInfo,
        relation: *mut HostRelOptInfo,
        entry: *mut PgNode,
    ) -> RelQuery
);
record!(RootRels, context: *mut HostMemCtx, baserels: *mut c_void, size: i64);
leaf!(root_rels(root: *mut HostPlannerInfo) -> RootRels);
record!(SimpleRel, rel: *mut HostRelOptInfo, paths: *mut PgList, cheapest: *mut c_void, kind: i64);
leaf!(simple_rel(root: *mut HostPlannerInfo, pos: i64) -> SimpleRel);
checked!(
    semi_paths(
        root: *mut HostPlannerInfo,
        join: *mut c_void,
        outer: *mut HostRelOptInfo,
        inner: *mut HostRelOptInfo,
        extra: *mut c_void,
        kind: i64,
    )
);
record!(AggQuery, group: *mut PgList, targets: *mut PgList, exprs: *mut PgList, relids: *mut PgBitmapset, oid: u64, eligible: bool);
leaf!(agg_query(root: *mut HostPlannerInfo, input: *mut c_void, output: *mut c_void) -> AggQuery);
record!(Inherited, kind: i64, inherit: bool);
leaf!(inherited(root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo) -> Inherited);
record!(QueryInfo, rtable: *mut PgList, ctes: *mut PgList, actions: *mut c_void, targets: *mut PgList, returning: *mut c_void, command: i64, rowmarks: bool);
leaf!(query_info(query: *mut c_void) -> QueryInfo);
record!(ScoreSubquery, found: bool, query: *mut c_void);
checked!(score_subquery(entry: *mut PgNode) -> ScoreSubquery);
leaf!(set_offset(query: *mut c_void, offset: *mut PgNode) -> ());
guarded!(materialize_score(cte: *mut PgNode));
guarded!(find_scores(node: *mut c_void) -> *mut PgList);
leaf!(set_targets(query: *mut c_void, targets: *mut PgList) -> ());
leaf!(cte_query(cte: *mut PgNode) -> *mut c_void);
record!(InspectTarget, target: *mut c_void, exprs: *mut PgList, shared: bool);
checked!(inspect_target(path: *mut PgNode, copy: bool) -> InspectTarget);
record!(VerifyArgs, result: u64, oid: u64, columnar: bool, heap: bool);
guarded!(verify_args(call_info: *mut HostCallInfo) -> VerifyArgs);
record!(Corpus, docs: u64, length: u64);
leaf!(corpus(snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot) -> Corpus);
leaf!(first_arg(fcinfo: *mut HostCallInfo) -> u64);
record!(Metadata, minor: u64, high_water: u64, docs: u64, length: u64);
leaf!(metadata(snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot) -> Metadata);
checked!(verify(check: *mut c_void, index: *mut HostRel, context: *mut c_void, heap: bool));
checked!(
    heap_check(
        index: *mut HostRel,
        heap: *mut HostRel,
        info: *mut c_void,
        snapshot: *mut HostSnap,
        row_context: *mut c_void,
        state: *mut c_void,
        context: *mut HostMemCtx,
    )
);
checked!(
    check_options(index: *mut HostRel, snapshot: *mut HostSnap, config: *mut c_void, layout: u64)
);
record!(WorkerHistory, code: i64, timestamp: i64, retry: i64, failures: u64, message: *mut c_void);
leaf!(
    worker_history(
        snapshot: *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
        success: bool,
    ) -> WorkerHistory
);
#[cfg(feature = "testing")]
guarded!(test_index(call_info: *mut HostCallInfo, exclusive: bool) -> *mut HostRel);
#[cfg(feature = "testing")]
record!(BlobArg, data: *mut c_void, len: u64);
#[cfg(feature = "testing")]
guarded!(blob_arg(call_info: *mut HostCallInfo) -> BlobArg);
#[cfg(feature = "testing")]
record!(TextArg, data: *mut c_void, len: u64);
#[cfg(feature = "testing")]
guarded!(text_arg(call_info: *mut HostCallInfo) -> TextArg);
#[cfg(feature = "testing")]
record!(PositionArgs, count: i64, value: u64);
#[cfg(feature = "testing")]
leaf!(position_args(call_info: *mut HostCallInfo) -> PositionArgs);
#[cfg(feature = "testing")]
guarded!(bytea(data: *mut c_void, len: u64) -> u64);
#[cfg(feature = "testing")]
record!(WalkArgs, data: *mut c_void, a: i64, b: i64, c: i64, d: i64, len: u64);
#[cfg(feature = "testing")]
checked!(walk_args(call_info: *mut HostCallInfo) -> WalkArgs);
#[cfg(feature = "testing")]
record!(BridgeArgs, query: *mut c_void, array: *mut c_void, limit: i64, oid: u64, len: u64, flags: u64);
#[cfg(feature = "testing")]
checked!(bridge_args(call_info: *mut HostCallInfo) -> BridgeArgs);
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
leaf!(sort_stats(index: *mut HostRel, sort: *mut sift_abi::handles::Tuplesortstate) -> SortStats);
