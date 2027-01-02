use sift_abi::PgNode;
use sift_abi::handles::SiftStoreSchema;
crate::agg_plan_hooks! {
    sys_crt_host: SysCrtHostHooks;
    [unsafe extern "C" ] unsafe fn sift_mem_allocset_create_export(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    [unsafe extern "C" ] unsafe fn sift_mem_allocset_exact_create_export(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    [unsafe ] unsafe fn cache_adopt(cx: *mut sift_abi::HostMemCtx) -> Result<(), sift_host::SiftError>;
    [unsafe extern "C" ] unsafe fn cache_prog_sift_cache_adopt_in(cx: *mut sift_abi::HostMemCtx, parent: *mut sift_abi::HostMemCtx);
    [unsafe extern "C" ] unsafe fn cache_prog_sift_cache_commit() -> bool;
    [unsafe extern "C" ] unsafe fn sift_cache_create_context(name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    [unsafe extern "C" ] unsafe fn sift_cache_create_context_in(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    [unsafe extern "C" ] unsafe fn sift_cache_resync_context(cx: *mut sift_abi::HostMemCtx);
    [unsafe extern "C" ] unsafe fn cache_prog_sift_cache_room(need: usize) -> bool;
    [unsafe ] unsafe fn sift_r3_host_mcxt_delete(cx: *mut sift_abi::HostMemCtx);
    [unsafe ] unsafe fn hybrid_a_accept(run: *mut sift_abi::handles::SiftHybridRun, key: u64) -> Result<bool, sift_host::SiftError>;
    [unsafe ] unsafe fn hybrid_a_bridge(run: *mut sift_abi::handles::SiftHybridRun, want_rowloc: bool, plan_recheck: bool) -> Result<*const sift_abi::handles::SiftTidBridge, sift_host::SiftError>;
    [unsafe ] unsafe fn sift_hybrid_b_chunk(run: *mut sift_abi::handles::SiftHybridRun, next: sift_pg_agg_abi::sys::hybrid_driver::SiftHybridHitFn, arg: *mut core::ffi::c_void, with_scores: bool) -> bool;
    [unsafe ] unsafe fn sift_hybrid_b_chunk_pages(run: *mut sift_abi::handles::SiftHybridRun, next: sift_pg_agg_abi::sys::hybrid_driver::SiftHybridPageFn, arg: *mut core::ffi::c_void) -> bool;
    [unsafe ] unsafe fn sift_hybrid_b_emit(run: *mut sift_abi::handles::SiftHybridRun, sink: sift_pg_agg_abi::sys::hybrid_driver::SiftHybridSink, sink_arg: *mut core::ffi::c_void);
    [unsafe ] unsafe fn sift_hybrid_begin(parent: *mut sift_abi::HostMemCtx, dir: core::ffi::c_int, store: *const core::ffi::c_void, budget_bytes: usize, heap_check: Option<sift_pg_agg_abi::sys::hybrid_driver::SiftHybridHeapCheck>, check_arg: *mut core::ffi::c_void) -> *mut sift_abi::handles::SiftHybridRun;
    [unsafe ] unsafe fn hybrid_end(run: *mut sift_abi::handles::SiftHybridRun) -> Result<(), sift_host::SiftError>;
    [unsafe ] unsafe fn sift_hybrid_set_batch_check(run: *mut core::ffi::c_void, check: Option<sift_pg_agg_abi::sys::hybrid_driver::SiftHybridBatchCheck>);
    [unsafe ] unsafe fn sift_hybrid_set_limit(run: *mut core::ffi::c_void, limit: i64);
    [] safe fn default_btree_opclass(type_oid: u32) -> Result<u32, sift_host::SiftError>;
    [unsafe ] unsafe fn explain_index(es: *mut sift_abi::PgExplainState, indexoid: u32) -> Result<(), sift_host::SiftError>;
    [unsafe extern "C" ] unsafe fn sift_explain_wanted(es: *mut sift_abi::PgExplainState) -> bool;
    [unsafe extern "C" ] unsafe fn sift_mem_alloc(t: *mut sift_pg_base::abi::engine::CMemTracker, cx: *mut sift_abi::HostMemCtx, bytes: usize) -> *mut core::ffi::c_void;
    [unsafe extern "C" ] unsafe fn runtime_ext_sift_mem_allocset_create(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    [unsafe extern "C" ] unsafe fn runtime_ext_sift_mem_allocset_exact_create(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    [unsafe ] unsafe fn sift_mem_commit(grant: *mut core::ffi::c_void, cx: *mut sift_abi::HostMemCtx, bytes: usize);
    [unsafe ] unsafe fn mem_init(t: *mut sift_pg_base::abi::engine::CMemTracker, name: *const core::ffi::c_char, parent_cx: *mut sift_abi::HostMemCtx, create_child: bool, cls: core::ffi::c_int, np: core::ffi::c_int, no: core::ffi::c_int) -> Result<(), sift_host::SiftError>;
    [extern "C" ] safe fn sift_shm_mem_pressure(extra: usize) -> core::ffi::c_int;
    [unsafe extern "C" ] unsafe fn sift_api_check_desc(desc: *mut sift_abi::PgTupleDesc, types: *const u32, nmin: core::ffi::c_int, ncols: core::ffi::c_int);
    [] safe fn argext_aggref_dir(a: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Aggref>) -> Result<core::ffi::c_int, sift_host::SiftError>;
    [unsafe ] unsafe fn sift_json_build_object_calls(q: *mut sift_pg_sys::pg::Query) -> bool;
    [unsafe extern "C" ] unsafe fn sift_may_inspect_rel(rel: u32) -> bool;
    [unsafe ] unsafe fn store_bool_qual(clause: *mut PgNode) -> Result<*mut PgNode, sift_host::SiftError>;
    [unsafe ] unsafe fn store_caps_intersect(a: *const core::ffi::c_void, b: *const core::ffi::c_void, cx: *mut sift_abi::HostMemCtx) -> Result<*const core::ffi::c_void, sift_host::SiftError>;
    [] safe fn store_ops_for_oid(relid: u32, is_table: bool) -> Result<*const sift_abi::handles::SiftStoreOps, sift_host::SiftError>;
    [unsafe ] unsafe fn sift_store_ops_require(relid: u32, is_table: bool) -> *const sift_abi::handles::SiftStoreOps;
    [] safe fn store_order_ops(relid: u32, is_table: bool) -> Result<*const sift_pg_agg_exec::abi::win_topn::CSiftOrderOps, sift_host::SiftError>;
    [unsafe ] unsafe fn store_table_operand_exact(coltype: u32, scale: core::ffi::c_int, operand: *const PgNode, eq: bool) -> Result<bool, sift_host::SiftError>;
    [unsafe ] unsafe fn store_table_qual(t: *const SiftStoreSchema, clause: *mut PgNode) -> Result<*mut PgNode, sift_host::SiftError>;
    [unsafe] unsafe fn sift_worker_subject(index: *mut sift_abi::HostRel) -> *mut core::ffi::c_char;
    [extern "C"] safe fn sift_col_plan_begin() -> bool;
    [] safe fn sift_col_plan_end(active: bool);
}
pub use sift_pg_core::sys::crt::host_cb::{pg_children, pg_node_list};

#[derive(Debug)]
pub struct FastChildrenIter {
    fast: sift_host::StackVec<u64, 16>,
    idx: usize,
    slow: Option<sift_pg_core::sys::crt::host_cb::PgChildrenIter>,
}

impl Iterator for FastChildrenIter {
    type Item = u64;

    #[inline(always)]
    fn next(&mut self) -> Option<u64> {
        if let Some(slow) = self.slow.as_mut() {
            return slow.next();
        }
        let item = self.fast.as_slice().get(self.idx).copied()?;
        self.idx += 1;
        Some(item)
    }

    #[inline(always)]
    fn size_hint(&self) -> (usize, Option<usize>) {
        if let Some(slow) = self.slow.as_ref() {
            return slow.size_hint();
        }
        let rem = self.fast.len() - self.idx;
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for FastChildrenIter {}

pub fn pg_children_iter(
    node: u64,
    kind: i32,
    flags: i32,
    skip_const_list: bool,
) -> Result<FastChildrenIter, sift_host::SiftError> {
    if node == 0 {
        return Ok(FastChildrenIter { fast: sift_host::StackVec::new(), idx: 0, slow: None });
    }
    if kind == 0 {
        let ptr = crate::pg::node_ptr(node);
        if skip_const_list
            && crate::plan::host::client::node_tags(ptr, false).1 == 46
            && crate::plan::host::rewrite::throwing::is_const_list(crate::pg::planner_node(&ptr.cast()))
        {
            return Ok(FastChildrenIter { fast: sift_host::StackVec::new(), idx: 0, slow: None });
        }
        let mut fast = sift_host::StackVec::new();
        if crate::plan::host::client::try_expr_children_fast(ptr, false, &mut fast) {
            return Ok(FastChildrenIter { fast, idx: 0, slow: None });
        }
    }
    Ok(FastChildrenIter {
        fast: sift_host::StackVec::new(),
        idx: 0,
        slow: Some(sift_pg_core::sys::crt::host_cb::pg_children_iter(node, kind, flags, skip_const_list)?),
    })
}
