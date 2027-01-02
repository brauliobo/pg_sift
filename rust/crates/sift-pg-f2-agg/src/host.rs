use std::sync::OnceLock;
#[derive(Debug)]
pub struct F2AggHost {
    pub sift_cache_adopt_in: unsafe extern "C" fn(*mut sift_abi::HostMemCtx, *mut sift_abi::HostMemCtx),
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
    pub sift_mem_would_exceed: unsafe extern "C" fn(*mut sift_pg_base::abi::engine::CMemTracker, usize) -> bool,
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
    pub sift_rs_r3_horizon_read_guard:
        unsafe fn(&sift_abi::HostRel, *mut bool, *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus,
    pub sift_rs_r3_mem_init: unsafe fn(
        *mut sift_pg_base::abi::engine::CMemTracker,
        *const core::ffi::c_char,
        *mut sift_abi::HostMemCtx,
        bool,
        i32,
        i32,
        i32,
        *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus,
    pub sift_xid_cache_init: unsafe extern "C" fn(*mut sift_pg_table::types::CXidCache, *mut sift_abi::HostSnap),
    pub zone_cover: extern "C" fn(Option<&mut sift_pg_agg_exec::shared::sys::root_zoneoff::ZoneOff>, i64, i64),
    pub sift_col_amcanreturn: extern "C" fn(&sift_abi::HostRel, core::ffi::c_int) -> bool,
    pub sift_tier_pf_enqueue: unsafe fn(
        *mut sift_abi::handles::SiftTierPrefetch,
        *const sift_abi::handles::SiftTierRawRange,
        core::ffi::c_int,
    ),
    pub sift_tier_pf_advance: unsafe fn(*mut sift_abi::handles::SiftTierPrefetch, u64),
    pub sift_tier_pf_close: unsafe fn(*mut sift_abi::handles::SiftTierPrefetch),
    pub sift_f2_scope_member_router: unsafe fn(
        *mut sift_abi::HostRel,
        *mut sift_abi::HostSnap,
        *const sift_abi::handles::SiftColPred,
        core::ffi::c_int,
        *mut sift_abi::HostMemCtx,
    ) -> *const sift_abi::handles::SiftScopeRouter,
    pub sift_derived_list_mvcc_ok:
        unsafe fn(*const sift_abi::handles::SiftDerivedListPart, *mut sift_abi::HostSnap) -> bool,
    pub sift_derived_list_unlock: unsafe fn(*const sift_abi::handles::SiftDerivedListPart),
}
static HOST: OnceLock<&'static F2AggHost> = OnceLock::new();
pub fn register_host(table: &'static F2AggHost) {
    HOST.get_or_init(|| table);
}
#[inline]
pub(crate) fn host() -> &'static F2AggHost {
    match HOST.get() {
        Some(table) => table,
        None => sift_pg_base::host_unregistered("F2AggHost"),
    }
}
