//! sys targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::SysHooks;

pub const SYS: SysHooks = SysHooks {
    #[cfg(feature = "host-pg")]
    sift_cache_register: crate::sys::crt::cachebudget_evict::sift_cache_register,
    #[cfg(feature = "host-pg")]
    sift_cache_tick: crate::sys::crt::cachebudget_evict::sift_cache_tick,
    #[cfg(feature = "host-pg")]
    sift_cache_delete_context: crate::sys::crt::cachebudget_ops::sift_cache_delete_context,
    #[cfg(feature = "host-pg")]
    sift_xact_callback: crate::sys::crt::dispatch::sift_xact_callback,
    #[cfg(feature = "host-pg")]
    sift_xact_touch: crate::sys::crt::dispatch::sift_xact_touch,
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_errctx_pop: |a0| unsafe { crate::sys::crt::errctx_extlock::sift_errctx_pop(a0.cast()) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_errctx_push: |a0, a1| unsafe { crate::sys::crt::errctx_extlock::sift_errctx_push(a0.cast(), a1) },
    #[cfg(feature = "host-pg")]
    sift_explain_begin: crate::sys::crt::explain_json::sift_explain_begin,
    #[cfg(feature = "host-pg")]
    sift_explain_end: crate::sys::crt::explain_json::sift_explain_end,
    #[cfg(feature = "host-pg")]
    sift_explain_int: crate::sys::crt::explain_json::sift_explain_int,
    #[cfg(feature = "host-pg")]
    gensort_begin: crate::sys::crt::gen_sort::gensort_begin,
    #[cfg(feature = "host-pg")]
    gensort_drain: crate::sys::crt::gen_sort::gensort_drain,
    #[cfg(feature = "host-pg")]
    gensort_each: crate::sys::crt::gen_sort::gensort_each,
    #[cfg(feature = "host-pg")]
    gensort_end: crate::sys::crt::gen_sort::gensort_end,
    #[cfg(feature = "host-pg")]
    gensort_put_weighted: crate::sys::crt::gen_sort::gensort_put_weighted,
    #[cfg(feature = "host-pg")]
    sift_cache_free: crate::sys::crt::host::cache_prog::sift_cache_free,
    #[cfg(feature = "host-pg")]
    sift_explain_resource: crate::sys::crt::host::misc_host::sift_explain_resource,
    #[cfg(feature = "host-pg")]
    sift_parallel_check_build: crate::sys::crt::host::misc_host::sift_parallel_check_build,
    #[cfg(feature = "host-pg")]
    sift_morsel_init: crate::sys::crt::host::par_host::sift_morsel_init,
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_par_arenas_create: |a0, a1, a2, a3, a4| unsafe { crate::sys::crt::host::par_host::sift_par_arenas_create(a0, a1, a2, a3, a4).cast() },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_par_run: |a0, a1, a2, a3, a4| unsafe { crate::sys::crt::host::par_host::sift_par_run(a0.cast(), a1.cast(), a2, a3.cast(), a4) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_progress_explain: |a0, a1, a2| unsafe { crate::sys::crt::host::prog_sql_emit::sift_progress_explain(a0, a1, a2.cast()) },
    #[cfg(feature = "host-pg")]
    sift_mem_allocset_create: crate::sys::crt::host::runtime_ext::sift_mem_allocset_create,
    #[cfg(feature = "host-pg")]
    sift_mem_allocset_exact_create: crate::sys::crt::host::runtime_ext::sift_mem_allocset_exact_create,
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_mem_commit: |a0, a1, a2| unsafe { crate::sys::crt::host::runtime_ext::sift_mem_commit(a0.cast(), a1, a2) },
    #[cfg(feature = "host-pg")]
    sift_shm_register_before_exit: crate::sys::crt::host::shm_budget_host::sift_shm_register_before_exit,
    #[cfg(feature = "host-pg")]
    sift_struct_epoch_hold: crate::sys::crt::host::shm_host::sift_struct_epoch_hold,
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_store_ops_for_oid: |a0, a1| unsafe { crate::sys::crt::host::store_host::sift_store_ops_for_oid(a0, a1).cast() },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_store_ops_require: |a0, a1| unsafe { crate::sys::crt::host::store_host::sift_store_ops_require(a0, a1).cast() },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_store_order_ops: |a0, a1| unsafe { crate::sys::crt::host::store_host::sift_store_order_ops(a0, a1).cast() },
    #[cfg(feature = "host-pg")]
    sift_mem_budget_bytes: crate::sys::crt::memtrack::sift_mem_budget_bytes,
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_mem_init_slice: |a0, a1, a2, a3, a4, a5| unsafe { crate::sys::crt::memtrack::sift_mem_init_slice(a0.cast(), a1, a2, a3, a4, a5) },
    #[cfg(feature = "host-pg")]
    sift_mem_raw_bytes: crate::sys::crt::memtrack::sift_mem_raw_bytes,
    #[cfg(feature = "host-pg")]
    sift_mem_release_os: crate::sys::crt::memtrack::sift_mem_release_os,
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_mem_used: |a0| unsafe { crate::sys::crt::memtrack::sift_mem_used(a0.cast()) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_progress_finish: |a0| unsafe { crate::sys::crt::progress_ops::sift_progress_finish(a0).cast() },
    #[cfg(feature = "host-pg")]
    sift_progress_value: crate::sys::crt::progress_ops::sift_progress_value,
    #[cfg(feature = "host-pg")]
    sift_morsel_size: crate::sys::csys::par_morsel::sift_morsel_size,
    #[cfg(feature = "host-pg")]
    sift_par_pool_threads: crate::sys::csys::par_pool::sift_par_pool_threads,
    #[cfg(feature = "host-pg")]
    sift_col_nan_numeric: crate::sys::root::col::types::sift_col_nan_numeric,
    #[cfg(feature = "host-pg")]
    zone_cover: crate::sys::root::zoneoff::zone_cover,
    #[cfg(feature = "host-pg")]
    zone_local_offset: crate::sys::root::zoneoff::zone_local_offset,
    #[cfg(feature = "host-pg")]
    zone_offset_at: crate::sys::root::zoneoff::zone_offset_at,
};
