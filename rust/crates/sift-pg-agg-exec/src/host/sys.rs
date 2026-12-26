//! Hooks into `sift-ffi`'s sys side.

crate::agg_exec_hooks! {
    sys: SysHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_cache_register(kind: *const crate::shared::sys_crt_cachebudget::CCacheKind);
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_cache_tick() -> u64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_cache_delete_context(cx: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_xact_callback(fn_ptr: crate::shared::sys_crt_dispatch::CXactCb, arg: *mut core::ffi::c_void) -> i32;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_xact_touch();
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_errctx_pop(ctx: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_errctx_push(ctx: *mut core::ffi::c_void, relid: u32);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_explain_begin(ln: *mut sift_pg_base::abi::engine::CExplainLine, es: *mut core::ffi::c_void, label: *const core::ffi::c_char);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_explain_end(ln_ptr: *mut sift_pg_base::abi::engine::CExplainLine);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_explain_int(ln_ptr: *mut sift_pg_base::abi::engine::CExplainLine, prop: *const core::ffi::c_char, unit: *const core::ffi::c_char, words: *const core::ffi::c_char, v: i64, flags: i32);
    #[cfg(feature = "host-pg")] [] safe fn gensort_begin(ga: u64, cx: u64, mem_kb: core::ffi::c_int) -> Result<u64, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn gensort_drain(ag: u64, ga: u64, s_u64: u64, accs: *const *mut sift_pg_base::abi::sift_types::CAggAcc, nsid: u32) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn gensort_each(s_u64: u64, each_fn: u64, each_arg: u64) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn gensort_end(s_u64: u64) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn gensort_put_weighted(s_u64: u64, sid: u32, args: *const u64, nulls: *const bool, count: i64) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_cache_free(ptr: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_explain_resource(es: *mut core::ffi::c_void, id: core::ffi::c_int);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_parallel_check_build();
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_morsel_init(q: *mut sift_pg_core::sys::runtime::shm_morsel::CMorselQueue, n_parts: u32, granules: *const u32, n_participants: u32);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_par_arenas_create(cx: *mut core::ffi::c_void, nthreads: u32, scratch_bytes: usize, state_bytes: usize, work_bytes: usize) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_par_run(cfg: *const core::ffi::c_void, ops: *const core::ffi::c_void, ctx: *mut core::ffi::c_void, arenas: *mut core::ffi::c_void, rel: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_progress_explain(es: *mut core::ffi::c_void, phase: core::ffi::c_int, row: *const core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_mem_allocset_create(parent: *mut core::ffi::c_void, name: *const core::ffi::c_char) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_mem_allocset_exact_create(parent: *mut core::ffi::c_void, name: *const core::ffi::c_char) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_mem_commit(grant: *mut core::ffi::c_void, cx: *mut core::ffi::c_void, bytes: usize);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_shm_register_before_exit(func: crate::shared::sys_crt_host_shm_budget_host::PgOnExitCb, arg: usize);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_struct_epoch_hold(rel: *mut core::ffi::c_void, owner: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_store_ops_for_oid(relid: u32, is_table: bool) -> *const core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_store_ops_require(relid: u32, is_table: bool) -> *const core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_store_order_ops(relid: u32, is_table: bool) -> *const core::ffi::c_void;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_mem_budget_bytes(cls: i32, nparticipants: i32, noperators: i32) -> usize;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_mem_init_slice(t: *mut core::ffi::c_void, name: *const core::ffi::c_char, cx: *mut core::ffi::c_void, owns_cx: bool, cls: i32, budget: usize);
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_mem_raw_bytes(cls: i32) -> usize;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_mem_release_os(freed_bytes: usize);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_mem_used(t: *mut core::ffi::c_void) -> usize;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_progress_finish(cx: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_progress_value(id: i32, value: u64);
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_morsel_size(n_parts: u32) -> usize;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_par_pool_threads() -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_col_nan_numeric() -> usize;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn zone_cover(z: *mut crate::shared::sys_root_zoneoff::ZoneOff, lo: i64, hi: i64);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn zone_local_offset(z: *const crate::shared::sys_root_zoneoff::ZoneOff, local: i64) -> i64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn zone_offset_at(z: *const crate::shared::sys_root_zoneoff::ZoneOff, t: i64) -> i64;
}
