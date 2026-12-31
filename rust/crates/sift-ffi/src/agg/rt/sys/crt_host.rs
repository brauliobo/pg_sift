use sift_pg_agg_plan::hooks::SysCrtHostHooks;
use sift_pg_base::pg::pg_try_call;
/// A function of the runtime that raises, as one that returns the error.
macro_rules! guarded {
    (|$($arg:ident),*| $call:expr) => {
        |$($arg),*| unsafe { pg_try_call(|| $call) }
    };
}
pub(super) use guarded;
pub const SYS_CRT_HOST: SysCrtHostHooks = SysCrtHostHooks {
    sift_mem_allocset_create_export: crate::sys::crt::host::runtime_ext::sift_mem_allocset_create,
    sift_mem_allocset_exact_create_export: crate::sys::crt::host::runtime_ext::sift_mem_allocset_exact_create,
    cache_adopt: guarded!(|cx| crate::sys::crt::host::cache_prog::sift_cache_adopt(cx)),
    cache_prog_sift_cache_adopt_in: crate::sys::crt::host::cache_prog::sift_cache_adopt_in,
    cache_prog_sift_cache_commit: crate::sys::crt::host::cache_prog::sift_cache_commit,
    sift_cache_create_context: crate::sys::crt::host::cache_prog::sift_cache_create_context,
    sift_cache_create_context_in: crate::sys::crt::host::cache_prog::sift_cache_create_context_in,
    sift_cache_resync_context: crate::sys::crt::host::cache_prog::sift_cache_resync_context,
    cache_prog_sift_cache_room: crate::sys::crt::host::cache_prog::sift_cache_room,
    sift_r3_host_mcxt_delete: crate::sys::crt::host::cache_prog::sift_r3_host_mcxt_delete,
    hybrid_a_accept: |run, key| unsafe { crate::sys::crt::host::hybrid_driver::hybrid_a_accept(run.cast(), key) },
    hybrid_a_bridge: |run, want_rowloc, plan_recheck| unsafe {
        Ok(crate::sys::crt::host::hybrid_driver::hybrid_a_bridge(run.cast(), want_rowloc, plan_recheck)?.cast())
    },
    sift_hybrid_b_chunk: {
        unsafe extern "C" fn sift_hybrid_b_chunk(
            a0: *mut sift_abi::handles::SiftHybridRun,
            a1: sift_pg_agg_abi::sys::hybrid_driver::SiftHybridHitFn,
            a2: *mut core::ffi::c_void,
            a3: bool,
        ) -> bool {
            unsafe { crate::sys::crt::host::hybrid_driver::sift_hybrid_b_chunk(a0.cast(), a1, a2, a3) }
        }
        sift_hybrid_b_chunk
    },
    sift_hybrid_b_chunk_pages: {
        unsafe extern "C" fn sift_hybrid_b_chunk_pages(
            a0: *mut sift_abi::handles::SiftHybridRun,
            a1: sift_pg_agg_abi::sys::hybrid_driver::SiftHybridPageFn,
            a2: *mut core::ffi::c_void,
        ) -> bool {
            unsafe { crate::sys::crt::host::hybrid_driver::sift_hybrid_b_chunk_pages(a0.cast(), a1, a2) }
        }
        sift_hybrid_b_chunk_pages
    },
    sift_hybrid_b_emit: {
        unsafe extern "C" fn sift_hybrid_b_emit(
            a0: *mut sift_abi::handles::SiftHybridRun,
            a1: sift_pg_agg_abi::sys::hybrid_driver::SiftHybridSink,
            a2: *mut core::ffi::c_void,
        ) {
            unsafe { crate::sys::crt::host::hybrid_driver::sift_hybrid_b_emit(a0.cast(), a1, a2) }
        }
        sift_hybrid_b_emit
    },
    sift_hybrid_begin: {
        unsafe extern "C" fn sift_hybrid_begin(
            a0: *mut sift_abi::HostMemCtx,
            a1: core::ffi::c_int,
            a2: *const core::ffi::c_void,
            a3: usize,
            a4: Option<sift_pg_agg_abi::sys::hybrid_driver::SiftHybridHeapCheck>,
            a5: *mut core::ffi::c_void,
        ) -> *mut sift_abi::handles::SiftHybridRun {
            unsafe { crate::sys::crt::host::hybrid_driver::sift_hybrid_begin(a0, a1, a2.cast(), a3, a4, a5).cast() }
        }
        sift_hybrid_begin
    },
    hybrid_end: guarded!(|run| crate::sys::crt::host::hybrid_driver::sift_hybrid_end(run.cast())),
    sift_hybrid_set_batch_check: {
        unsafe extern "C" fn sift_hybrid_set_batch_check(
            a0: *mut core::ffi::c_void,
            a1: Option<sift_pg_agg_abi::sys::hybrid_driver::SiftHybridBatchCheck>,
        ) {
            unsafe { crate::sys::crt::host::hybrid_driver::sift_hybrid_set_batch_check(a0.cast(), a1) }
        }
        sift_hybrid_set_batch_check
    },
    sift_hybrid_set_limit: {
        unsafe extern "C" fn sift_hybrid_set_limit(a0: *mut core::ffi::c_void, a1: i64) {
            unsafe { crate::sys::crt::host::hybrid_driver::sift_hybrid_set_limit(a0.cast(), a1) }
        }
        sift_hybrid_set_limit
    },
    default_btree_opclass: guarded!(|oid| crate::sys::crt::host::misc::sift_default_btree_opclass(oid)),
    explain_index: guarded!(|es, oid| crate::sys::crt::host::misc::sift_explain_index(es, oid)),
    sift_explain_wanted: crate::sys::crt::host::misc::sift_explain_wanted,
    sift_mem_alloc: crate::sys::crt::host::runtime_ext::sift_mem_alloc,
    runtime_ext_sift_mem_allocset_create: crate::sys::crt::host::runtime_ext::sift_mem_allocset_create,
    runtime_ext_sift_mem_allocset_exact_create: crate::sys::crt::host::runtime_ext::sift_mem_allocset_exact_create,
    sift_mem_commit: {
        unsafe extern "C" fn sift_mem_commit(a0: *mut core::ffi::c_void, a1: *mut sift_abi::HostMemCtx, a2: usize) {
            unsafe { crate::sys::crt::host::runtime_ext::sift_mem_commit(a0.cast(), a1, a2) }
        }
        sift_mem_commit
    },
    mem_init: guarded!(|t, name, parent, child, cls, np, no| crate::sys::crt::host::runtime_ext::sift_mem_init(
        t, name, parent, child, cls, np, no
    )),
    sift_shm_mem_pressure: crate::sys::crt::host::shm_budget::sift_shm_mem_pressure,
    sift_api_check_desc: crate::sys::crt::host::sql::sift_api_check_desc,
    argext_aggref_dir: crate::sys::crt::host::sql_inspect::argext_aggref_dir,
    sift_json_build_object_calls: |a0| unsafe {
        crate::sys::crt::host::sql_inspect::sift_json_build_object_calls(a0.cast())
    },
    sift_may_inspect_rel: crate::sys::crt::host::sql_inspect::sift_may_inspect_rel,
    store_bool_qual: crate::sys::crt::host::store::store_bool_qual,
    store_caps_intersect: |a, b, cx| unsafe {
        Ok(crate::sys::csys::store::sift_rs_store_caps_intersect(a.cast(), b.cast(), cx)?.cast())
    },
    store_ops_for_oid: guarded!(
        |oid, is_table| crate::sys::crt::host::store::sift_store_ops_for_oid(oid, is_table).cast()
    ),
    sift_store_ops_require: {
        unsafe extern "C" fn sift_store_ops_require(a0: u32, a1: bool) -> *const sift_abi::handles::SiftStoreOps {
            unsafe { crate::sys::crt::host::store::sift_store_ops_require(a0, a1).cast() }
        }
        sift_store_ops_require
    },
    store_order_ops: guarded!(|oid, is_table| crate::sys::crt::host::store::sift_store_order_ops(oid, is_table).cast()),
    store_table_operand_exact: crate::sys::csys::store_qual::sift_rs_store_table_operand_exact,
    store_table_qual: guarded!(|schema, clause| crate::sys::crt::host::store::sift_store_table_qual(schema, clause)),
    sift_worker_subject: crate::sys::crt::host::worker_par::sift_worker_subject,
};
