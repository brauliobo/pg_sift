//! Hooks into `sift-ffi`: sys csys.

crate::agg_plan_hooks! {
    sys_csys: SysCsysHooks;
    [extern "C" ] safe fn sift_par_pool_threads() -> core::ffi::c_int;
    [extern "C" ] safe fn sift_par_pool_usable() -> bool;
    [unsafe extern "C" ] unsafe fn sift_dsm_note_mapped_bytes(name: *const core::ffi::c_char, bytes: u64);
    [extern "C" ] safe fn sift_store_ops_any() -> bool;
    [extern "C" ] safe fn sift_store_ops_at(i: core::ffi::c_int) -> *const core::ffi::c_void;
    [extern "C" ] safe fn sift_store_ops_count() -> core::ffi::c_int;
    [extern "C" ] safe fn sift_store_ops_may_own(relam: u32, is_table: bool) -> bool;
    [unsafe extern "C" ] unsafe fn sift_store_table_col_exact(schema: *const core::ffi::c_void, attno: i16) -> bool;
    [unsafe extern "C" ] unsafe fn sift_vis_end(v: *mut core::ffi::c_void);
    [unsafe extern "C" ] unsafe fn sift_vis_begin(v: *mut core::ffi::c_void, heap: *mut core::ffi::c_void, snapshot: *mut core::ffi::c_void, index: *mut core::ffi::c_void, dir_version: u32);
    [unsafe extern "C" ] unsafe fn sift_vis_blocks_allvisible(v: *mut core::ffi::c_void, blocks: *const u32, n: u32, bits: *mut u64);
    [unsafe extern "C" ] unsafe fn sift_vis_fetch(v: *mut core::ffi::c_void, tid: *mut core::ffi::c_void, slot: *mut core::ffi::c_void) -> bool;
    [unsafe extern "C" ] unsafe fn sift_vis_filter_page(v: *mut core::ffi::c_void, blk: u32, offmask: *mut u64) -> core::ffi::c_int;
}
