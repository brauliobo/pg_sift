#[cfg(feature = "host-pg")]
use sift_abi::handles::SiftErrCtx;
#[cfg(feature = "host-pg")]
use sift_pg_core::sys::runtime::par_run::{CParArenas, CParCfg, CParOps};
crate::agg_exec_hooks! {
    sys: SysHooks;
    #[cfg(feature = "host-pg")] [] safe fn gpu_shared(create: bool) -> Result<Option<&'static crate::gpu::shared::GpuShared>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_cache_register(kind: *const crate::shared::sys::crt_cachebudget::CCacheKind);
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_cache_tick() -> u64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_cache_delete_context(cx: *mut sift_abi::HostMemCtx);
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_xact_callback(fn_ptr: crate::shared::sys::crt_dispatch::CXactCb, arg: *mut core::ffi::c_void) -> i32;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_xact_touch();
    #[cfg(feature = "host-pg")] [] safe fn sift_errctx_pop(ctx: &mut SiftErrCtx);
    #[cfg(feature = "host-pg")] [] safe fn sift_errctx_push(ctx: &mut SiftErrCtx, relid: u32);
    #[cfg(feature = "host-pg")] [] safe fn gensort_begin(ga: u64, cx: u64, mem_kb: core::ffi::c_int) -> Result<u64, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn gensort_drain(ag: u64, ga: u64, s_u64: u64, accs: &[*mut sift_abi::acc::Acc]) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn gensort_each(s: core::ptr::NonNull<core::ffi::c_void>, emit: &mut dyn FnMut(u32,u64,i64)->Result<(),sift_host::SiftError>) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn gensort_end(s_u64: u64) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn gensort_put_weighted(s_u64: u64, sid: u32, args: *const u64, nulls: *const bool, count: i64) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_cache_free(ptr: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_explain_resource(es: *mut sift_abi::PgExplainState, id: core::ffi::c_int);
    #[cfg(feature = "host-pg")] [unsafe ] safe_raw fn sift_parallel_check_build();
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_par_arenas_create(cx: *mut sift_abi::HostMemCtx, nthreads: u32, scratch_bytes: usize, state_bytes: usize, work_bytes: usize) -> *mut CParArenas;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_par_run(cfg: *const CParCfg, ops: *const CParOps, ctx: *mut core::ffi::c_void, arenas: *mut CParArenas, rel: *mut sift_abi::HostRel) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_progress_explain(es: &sift_abi::PgExplainState, phase: core::ffi::c_int, row: Option<&core::ffi::c_void>);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_mem_allocset_create(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_mem_allocset_exact_create(parent: *mut sift_abi::HostMemCtx, name: *const core::ffi::c_char) -> *mut sift_abi::HostMemCtx;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_mem_commit(grant: *mut core::ffi::c_void, cx: *mut sift_abi::HostMemCtx, bytes: usize);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] safe_raw fn sift_shm_register_before_exit(func: crate::shared::sys::shm_budget::PgOnExitCb, arg: usize);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_struct_epoch_hold(rel: *mut sift_abi::HostRel, owner: *mut sift_abi::HostMemCtx) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] safe_raw fn sift_store_ops_for_oid(relid: u32, is_table: bool) -> *const sift_abi::handles::SiftStoreOps;
    #[cfg(feature = "host-pg")] [unsafe ] safe_raw fn sift_store_ops_require(relid: u32, is_table: bool) -> *const sift_abi::handles::SiftStoreOps;
    #[cfg(feature = "host-pg")] [unsafe ] safe_raw fn sift_store_order_ops(relid: u32, is_table: bool) -> *const core::ffi::c_void;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_mem_budget_bytes(cls: i32, nparticipants: i32, noperators: i32) -> usize;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_mem_init_slice(t: *mut sift_abi::HostMemTracker, name: *const core::ffi::c_char, cx: *mut sift_abi::HostMemCtx, owns_cx: bool, cls: i32, budget: usize);
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_mem_raw_bytes(cls: i32) -> usize;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_mem_release_os(freed_bytes: usize);
    #[cfg(feature = "host-pg")] [] safe fn sift_mem_used(t: &mut sift_abi::HostMemTracker) -> usize;
    #[cfg(feature = "host-pg")] [] safe fn sift_progress_finish(cx: Option<&mut sift_abi::HostMemCtx>) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_progress_value(id: i32, value: u64);
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_par_pool_threads() -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_col_nan_numeric() -> usize;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn zone_cover(z: Option<&mut crate::shared::sys::root_zoneoff::ZoneOff>, lo: i64, hi: i64);
    #[cfg(feature = "host-pg")] [] safe fn zone_local_offset(z: Option<&crate::shared::sys::root_zoneoff::ZoneOff>, local: i64) -> i64;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn zone_offset_at(z: Option<&crate::shared::sys::root_zoneoff::ZoneOff>, t: i64) -> i64;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn dsm_try(name: &core::ffi::CStr, size: usize, init: sift_pg_base::pg::shmem::SiftDsmInitFn) -> Result<*mut core::ffi::c_void, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_dsm_why() -> *const core::ffi::c_char;
    #[cfg(feature = "host-pg")] [] safe fn sift_pwt_progress_enter(rel: Option<&sift_abi::HostRel>, limit: u64);
}
