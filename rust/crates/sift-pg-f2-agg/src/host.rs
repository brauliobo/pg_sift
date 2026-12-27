use std::sync::OnceLock;

#[allow(missing_debug_implementations)]
pub struct F2AggHost {
    pub sift_cache_adopt_in:
        unsafe extern "C" fn(*mut sift_abi::HostMemCtx, *mut sift_abi::HostMemCtx),
    pub sift_cache_delete_context: unsafe extern "C" fn(*mut sift_abi::HostMemCtx),
    pub sift_cache_room: unsafe extern "C" fn(usize) -> bool,
    pub sift_cache_tick: extern "C" fn() -> u64,
    pub sift_catalog: unsafe extern "C" fn() -> *const sift_pg_base::abi::sift_types::CSiftCatalog,
    pub sift_col_shape_test: unsafe extern "C" fn(
        *const sift_pg_core::sys::root::col::abi::SiftColDef,
        u32,
        core::ffi::c_int,
        usize,
        *mut sift_abi::HostMemCtx,
        *mut sift_pg_core::sys::root::col::abi::SiftColWTest,
    ),
    pub sift_colw_alts: unsafe extern "C" fn(
        *const sift_pg_core::sys::root::col::abi::SiftColWTest,
        *mut *const sift_pg_core::sys::root::col::abi::SiftColPred,
        *mut core::ffi::c_int,
    ) -> core::ffi::c_int,
    pub sift_dsm_try: unsafe extern "C" fn(
        *const core::ffi::c_char,
        usize,
        sift_pg_table::types::SiftDsmInitFn,
    ) -> *mut core::ffi::c_void,
    pub sift_errctx_pop: unsafe extern "C" fn(*mut sift_pg_base::abi::engine::CErrCtx),
    pub sift_errctx_push: unsafe extern "C" fn(*mut sift_pg_base::abi::engine::CErrCtx, u32),
    pub sift_horizon_read_unguard: unsafe extern "C" fn(*mut sift_abi::HostRel, bool),
    pub sift_mem_end: unsafe extern "C" fn(*mut sift_pg_base::abi::engine::CMemTracker),
    pub sift_mem_would_exceed:
        unsafe extern "C" fn(*mut sift_pg_base::abi::engine::CMemTracker, usize) -> bool,
    pub sift_par_pool_busy: extern "C" fn() -> bool,
    pub sift_par_pool_drain: extern "C" fn(),
    pub sift_par_pool_start: unsafe extern "C" fn(
        core::ffi::c_int,
        sift_pg_f2_scope::shared::SiftParJobFn,
        sift_pg_f2_scope::shared::SiftParStopFn,
        *mut core::ffi::c_void,
    ),
    pub sift_par_pool_threads: extern "C" fn() -> core::ffi::c_int,
    pub sift_progress_inputs: fn(i32, u32),
    pub sift_rs_r3_horizon_read_guard: unsafe extern "C" fn(
        *mut sift_abi::HostRel,
        *mut bool,
        *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus,
    pub sift_rs_r3_mem_init: unsafe extern "C" fn(
        *mut sift_pg_base::abi::engine::CMemTracker,
        *const core::ffi::c_char,
        *mut sift_abi::HostMemCtx,
        bool,
        i32,
        i32,
        i32,
        *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus,
    pub sift_xid_cache_init:
        unsafe extern "C" fn(*mut sift_pg_table::types::CXidCache, *mut sift_abi::HostSnap),
    pub zone_cover:
        unsafe extern "C" fn(*mut sift_pg_agg_exec::shared::sys::root_zoneoff::ZoneOff, i64, i64),
}

static HOST: OnceLock<&'static F2AggHost> = OnceLock::new();

/// Installs the table; later calls keep the first one.
pub fn register_host(table: &'static F2AggHost) {
    HOST.get_or_init(|| table);
}

#[inline]
pub(crate) fn host() -> &'static F2AggHost {
    match HOST.get() {
        Some(table) => table,
        None => {
            unreachable!("F2AggHost is registered at load, before any aggregate entry point runs")
        }
    }
}
