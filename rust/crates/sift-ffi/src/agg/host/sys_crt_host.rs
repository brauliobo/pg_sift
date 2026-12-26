//! `sift-ffi` targets of the aggregate planner's host table: sys crt host.

use sift_pg_agg_plan::hooks::SysCrtHostHooks;

pub const SYS_CRT_HOST: SysCrtHostHooks = SysCrtHostHooks {
    sift_mem_allocset_create_export: {
        unsafe extern "C" fn sift_mem_allocset_create_export(
            a0: *mut sift_abi::HostMemCtx,
            a1: *const core::ffi::c_char,
        ) -> *mut sift_abi::HostMemCtx {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::sys::crt::host::runtime_ext::sift_mem_allocset_create(a0.cast(), a1.cast())
                    .cast()
            }
        }
        sift_mem_allocset_create_export
    },
    sift_mem_allocset_exact_create_export: {
        unsafe extern "C" fn sift_mem_allocset_exact_create_export(
            a0: *mut sift_abi::HostMemCtx,
            a1: *const core::ffi::c_char,
        ) -> *mut sift_abi::HostMemCtx {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::sys::crt::host::runtime_ext::sift_mem_allocset_exact_create(
                    a0.cast(),
                    a1.cast(),
                )
                .cast()
            }
        }
        sift_mem_allocset_exact_create_export
    },
    sift_cache_adopt: crate::sys::crt::host::cache_prog::sift_cache_adopt,
    cache_prog_sift_cache_adopt_in: crate::sys::crt::host::cache_prog::sift_cache_adopt_in,
    cache_prog_sift_cache_commit: crate::sys::crt::host::cache_prog::sift_cache_commit,
    sift_cache_create_context: crate::sys::crt::host::cache_prog::sift_cache_create_context,
    sift_cache_create_context_in: crate::sys::crt::host::cache_prog::sift_cache_create_context_in,
    sift_cache_resync_context: crate::sys::crt::host::cache_prog::sift_cache_resync_context,
    cache_prog_sift_cache_room: crate::sys::crt::host::cache_prog::sift_cache_room,
    sift_r3_host_mcxt_delete: crate::sys::crt::host::cache_prog::sift_r3_host_mcxt_delete,
    sift_hybrid_a_accept: {
        unsafe extern "C" fn sift_hybrid_a_accept(a0: *mut core::ffi::c_void, a1: u64) -> bool {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::crt::host::hybrid_driver::sift_hybrid_a_accept(a0.cast(), a1) }
        }
        sift_hybrid_a_accept
    },
    sift_hybrid_a_bridge: {
        unsafe extern "C" fn sift_hybrid_a_bridge(
            a0: *mut core::ffi::c_void,
            a1: bool,
            a2: bool,
        ) -> *const core::ffi::c_void {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::sys::crt::host::hybrid_driver::sift_hybrid_a_bridge(a0.cast(), a1, a2).cast()
            }
        }
        sift_hybrid_a_bridge
    },
    sift_hybrid_b_chunk: {
        unsafe extern "C" fn sift_hybrid_b_chunk(
            a0: *mut core::ffi::c_void,
            a1: sift_pg_agg_abi::sys_crt_host_hybrid_driver::SiftHybridHitFn,
            a2: *mut core::ffi::c_void,
            a3: bool,
        ) -> bool {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::sys::crt::host::hybrid_driver::sift_hybrid_b_chunk(a0.cast(), a1, a2, a3)
            }
        }
        sift_hybrid_b_chunk
    },
    sift_hybrid_b_chunk_pages: {
        unsafe extern "C" fn sift_hybrid_b_chunk_pages(
            a0: *mut core::ffi::c_void,
            a1: sift_pg_agg_abi::sys_crt_host_hybrid_driver::SiftHybridPageFn,
            a2: *mut core::ffi::c_void,
        ) -> bool {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::sys::crt::host::hybrid_driver::sift_hybrid_b_chunk_pages(a0.cast(), a1, a2)
            }
        }
        sift_hybrid_b_chunk_pages
    },
    sift_hybrid_b_emit: {
        unsafe extern "C" fn sift_hybrid_b_emit(
            a0: *mut core::ffi::c_void,
            a1: sift_pg_agg_abi::sys_crt_host_hybrid_driver::SiftHybridSink,
            a2: *mut core::ffi::c_void,
        ) {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::crt::host::hybrid_driver::sift_hybrid_b_emit(a0.cast(), a1, a2) }
        }
        sift_hybrid_b_emit
    },
    sift_hybrid_begin: {
        unsafe extern "C" fn sift_hybrid_begin(
            a0: *mut core::ffi::c_void,
            a1: core::ffi::c_int,
            a2: *const core::ffi::c_void,
            a3: usize,
            a4: Option<sift_pg_agg_abi::sys_crt_host_hybrid_driver::SiftHybridHeapCheck>,
            a5: *mut core::ffi::c_void,
        ) -> *mut core::ffi::c_void {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::sys::crt::host::hybrid_driver::sift_hybrid_begin(
                    a0,
                    a1,
                    a2.cast(),
                    a3,
                    a4,
                    a5,
                )
                .cast()
            }
        }
        sift_hybrid_begin
    },
    sift_hybrid_end: {
        unsafe extern "C" fn sift_hybrid_end(a0: *mut core::ffi::c_void) {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::crt::host::hybrid_driver::sift_hybrid_end(a0.cast()) }
        }
        sift_hybrid_end
    },
    sift_hybrid_set_batch_check: {
        unsafe extern "C" fn sift_hybrid_set_batch_check(
            a0: *mut core::ffi::c_void,
            a1: Option<sift_pg_agg_abi::sys_crt_host_hybrid_driver::SiftHybridBatchCheck>,
        ) {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::sys::crt::host::hybrid_driver::sift_hybrid_set_batch_check(a0.cast(), a1)
            }
        }
        sift_hybrid_set_batch_check
    },
    sift_hybrid_set_limit: {
        unsafe extern "C" fn sift_hybrid_set_limit(a0: *mut core::ffi::c_void, a1: i64) {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::crt::host::hybrid_driver::sift_hybrid_set_limit(a0.cast(), a1) }
        }
        sift_hybrid_set_limit
    },
    sift_default_btree_opclass: crate::sys::crt::host::misc_host::sift_default_btree_opclass,
    sift_explain_index: crate::sys::crt::host::misc_host::sift_explain_index,
    sift_explain_wanted: crate::sys::crt::host::misc_host::sift_explain_wanted,
    sift_mem_alloc: crate::sys::crt::host::runtime_ext::sift_mem_alloc,
    runtime_ext_sift_mem_allocset_create:
        crate::sys::crt::host::runtime_ext::sift_mem_allocset_create,
    runtime_ext_sift_mem_allocset_exact_create:
        crate::sys::crt::host::runtime_ext::sift_mem_allocset_exact_create,
    sift_mem_commit: {
        unsafe extern "C" fn sift_mem_commit(
            a0: *mut core::ffi::c_void,
            a1: *mut core::ffi::c_void,
            a2: usize,
        ) {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::crt::host::runtime_ext::sift_mem_commit(a0.cast(), a1, a2) }
        }
        sift_mem_commit
    },
    sift_mem_init: crate::sys::crt::host::runtime_ext::sift_mem_init,
    sift_shm_mem_pressure: crate::sys::crt::host::shm_budget_host::sift_shm_mem_pressure,
    sift_shm_host_dsa_detach: crate::sys::crt::host::shm_host::sift_shm_host_dsa_detach,
    sift_api_check_desc: crate::sys::crt::host::sql_host::sift_api_check_desc,
    sift_argext_aggref_dir: crate::sys::crt::host::sql_misc::sift_argext_aggref_dir,
    sift_json_build_object_calls: crate::sys::crt::host::sql_misc::sift_json_build_object_calls,
    sift_may_inspect_rel: crate::sys::crt::host::sql_misc::sift_may_inspect_rel,
    sift_store_bool_qual: crate::sys::crt::host::store_host::sift_store_bool_qual,
    sift_store_caps_intersect: {
        unsafe extern "C" fn sift_store_caps_intersect(
            a0: *const core::ffi::c_void,
            a1: *const core::ffi::c_void,
            a2: *mut core::ffi::c_void,
        ) -> *const core::ffi::c_void {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::sys::crt::host::store_host::sift_store_caps_intersect(
                    a0.cast(),
                    a1.cast(),
                    a2,
                )
                .cast()
            }
        }
        sift_store_caps_intersect
    },
    sift_store_ops_for_oid: {
        unsafe extern "C" fn sift_store_ops_for_oid(a0: u32, a1: bool) -> *const core::ffi::c_void {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::crt::host::store_host::sift_store_ops_for_oid(a0, a1).cast() }
        }
        sift_store_ops_for_oid
    },
    sift_store_ops_require: {
        unsafe extern "C" fn sift_store_ops_require(a0: u32, a1: bool) -> *const core::ffi::c_void {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::crt::host::store_host::sift_store_ops_require(a0, a1).cast() }
        }
        sift_store_ops_require
    },
    sift_store_order_ops: {
        unsafe extern "C" fn sift_store_order_ops(a0: u32, a1: bool) -> *const core::ffi::c_void {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::crt::host::store_host::sift_store_order_ops(a0, a1).cast() }
        }
        sift_store_order_ops
    },
    sift_store_table_operand_exact:
        crate::sys::crt::host::store_host::sift_store_table_operand_exact,
    sift_store_table_qual: crate::sys::crt::host::store_host::sift_store_table_qual,
    sift_worker_subject: crate::sys::crt::host::worker_par::sift_worker_subject,
    pg_bool: crate::sys::crt::host_cb::pg_bool,
    pg_children: crate::sys::crt::host_cb::pg_children,
    pg_i64: crate::sys::crt::host_cb::pg_i64,
    pg_op: crate::sys::crt::host_cb::pg_op,
    pg_slice: crate::sys::crt::host_cb::pg_slice,
};
