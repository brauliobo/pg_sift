use super::plan::ast::{PgListRef, PlanIndex, PlanList, PlanNode, PlanRel, PlanSet};
use core::ffi::{c_char, c_void};
use sift_abi::{
    HostCallInfo, HostIndexOptInfo, HostMemCtx, HostPlannerInfo, HostRel, HostRelOptInfo, HostSnap, HostWriteTarget,
    PgBitmapset, PgList, PgNode, SiftErrBuf, SiftStatus,
};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftDirSnapshot;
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
    (unsafe $func:ident $($rest:tt)*) => { guarded!(@fn [unsafe] $func $($rest)*); };
    (@fn [$($unsafe:tt)?] $func:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?) => {
        pub(crate) $($unsafe)? fn $func($($arg: $ty),*) -> Result<guarded!(@type $($ret)?), SiftError> {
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
    ($func:ident $($rest:tt)*) => { guarded!(@fn [] $func $($rest)*); };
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
impl NodeInfo {
    #[inline]
    pub(crate) fn child_list<'a>(&self) -> PlanList<'a> {
        unsafe { PlanList::from_raw(self.child.cast()) }
    }
    #[inline]
    pub(crate) fn child_node<'a>(&self) -> Option<PlanNode<'a>> {
        unsafe { PlanNode::from_raw(self.child.cast()) }
    }
    #[inline]
    pub(crate) fn child_live<'a>(&self) -> Result<PlanNode<'a>, SiftError> {
        unsafe { sift_pg_base::pg::planner::live(self.child) }
    }
    #[inline]
    pub(crate) fn child_index<'a>(&self) -> Option<PlanIndex<'a>> {
        unsafe { PlanIndex::from_raw(self.child.cast()) }
    }
    #[inline]
    pub(crate) fn child_index_live<'a>(&self) -> Result<PlanIndex<'a>, SiftError> {
        unsafe { sift_pg_base::pg::planner::live(self.child.cast::<sift_pg_sys::pg::IndexOptInfo>()) }
    }
    #[inline]
    pub(crate) fn detail_list<'a>(&self) -> PlanList<'a> {
        unsafe { PlanList::from_raw(self.detail.cast()) }
    }
    #[inline]
    pub(crate) fn extra_list<'a>(&self) -> PlanList<'a> {
        unsafe { PlanList::from_raw(self.extra.cast()) }
    }
    #[inline]
    pub(crate) fn lists_list<'a>(&self) -> PlanList<'a> {
        unsafe { PlanList::from_raw(self.lists.cast()) }
    }
}
leaf!(node_info(node: *mut PgNode) -> NodeInfo);
record!(JoinWbuf, base: *mut c_void, stride: u64);
guarded!(join_wbuf() -> JoinWbuf);
leaf!(bool_arg(fcinfo: &HostCallInfo) -> bool);
record!(WbufOptions, options: *mut c_void, narrow: bool, positions: bool, fields: bool);
leaf!(wbuf_options(index: &HostRel) -> WbufOptions);
record!(WbufLimit, limit: u64, unique: bool);
leaf!(wbuf_limit(index: &HostRel) -> WbufLimit);
pub(crate) fn wbuf_cache(index: &HostRel) -> Result<&core::cell::Cell<super::wbuf::WbufHint>, SiftError> {
    // SAFETY: `index` is a live `Relation`; `rd_amcache` and `rd_indexcxt` offsets come from `pg_layout`.
    unsafe {
        let index = index.as_ptr();
        let slot = index.byte_add(sys::pg_layout().relation_cache).cast::<*mut u8>();
        let cur = slot.read();
        if !cur.is_null() {
            return Ok(&*cur.cast());
        }
        pg::pg_try_call(|| {
            let cx = sys::pg_relation_indexcxt(index.cast());
            let alloc = pg::server::MemoryContextAllocZero(cx, size_of::<super::wbuf::WbufHint>());
            slot.write(alloc);
            &*alloc.cast()
        })
    }
}
record!(EditPage, edit: *mut c_void, page: *mut c_void, data: *mut c_void, used: u64);
guarded!(edit_page(format: u64, buffer: i64) -> EditPage);
record!(InsertInfo, cache: *mut c_void, context: *mut HostMemCtx, amcache: *mut HostMemCtx, index_context: *mut HostMemCtx, relid: u64, unique: bool, positions: bool, narrow: bool, speculating: bool);
leaf!(insert_info(index: *mut HostRel, info: *mut c_void) -> InsertInfo);
leaf!(set_insert_cache(info: *mut c_void, cache: *mut c_void) -> ());
checked!(heap_committed(relation: *mut HostRel, tid: *mut c_void) -> bool);
record!(NoteDecoded, now: i64, naptime: i64, oid: u64, enabled: bool);
guarded!(note_decoded(index: &HostRel, generation: u64, docs: u64) -> NoteDecoded);
record!(WorkerConnect, start: i64, relid: u64, stay: bool);
guarded!(worker_connect(arg: u64, kind: i64) -> WorkerConnect);
record!(WorkerLimits, workers: i64, restricted: bool);
pub(crate) fn worker_limits() -> WorkerLimits {
    use sift_pg_sys::pg::max_parallel_maintenance_workers;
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
pub(crate) fn watch_memory(context: pg::McxtRef<'_>) -> Result<(), SiftError> {
    // SAFETY: the context lives until it takes itself out of the watch.
    pg::guard(|| unsafe { super::exports_plan::mem_watch(context.as_ptr()) })?;
    Ok(())
}
record!(WorkerBegin, shared: *mut c_void, index: *mut HostRel);
guarded!(worker_begin(worker: *mut c_void, toc: *mut c_void, segment: *mut c_void) -> WorkerBegin);
leaf!(shared_size() -> u64);
checked!(
    init_shared(
        leader: *mut sift_abi::HostParallelLeader,
        index: *mut HostRel,
        writer: *mut HostWriteTarget,
        entries: *const crate::SiftSegEntry,
        cuts: *const c_void,
        nsegs: i64,
        ncuts: i64,
        workers: i64,
    ) -> *mut c_void
);
guarded!(claim_segment(index: &HostRel, generation: u64, wait: bool) -> bool);
guarded!(release_segment(index: &HostRel, generation: u64));
record!(MergeLimits, temp_limit: i64, max_bytes: u64, wide: bool);
pub(crate) fn merge_limits(index: &HostRel) -> Result<MergeLimits, SiftError> {
    #[cfg(feature = "testing")]
    unsafe extern "C" {
        static sift_test_merge_max_kb: core::ffi::c_int;
    }
    #[cfg(feature = "testing")]
    let max_bytes = {
        let kb = unsafe { sift_test_merge_max_kb };
        if kb > 0 { (kb as u64) * 1024 } else { super::step::MERGE_MAX_BYTES }
    };
    #[cfg(not(feature = "testing"))]
    let max_bytes = super::step::MERGE_MAX_BYTES;
    unsafe {
        let temp_limit = i64::from(pg::externs::temp_file_limit);
        let wide = pg::pg_try_call(|| {
            crate::bm25::sift_store_meta_has_flag(index, sift_pg_base::abi::consts::SIFT_META_BM25_64BIT)
        })?;
        Ok(MergeLimits { temp_limit, max_bytes, wide })
    }
}
record!(MergeOptions, fanin: i64, rewrite_pct: i64, vacuum_segments: i64, input_limit: i64, buffer_limit: u64, budget: u64);
leaf!(merge_options(index: &HostRel, goal: i64) -> MergeOptions);
/// More segments than this ask for a merge.
pub(crate) const fn merge_entries(fanin: i64) -> usize {
    let entries = if fanin > 16 { 2 * fanin } else { 32 };
    entries as usize
}
leaf!(merge_bound(fanin: i64, readers: i64) -> i64);
leaf!(visit_merge_phase(claim: bool) -> ());
#[cfg(feature = "testing")]
#[derive(Clone, Copy, Debug)]
#[repr(C)]
struct IoUsage([i64; 7]);
/// Shared buffers hit, read, dirtied and written, temporary blocks read and written, and bytes of WAL.
#[cfg(feature = "testing")]
pub(crate) fn io_usage() -> [i64; 7] {
    leaf!(io_usage() -> IoUsage);
    io_usage().0
}
guarded!(warn_exhausted(index: &HostRel, bytes: u64, count: i64, total: i64));
pub(super) fn set_private<C: sift_pg_base::pg::borrow::PgCell>(
    list: sift_pg_base::pg::borrow::PgCells<'_, C>,
    index: usize,
    value: C::Item,
) {
    if index < list.len() {
        unsafe { (*list.as_ptr()).elements.add(index).write(C::cell(value)) };
    }
}
pub(crate) fn make_set<'a>(set: &[i64]) -> Result<super::plan::ast::PlanNode<'a>, SiftError> {
    unsafe extern "C" {
        fn bm25_make_bytea_try(p: *const u8, n: usize, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    }
    let datum = if !set.is_empty() {
        let len = core::mem::size_of_val(set);
        sift_pg_base::guard::host_out(0u64, |out, err| {
            // SAFETY: `set` holds `len` readable bytes for the duration of the call.
            unsafe { bm25_make_bytea_try(set.as_ptr().cast(), len, out, err) }
        })?
    } else {
        0
    };
    // SAFETY: `datum` is a valid bytea datum when `!set.is_empty()`; `makeConst` runs inside `pg_try_call`.
    unsafe {
        let node = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::server::makeConst(sift_abi::pg::BYTEAOID, -1, 0, -1, datum, set.is_empty(), false)
        })?;
        sift_pg_base::pg::planner::live(node)
    }
}
record!(Catalog, am: u32, match_op: u32, match_func: u32, match_idx_func: u32, score_func: u32, max_score_func: u32);
guarded!(catalog() -> Catalog);
record!(Settings, filter_pushdown: i32, work_mem: i32, max_parallel_workers_per_gather: i32, cpu_operator_cost: f64, cpu_tuple_cost: f64, random_page_cost: f64, seq_page_cost: f64, parallel_setup_cost: f64, enable_scan: bool, parallel_scan: bool, rls_scores: bool, enable_bitmapscan: bool);
pub(crate) fn settings() -> Settings {
    use sift_pg_sys::pg::{
        cpu_operator_cost, cpu_tuple_cost, enable_bitmapscan, parallel_setup_cost, random_page_cost, seq_page_cost,
    };
    unsafe extern "C" {
        static sift_filter_pushdown: core::ffi::c_int;
        static sift_enable_scan: bool;
        static sift_parallel_scan: bool;
        static sift_rls_scores: bool;
    }
    // SAFETY: Reading PostgreSQL and sift GUC globals on the backend thread.
    unsafe {
        Settings {
            filter_pushdown: sift_filter_pushdown,
            work_mem: sift_pg_base::pg::externs::work_mem,
            max_parallel_workers_per_gather: sift_pg_sys::pg::max_parallel_workers_per_gather,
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
pub(crate) fn semi_bad(node: PlanNode<'_>) -> Result<bool, SiftError> {
    let node = node.as_ptr().cast();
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
            sift_pg_base::pg::server::contain_volatile_functions(node) || walker(node.cast(), core::ptr::null_mut())
        })
    }
}
pub(crate) struct SearchRelation<'a> {
    pub restricts: PlanList<'a>,
    pub indexes: PgListRef<'a, sift_pg_sys::pg::IndexOptInfo>,
    pub joins: PlanList<'a>,
    pub eclasses: PlanSet<'a>,
    pub parents: PlanSet<'a>,
    pub lateral: PlanSet<'a>,
    pub relids: PlanSet<'a>,
    pub kind: i64,
    pub relid: u32,
}
pub(crate) fn rel_info(rel: PlanRel<'_>) -> SearchRelation<'_> {
    let r = rel.as_ptr().cast();
    // SAFETY: `rel` is a live PostgreSQL `RelOptInfo`.
    unsafe {
        SearchRelation {
            restricts: PlanList::from_raw(sift_pg_base::sys::pg_relopt_baserestrictinfo(r).cast()),
            indexes: PgListRef::from_raw(sift_pg_base::sys::pg_relopt_indexlist(r).cast()),
            joins: PlanList::from_raw(sift_pg_base::sys::pg_relopt_joininfo(r).cast()),
            eclasses: PlanSet::from_raw(sift_pg_base::sys::pg_relopt_eclass_indexes(r).cast()),
            parents: PlanSet::from_raw(sift_pg_base::sys::pg_relopt_top_parent_relids(r).cast()),
            lateral: PlanSet::from_raw(sift_pg_base::sys::pg_relopt_lateral_relids(r).cast()),
            relids: PlanSet::from_raw(sift_pg_base::sys::pg_relopt_relids(r).cast()),
            kind: i64::from(sift_pg_base::sys::pg_relopt_reloptkind(r)),
            relid: sift_pg_base::sys::pg_relopt_relid(r),
        }
    }
}
record!(RelStats, parent: *mut c_void, kind: i64, workers: i64, pages: u64, tuples: f64, visible: f64, rows: f64, parallel: bool);
leaf!(rel_stats(rel: *mut HostRelOptInfo) -> RelStats);
record!(RelPaths, paths: *mut PgList, partial: *mut PgList);
leaf!(rel_paths(rel: *mut HostRelOptInfo) -> RelPaths);
record!(RootInfo, baserels: *mut PgBitmapset, joins: *mut PgList, classes: *mut PgList, targets: *mut PgNode, having: *mut PgNode, pathkeys: *mut PgList, security: u64, limit: f64, fraction: f64);
impl RootInfo {
    #[inline]
    pub(crate) fn joins_list<'a>(&self) -> PlanList<'a> {
        unsafe { PlanList::from_raw(self.joins.cast()) }
    }
    #[inline]
    pub(crate) fn classes_list<'a>(&self) -> PlanList<'a> {
        unsafe { PlanList::from_raw(self.classes.cast()) }
    }
}
leaf!(root_info(root: *mut HostPlannerInfo) -> RootInfo);
record!(RawIdxInfo, keys: *const i32, expressions: *mut PgList, rel: *mut HostRelOptInfo, predicate: *mut c_void, nkeys: i64, columns: i64, height: i64, oid: u64, relid: u64, am: u64, pages: u64, tablespace: u64, tuples: f64, hypothetical: bool, bitmap: bool, pred_ok: bool);
#[derive(Clone, Copy, Debug)]
pub(crate) struct IdxInfo {
    raw: RawIdxInfo,
    keys: [i32; crate::consts::INDEX_MAX_KEYS],
}
impl core::ops::Deref for IdxInfo {
    type Target = RawIdxInfo;
    fn deref(&self) -> &RawIdxInfo {
        &self.raw
    }
}
impl IdxInfo {
    pub(crate) fn keys(&self) -> &[i32] {
        &self.keys[..(self.columns.max(0) as usize).min(crate::consts::INDEX_MAX_KEYS)]
    }
    pub(crate) fn key_cols(&self) -> &[i32] {
        &self.keys[..(self.nkeys.max(0) as usize).min(crate::consts::INDEX_MAX_KEYS)]
    }
    pub(crate) fn key0(&self) -> i32 {
        self.keys().first().copied().unwrap_or(0)
    }
    #[inline]
    pub(crate) fn expr_list<'a>(&self) -> PlanList<'a> {
        unsafe { PlanList::from_raw(self.expressions.cast()) }
    }
    #[inline]
    pub(crate) fn rel_live<'a>(&self) -> Result<PlanRel<'a>, SiftError> {
        unsafe { sift_pg_base::pg::planner::live(self.rel) }
    }
}
pub(crate) fn idx_info(index: PlanIndex<'_>) -> IdxInfo {
    leaf!(idx_info(index: *mut HostIndexOptInfo) -> RawIdxInfo);
    let raw = idx_info(index.as_ptr().cast());
    let mut keys = [0i32; crate::consts::INDEX_MAX_KEYS];
    let ncols = (raw.columns.max(0) as usize).min(crate::consts::INDEX_MAX_KEYS);
    // SAFETY: PostgreSQL `IndexOptInfo.indexkeys` holds `raw.columns` attribute numbers.
    let src = unsafe { sift_pg_base::guard::opt_slice(raw.keys, ncols) };
    keys[..src.len()].copy_from_slice(src);
    IdxInfo { raw, keys }
}
record!(RangeInfo, rel: *mut HostRelOptInfo, restricts: *mut PgList, kind: i64, rtekind: i64, relkind: i64, max_set: i64, oid: u64, pages: u64, tuples: f64, rows: f64, inherit: bool);
impl RangeInfo {
    #[inline]
    pub(crate) fn restricts_list<'a>(&self) -> PlanList<'a> {
        unsafe { PlanList::from_raw(self.restricts.cast()) }
    }
}
leaf!(range_info(root: *mut HostPlannerInfo, rti: u64) -> RangeInfo);
record!(JoinInfo, min_left: *mut PgBitmapset, left: *mut PgBitmapset, min_right: *mut PgBitmapset, right: *mut PgBitmapset, kind: i64);
leaf!(join_info(join: *mut PgNode) -> JoinInfo);
record!(ClassInfo, members: *mut PgList, families: *mut PgList, has_const: bool, broken: bool);
impl ClassInfo {
    #[inline]
    pub(crate) fn members_list<'a>(&self) -> PlanList<'a> {
        unsafe { PlanList::from_raw(self.members.cast()) }
    }
}
leaf!(class_info(class: *mut PgNode) -> ClassInfo);
record!(MemberInfo, expr: *mut PgNode, datatype: u64, child: bool);
impl MemberInfo {
    #[inline]
    pub(crate) fn expr_node<'a>(&self) -> Option<PlanNode<'a>> {
        unsafe { PlanNode::from_raw(self.expr.cast()) }
    }
}
leaf!(member_info(member: *mut PgNode) -> MemberInfo);
record!(IndexClauseInfo, quals: *mut PgList, column: i64);
impl IndexClauseInfo {
    #[inline]
    pub(crate) fn quals_list<'a>(&self) -> PlanList<'a> {
        unsafe { PlanList::from_raw(self.quals.cast()) }
    }
}
leaf!(index_clause_info(clause: *mut PgNode) -> IndexClauseInfo);
record!(IndexKey, key: i64, relid: u64, oid: u64, family: u64);
leaf!(index_key(root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo, index: *mut HostIndexOptInfo) -> IndexKey);
record!(QualInfo, array: *mut c_void, operator: u64, family: u64, collation: u64, datatype: u64, value: u64, valid: bool, scalar_array: bool);
checked!(qual_info(index: *mut HostIndexOptInfo, qual: *mut PgNode) -> QualInfo);
checked!(compare_values(func: *mut c_void, collation: u64, lhs: u64, rhs: u64) -> i64);
record!(Correlation, cache: i64, value: f64);
checked!(correlation(tuple: *mut c_void) -> Correlation);
guarded!(index_paths(root: *mut HostPlannerInfo, relation: *mut HostRelOptInfo, indexes: *mut PgList) -> *mut PgList);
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
guarded!(clause_cost(root: *mut HostPlannerInfo, relation: *mut c_void, clauses: *mut PgList) -> ClauseCost);
leaf!(any_rows() -> i64);
guarded!(custom_path(rel: *mut HostRelOptInfo, private_data: *mut PgList, flags: u64, count: bool) -> *mut PgNode);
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
leaf!(table_stats(root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo, index: *mut HostIndexOptInfo) -> TableStats);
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
guarded!(replace_paths(relation: *mut HostRelOptInfo, best: *mut PgNode, keyed: *mut PgNode, partial: *mut PgNode));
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
leaf!(join_paths(join: *mut c_void, outer: *mut HostRelOptInfo, inner: *mut HostRelOptInfo) -> JoinPaths);
record!(RelQuery, returning: *mut PgNode, relids: *mut PgBitmapset, rtekind: i64, relkind: i64, kind: i64, command: i64, sample: u64, oid: u64, lateral: u64, inherit: bool, dummy: bool, has_returning: bool, rowmarks: bool);
leaf!(rel_query(root: *mut HostPlannerInfo, relation: *mut HostRelOptInfo, entry: *mut PgNode) -> RelQuery);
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
impl QueryInfo {
    #[inline]
    pub(crate) fn rtable_list<'a>(&self) -> PlanList<'a> {
        unsafe { PlanList::from_raw(self.rtable.cast()) }
    }
    #[inline]
    pub(crate) fn ctes_list<'a>(&self) -> PlanList<'a> {
        unsafe { PlanList::from_raw(self.ctes.cast()) }
    }
}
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
leaf!(arg(call: &HostCallInfo, position: u32) -> u64);
guarded!(unsafe verify(check: *mut c_void, index: &HostRel, seen: *mut c_void, heap: bool));
pub(super) type HeapCheckCallback =
    unsafe extern "C" fn(*mut HostRel, *mut c_void, *mut usize, *mut bool, bool, *mut c_void);
guarded!(
    unsafe heap_check(index: &HostRel, heap: &HostRel, snapshot: &HostSnap, callback: HeapCheckCallback, state: *mut c_void)
);
guarded!(check_options(index: &HostRel, snapshot: *const CSiftDirSnapshot, config: *const c_char, layout: u64));
#[cfg(feature = "testing")]
record!(RawBytesArg, data: *mut c_void, len: u64);
#[cfg(feature = "testing")]
impl RawBytesArg {
    fn bytes(self, _call: &HostCallInfo) -> &[u8] {
        unsafe { sift_pg_base::guard::opt_slice(self.data.cast(), self.len as usize) }
    }
}
#[cfg(feature = "testing")]
pub(crate) fn blob_arg(call_info: &HostCallInfo) -> Result<&[u8], SiftError> {
    guarded!(blob_arg(call_info: &HostCallInfo) -> RawBytesArg);
    let r = blob_arg(call_info)?;
    // SAFETY: detoasted argument bytes stay alive for `call_info`.
    Ok(r.bytes(call_info))
}
#[cfg(feature = "testing")]
pub(crate) fn text_arg(call_info: &HostCallInfo) -> Result<&[u8], SiftError> {
    guarded!(text_arg(call_info: &HostCallInfo) -> RawBytesArg);
    let r = text_arg(call_info)?;
    // SAFETY: detoasted argument bytes stay alive for `call_info`.
    Ok(r.bytes(call_info))
}
#[cfg(feature = "testing")]
record!(PositionArgs, count: i64, value: u64);
#[cfg(feature = "testing")]
leaf!(position_args(call_info: &HostCallInfo) -> PositionArgs);
#[cfg(feature = "testing")]
pub(crate) fn bytea(bytes: &[u8]) -> Result<u64, SiftError> {
    guarded!(bytea(data: *const u8, len: u64) -> u64);
    bytea(bytes.as_ptr(), bytes.len() as u64)
}
#[cfg(feature = "testing")]
pub(crate) fn walk_args(call_info: &HostCallInfo) -> Result<(&[u8], i64, i64, i64, i64), SiftError> {
    record!(RawWalkArgs, data: *mut c_void, a: i64, b: i64, c: i64, d: i64, len: u64);
    guarded!(walk_args(call_info: &HostCallInfo) -> RawWalkArgs);
    let r = walk_args(call_info)?;
    // SAFETY: detoasted argument bytes stay alive for `call_info`.
    Ok((RawBytesArg { data: r.data, len: r.len }.bytes(call_info), r.a, r.b, r.c, r.d))
}
#[cfg(feature = "testing")]
#[derive(Clone, Copy, Debug)]
pub(crate) struct BridgeSearchInput<'a> {
    pub query: &'a [u8],
    pub array: sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::ArrayType>,
    pub limit: i64,
    pub oid: u64,
    pub flags: u64,
}
#[cfg(feature = "testing")]
pub(crate) fn bridge_args(call_info: &HostCallInfo) -> Result<BridgeSearchInput<'_>, SiftError> {
    record!(RawBridgeArgs, query: *mut c_void, array: *mut c_void, limit: i64, oid: u64, len: u64, flags: u64);
    guarded!(bridge_args(call_info: &HostCallInfo) -> RawBridgeArgs);
    let r = bridge_args(call_info)?;
    // SAFETY: detoasted query text stays alive for `call_info`.
    Ok(BridgeSearchInput {
        query: RawBytesArg { data: r.query, len: r.len }.bytes(call_info),
        array: unsafe { sift_pg_base::pg::planner::live(r.array)? },
        limit: r.limit,
        oid: r.oid,
        flags: r.flags,
    })
}
#[cfg(feature = "testing")]
leaf!(read_stats(output: &mut [u64; super::hook_dispatch::READ_COUNTERS], reset: bool) -> ());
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
record!(ScoreOptions, k1: f32, b: f32);
leaf!(score_options(index: &HostRel) -> ScoreOptions);
