crate::agg_plan_hooks! {
    sys_crt_host: SysCrtHostHooks;
    [unsafe extern "C" ] unsafe fn sift_mem_allocset_create_export(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    [unsafe extern "C" ] unsafe fn sift_mem_allocset_exact_create_export(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    [unsafe extern "C" ] unsafe fn sift_cache_adopt(cx: *mut sift_abi::HostMemCtx);
    [unsafe extern "C" ] unsafe fn cache_prog_sift_cache_adopt_in(cx: *mut sift_abi::HostMemCtx, parent: *mut sift_abi::HostMemCtx);
    [unsafe extern "C" ] unsafe fn cache_prog_sift_cache_commit() -> bool;
    [unsafe extern "C" ] unsafe fn sift_cache_create_context(name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    [unsafe extern "C" ] unsafe fn sift_cache_create_context_in(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    [unsafe extern "C" ] unsafe fn sift_cache_resync_context(cx: *mut sift_abi::HostMemCtx);
    [unsafe extern "C" ] unsafe fn cache_prog_sift_cache_room(need: usize) -> bool;
    [unsafe ] unsafe fn sift_r3_host_mcxt_delete(cx: *mut sift_abi::HostMemCtx);
    [unsafe extern "C" ] unsafe fn sift_hybrid_a_accept(run: *mut c_void, key: u64) -> bool;
    [unsafe extern "C" ] unsafe fn sift_hybrid_a_bridge(run: *mut c_void, want_rowloc: bool, plan_recheck: bool) -> *const c_void;
    [unsafe extern "C" ] unsafe fn sift_hybrid_b_chunk(run: *mut c_void, next: hybrid_driver::SiftHybridHitFn, arg: *mut c_void, with_scores: bool) -> bool;
    [unsafe extern "C" ] unsafe fn sift_hybrid_b_chunk_pages(run: *mut c_void, next: hybrid_driver::SiftHybridPageFn, arg: *mut c_void) -> bool;
    [unsafe extern "C" ] unsafe fn sift_hybrid_b_emit(run: *mut c_void, sink: hybrid_driver::SiftHybridSink, sink_arg: *mut c_void);
    [unsafe extern "C" ] unsafe fn sift_hybrid_begin(parent: *mut sift_abi::HostMemCtx, dir: core::ffi::c_int, store: *const c_void, budget_bytes: usize, heap_check: Option<hybrid_driver::SiftHybridHeapCheck>, check_arg: *mut c_void) -> *mut c_void;
    [unsafe extern "C" ] unsafe fn sift_hybrid_end(run: *mut c_void);
    [unsafe extern "C" ] unsafe fn sift_hybrid_set_batch_check(run: *mut c_void, check: Option<hybrid_driver::SiftHybridBatchCheck>);
    [unsafe extern "C" ] unsafe fn sift_hybrid_set_limit(run: *mut c_void, limit: i64);
    [unsafe extern "C" ] unsafe fn sift_default_btree_opclass(type_oid: u32) -> u32;
    [unsafe ] unsafe fn sift_explain_index(es: *mut sift_abi::PgExplainState, indexoid: u32);
    [unsafe extern "C" ] unsafe fn sift_explain_wanted(es: *mut sift_abi::PgExplainState) -> bool;
    [unsafe extern "C" ] unsafe fn sift_mem_alloc(t: *mut engine::CMemTracker, cx: *mut c_void, bytes: usize) -> *mut c_void;
    [unsafe extern "C" ] unsafe fn runtime_ext_sift_mem_allocset_create(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char) -> *mut c_void;
    [unsafe extern "C" ] unsafe fn runtime_ext_sift_mem_allocset_exact_create(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    [unsafe extern "C" ] unsafe fn sift_mem_commit(grant: *mut c_void, cx: *mut sift_abi::HostMemCtx, bytes: usize);
    [unsafe extern "C" ] unsafe fn sift_mem_init(t: *mut engine::CMemTracker, name: *const core::ffi::c_char, parent_cx: *mut sift_abi::HostMemCtx, create_child: bool, cls: core::ffi::c_int, np: core::ffi::c_int, no: core::ffi::c_int);
    [extern "C" ] safe fn sift_shm_mem_pressure(extra: usize) -> core::ffi::c_int;
    [unsafe ] unsafe fn sift_shm_host_dsa_detach(area: *mut sift_abi::PgDsaArea);
    [unsafe extern "C" ] unsafe fn sift_api_check_desc(desc: *mut c_void, types: *const u32, nmin: core::ffi::c_int, ncols: core::ffi::c_int);
    [unsafe extern "C" ] unsafe fn sift_argext_aggref_dir(a: *const c_void) -> core::ffi::c_int;
    [unsafe ] unsafe fn sift_json_build_object_calls(q: *mut c_void) -> bool;
    [unsafe extern "C" ] unsafe fn sift_may_inspect_rel(rel: u32) -> bool;
    [unsafe extern "C" ] unsafe fn sift_store_bool_qual(clause: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode;
    [unsafe extern "C" ] unsafe fn sift_store_caps_intersect(a: *const c_void, b: *const c_void, cx: *mut c_void) -> *const c_void;
    [unsafe extern "C" ] unsafe fn sift_store_ops_for_oid(relid: u32, is_table: bool) -> *const c_void;
    [unsafe extern "C" ] unsafe fn sift_store_ops_require(relid: u32, is_table: bool) -> *const c_void;
    [unsafe extern "C" ] unsafe fn sift_store_order_ops(relid: u32, is_table: bool) -> *const c_void;
    [unsafe extern "C" ] unsafe fn sift_store_table_operand_exact(coltype: u32, scale: core::ffi::c_int, operand: *const sift_abi::PgNode, eq: bool) -> bool;
    [unsafe extern "C" ] unsafe fn sift_store_table_qual(t: *const c_void, clause: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode;
    [unsafe extern "C" ] unsafe fn sift_worker_subject(index: *mut sift_abi::HostRel) -> *mut core::ffi::c_char;
}
use core::ffi::c_void;
use sift_pg_agg_abi::sys::hybrid_driver;
use sift_pg_base::abi::engine;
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
        return Ok(FastChildrenIter {
            fast: sift_host::StackVec::new(),
            idx: 0,
            slow: None,
        });
    }
    if kind == 0 {
        let ptr = node as usize as *mut c_void;
        if skip_const_list
            && crate::plan::host::client::node_tags(ptr, false).1 == 46
            && crate::plan::host::pg::ast_const_list(ptr) != 0
        {
            return Ok(FastChildrenIter {
                fast: sift_host::StackVec::new(),
                idx: 0,
                slow: None,
            });
        }
        let mut fast = sift_host::StackVec::new();
        if crate::plan::host::client::try_expr_children_fast(ptr, false, &mut fast) {
            return Ok(FastChildrenIter {
                fast,
                idx: 0,
                slow: None,
            });
        }
    }
    Ok(FastChildrenIter {
        fast: sift_host::StackVec::new(),
        idx: 0,
        slow: Some(sift_pg_core::sys::crt::host_cb::pg_children_iter(
            node,
            kind,
            flags,
            skip_const_list,
        )?),
    })
}
