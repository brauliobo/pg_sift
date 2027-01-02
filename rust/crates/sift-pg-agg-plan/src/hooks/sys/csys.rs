crate::agg_plan_hooks! {
    sys_csys: SysCsysHooks;
    [extern "C" ] safe fn sift_par_pool_threads() -> core::ffi::c_int;
    [extern "C" ] safe fn sift_par_pool_usable() -> bool;
    [unsafe extern "C" ] unsafe fn sift_par_pool_start(nthreads: core::ffi::c_int, run: unsafe extern "C" fn(core::ffi::c_int, *mut core::ffi::c_void), stop: unsafe extern "C" fn(*mut core::ffi::c_void), ctx: *mut core::ffi::c_void);
    [extern "C" ] safe fn sift_par_pool_wait();
    [] safe fn keyed_shm_attach(create: bool) -> Result<bool, sift_host::SiftError>;
    [] safe fn keyed_shm_probes() -> *mut core::ffi::c_void;
    [] safe fn keyed_shm_size() -> Result<u64, sift_host::SiftError>;
    [] safe fn keyed_shm_epochs() -> Option<(u64, u64)>;
    [] safe fn keyed_shm_bump_expr();
    [] safe fn keyed_shm_bump_type();
    [] safe fn keyed_shm_scope_lock(set: u32, exclusive: bool) -> Result<*mut core::ffi::c_void, sift_host::SiftError>;
    [] safe fn keyed_shm_scope_unlock();
    [] safe fn keyed_shm_generation() -> (u64, u64);
    [] safe fn note_mapped_bytes(name: &core::ffi::CStr, bytes: u64);
    [extern "C" ] safe fn sift_store_ops_any() -> bool;
    [] safe fn sift_store_ops_at(i: core::ffi::c_int) -> *const sift_abi::handles::SiftStoreOps;
    [extern "C" ] safe fn sift_store_ops_count() -> core::ffi::c_int;
    [extern "C" ] safe fn sift_store_ops_may_own(relam: u32, is_table: bool) -> bool;
    [unsafe ] unsafe fn store_table_col_exact(schema: *const core::ffi::c_void, attno: i16) -> Result<bool, sift_host::SiftError>;
    [unsafe ] unsafe fn vis_end(v: *mut sift_abi::handles::SiftVis) -> Result<(), sift_host::SiftError>;
    [unsafe ] unsafe fn vis_begin(v: *mut sift_abi::handles::SiftVis, heap: *mut sift_abi::HostRel, snapshot: *mut sift_abi::HostSnap, index: *mut sift_abi::HostRel, dir_version: u32) -> Result<(), sift_host::SiftError>;
    [unsafe ] unsafe fn vis_blocks_allvisible(v: *mut sift_abi::handles::SiftVis, blocks: &[u32], bits: &mut [u64]) -> Result<(), sift_host::SiftError>;
    [unsafe ] unsafe fn sift_vis_fetch(v: *mut sift_abi::handles::SiftVis, tid: *mut core::ffi::c_void, slot: *mut sift_abi::HostSlot) -> bool;
    [unsafe ] unsafe fn vis_filter_page(v: *mut sift_abi::handles::SiftVis, blk: u32, rows: &mut [u64; sift_abi::format::SIFT_OFFMASK_WORDS]) -> Result<(), sift_host::SiftError>;
}
