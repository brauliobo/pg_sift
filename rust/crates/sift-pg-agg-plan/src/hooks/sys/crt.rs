crate::agg_plan_hooks! {
    sys_crt: SysCrtHooks;
    [extern "C" ] safe fn cachebudget_evict_sift_cache_limit_bytes() -> usize;
    [unsafe extern "C" ] unsafe fn sift_cache_register(kind: *const sift_pg_agg_abi::sys_crt_cachebudget::CCacheKind);
    [extern "C" ] safe fn cachebudget_evict_sift_cache_tick() -> u64;
    [extern "C" ] safe fn sift_cache_used_in_xact(tick: u64) -> bool;
    [unsafe extern "C" ] unsafe fn cachebudget_ops_sift_cache_delete_context(cx: *mut sift_abi::HostMemCtx);
    [extern "C" ] safe fn sift_syscache_register(cacheid: i32, fn_ptr: sift_pg_agg_abi::sys::crt_dispatch::CSyscacheCb, arg: usize);
    [extern "C" ] safe fn sift_xact_touch();
    [unsafe ] unsafe fn core_ereport(level: i32, code: i32, msg: &core::ffi::CStr, hint: Option<&core::ffi::CStr>, detail: Option<&core::ffi::CStr>);
    [unsafe ] unsafe fn core_ereport_err(level: i32, code: i32, msg: &core::ffi::CStr, hint: Option<&core::ffi::CStr>, detail: Option<&core::ffi::CStr>, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn core_limits() -> [i64; 4];
    [unsafe extern "C" ] unsafe fn sift_catalog() -> *const sift_pg_base::abi::sift_types::CSiftCatalog;
    [unsafe ] unsafe fn sift_errctx_scope(relid: *mut u32, diagnostic: *mut bool) -> bool;
    [unsafe ] unsafe fn sift_explain_begin(ln: *mut sift_pg_base::abi::engine::CExplainLine, es: *mut sift_abi::PgExplainState, label: *const core::ffi::c_char);
    [unsafe ] unsafe fn sift_explain_end(ln_ptr: *mut sift_pg_base::abi::engine::CExplainLine);
    [unsafe ] unsafe fn sift_explain_int(ln_ptr: *mut sift_pg_base::abi::engine::CExplainLine, prop: *const core::ffi::c_char, unit: *const core::ffi::c_char, words: *const core::ffi::c_char, v: i64, flags: i32);
    [unsafe extern "C" ] unsafe fn sift_mem_end(t: *mut sift_pg_base::abi::engine::CMemTracker);
    [unsafe extern "C" ] unsafe fn sift_mem_init_sub(t: *mut sift_pg_base::abi::engine::CMemTracker, name: *const core::ffi::c_char, cx: *mut sift_abi::HostMemCtx, owns_cx: bool, slice_bytes: usize);
    [extern "C" ] safe fn sift_mem_raw_bytes(cls: i32) -> usize;
    [extern "C" ] safe fn sift_mem_release_os(freed_bytes: usize);
    [extern "C" ] safe fn sift_mem_trim_os();
    [unsafe extern "C" ] unsafe fn sift_mem_used(t: *mut sift_pg_base::abi::engine::CMemTracker) -> usize;
    #[cfg(feature = "testing")] [unsafe extern "C" ] unsafe fn sift_mem_assert_within(t_ptr: *mut sift_abi::HostMemTracker);
    [unsafe ] unsafe fn core_tranche_new(name: *const core::ffi::c_char) -> core::ffi::c_int;
    [unsafe ] unsafe fn core_tranche_register(tranche: core::ffi::c_int, name: *const core::ffi::c_char);
    [unsafe ] unsafe fn dsm_try(name: &core::ffi::CStr, size: usize, init: sift_pg_base::pg::shmem::SiftDsmInitFn) -> Result<*mut core::ffi::c_void, sift_host::SiftError>;
}
pub use sift_pg_core::sys::crt::qual_pipeline::pg_list;
