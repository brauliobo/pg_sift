//! Hooks into `sift-ffi`: sys crt host.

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
    [unsafe extern "C" ] unsafe fn sift_hybrid_a_accept(run: *mut core::ffi::c_void, key: u64) -> bool;
    [unsafe extern "C" ] unsafe fn sift_hybrid_a_bridge(run: *mut core::ffi::c_void, want_rowloc: bool, plan_recheck: bool) -> *const core::ffi::c_void;
    [unsafe extern "C" ] unsafe fn sift_hybrid_b_chunk(run: *mut core::ffi::c_void, next: sift_pg_agg_abi::sys_crt_host_hybrid_driver::SiftHybridHitFn, arg: *mut core::ffi::c_void, with_scores: bool) -> bool;
    [unsafe extern "C" ] unsafe fn sift_hybrid_b_chunk_pages(run: *mut core::ffi::c_void, next: sift_pg_agg_abi::sys_crt_host_hybrid_driver::SiftHybridPageFn, arg: *mut core::ffi::c_void) -> bool;
    [unsafe extern "C" ] unsafe fn sift_hybrid_b_emit(run: *mut core::ffi::c_void, sink: sift_pg_agg_abi::sys_crt_host_hybrid_driver::SiftHybridSink, sink_arg: *mut core::ffi::c_void);
    [unsafe extern "C" ] unsafe fn sift_hybrid_begin(parent: *mut sift_abi::HostMemCtx, dir: core::ffi::c_int, store: *const core::ffi::c_void, budget_bytes: usize, heap_check: Option<sift_pg_agg_abi::sys_crt_host_hybrid_driver::SiftHybridHeapCheck>, check_arg: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    [unsafe extern "C" ] unsafe fn sift_hybrid_end(run: *mut core::ffi::c_void);
    [unsafe extern "C" ] unsafe fn sift_hybrid_set_batch_check(run: *mut core::ffi::c_void, check: Option<sift_pg_agg_abi::sys_crt_host_hybrid_driver::SiftHybridBatchCheck>);
    [unsafe extern "C" ] unsafe fn sift_hybrid_set_limit(run: *mut core::ffi::c_void, limit: i64);
    [unsafe extern "C" ] unsafe fn sift_default_btree_opclass(type_oid: u32) -> u32;
    [unsafe ] unsafe fn sift_explain_index(es: *mut sift_abi::PgExplainState, indexoid: u32);
    [unsafe extern "C" ] unsafe fn sift_explain_wanted(es: *mut sift_abi::PgExplainState) -> bool;
    [unsafe extern "C" ] unsafe fn sift_mem_alloc(t: *mut sift_pg_base::abi::engine::CMemTracker, cx: *mut core::ffi::c_void, bytes: usize) -> *mut core::ffi::c_void;
    [unsafe extern "C" ] unsafe fn runtime_ext_sift_mem_allocset_create(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char) -> *mut core::ffi::c_void;
    [unsafe extern "C" ] unsafe fn runtime_ext_sift_mem_allocset_exact_create(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    [unsafe extern "C" ] unsafe fn sift_mem_commit(grant: *mut core::ffi::c_void, cx: *mut sift_abi::HostMemCtx, bytes: usize);
    [unsafe extern "C" ] unsafe fn sift_mem_init(t: *mut sift_pg_base::abi::engine::CMemTracker, name: *const core::ffi::c_char, parent_cx: *mut sift_abi::HostMemCtx, create_child: bool, cls: core::ffi::c_int, np: core::ffi::c_int, no: core::ffi::c_int);
    [extern "C" ] safe fn sift_shm_mem_pressure(extra: usize) -> core::ffi::c_int;
    [unsafe ] unsafe fn sift_shm_host_dsa_detach(area: *mut sift_abi::PgDsaArea);
    [unsafe extern "C" ] unsafe fn sift_api_check_desc(desc: *mut core::ffi::c_void, types: *const u32, nmin: core::ffi::c_int, ncols: core::ffi::c_int);
    [unsafe extern "C" ] unsafe fn sift_argext_aggref_dir(a: *const core::ffi::c_void) -> core::ffi::c_int;
    [unsafe ] unsafe fn sift_json_build_object_calls(q: *mut core::ffi::c_void) -> bool;
    [unsafe extern "C" ] unsafe fn sift_may_inspect_rel(rel: u32) -> bool;
    [unsafe extern "C" ] unsafe fn sift_store_bool_qual(clause: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode;
    [unsafe extern "C" ] unsafe fn sift_store_caps_intersect(a: *const core::ffi::c_void, b: *const core::ffi::c_void, cx: *mut core::ffi::c_void) -> *const core::ffi::c_void;
    [unsafe extern "C" ] unsafe fn sift_store_ops_for_oid(relid: u32, is_table: bool) -> *const core::ffi::c_void;
    [unsafe extern "C" ] unsafe fn sift_store_ops_require(relid: u32, is_table: bool) -> *const core::ffi::c_void;
    [unsafe extern "C" ] unsafe fn sift_store_order_ops(relid: u32, is_table: bool) -> *const core::ffi::c_void;
    [unsafe extern "C" ] unsafe fn sift_store_table_operand_exact(coltype: u32, scale: core::ffi::c_int, operand: *const sift_abi::PgNode, eq: bool) -> bool;
    [unsafe extern "C" ] unsafe fn sift_store_table_qual(t: *const core::ffi::c_void, clause: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode;
    [unsafe extern "C" ] unsafe fn sift_worker_subject(index: *mut sift_abi::HostRel) -> *mut core::ffi::c_char;
}
pub use sift_pg_core::sys::crt::host_cb::{
    pg_bool, pg_children, pg_children_iter, pg_i64, pg_node_list,
};
