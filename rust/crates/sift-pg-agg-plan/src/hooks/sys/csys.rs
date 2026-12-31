crate::agg_plan_hooks! {
    sys_csys: SysCsysHooks;
    [extern "C" ] safe fn sift_par_pool_threads() -> core::ffi::c_int;
    [extern "C" ] safe fn sift_par_pool_usable() -> bool;
    [unsafe ] unsafe fn sift_dsm_note_mapped_bytes(name: *const core::ffi::c_char, bytes: u64);
    [extern "C" ] safe fn sift_store_ops_any() -> bool;
    [extern "C" ] safe fn sift_store_ops_at(i: core::ffi::c_int) -> *const sift_abi::handles::SiftStoreOps;
    [extern "C" ] safe fn sift_store_ops_count() -> core::ffi::c_int;
    [extern "C" ] safe fn sift_store_ops_may_own(relam: u32, is_table: bool) -> bool;
    [unsafe ] unsafe fn store_table_col_exact(schema: *const core::ffi::c_void, attno: i16) -> Result<bool, sift_host::SiftError>;
    [unsafe ] unsafe fn vis_end(v: *mut sift_abi::handles::SiftVis) -> Result<(), sift_host::SiftError>;
    [unsafe ] unsafe fn vis_begin(v: *mut sift_abi::handles::SiftVis, heap: *mut sift_abi::HostRel, snapshot: *mut sift_abi::HostSnap, index: *mut sift_abi::HostRel, dir_version: u32) -> Result<(), sift_host::SiftError>;
    [unsafe ] unsafe fn vis_blocks_allvisible(v: *mut sift_abi::handles::SiftVis, blocks: *const u32, n: u32, bits: *mut u64) -> Result<(), sift_host::SiftError>;
    [unsafe extern "C" ] unsafe fn sift_vis_fetch(v: *mut sift_abi::handles::SiftVis, tid: *mut core::ffi::c_void, slot: *mut sift_abi::HostSlot) -> bool;
    [unsafe ] unsafe fn vis_filter_page(v: *mut sift_abi::handles::SiftVis, blk: u32, offmask: *mut u64) -> Result<(), sift_host::SiftError>;
}
