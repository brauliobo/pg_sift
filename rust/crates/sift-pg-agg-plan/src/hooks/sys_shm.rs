//! Hooks into `sift-ffi`: sys shm.

crate::agg_plan_hooks! {
    sys_shm: SysShmHooks;
    [unsafe extern "C" ] unsafe fn sift_maint_db_mark_rescan(m: *mut sift_abi::HostMaintTable, db: u32);
    [extern "C" ] safe fn sift_maint_effective_max(configured: i32, max_worker_processes: i32, bgworkers_other: i32) -> i32;
    [unsafe ] unsafe fn sift_rs_qset_add(loc: *const sift_shm::RelFileLocator) -> bool;
    [unsafe ] unsafe fn sift_shm_dhash_insert_capped(loc: *mut core::ffi::c_void, key: *const core::ffi::c_void, hash: u64, shard_cap: u32, mutate_fn: sift_pg_agg_abi::sys_shm_shm_dhash::MutateFn, arg: *mut core::ffi::c_void) -> bool;
    [unsafe ] unsafe fn sift_shm_dhash_visit(loc: *mut core::ffi::c_void, key: *const core::ffi::c_void, hash: u64, visit: Option<unsafe extern "C" fn(*mut core::ffi::c_void, *mut core::ffi::c_void)>, arg: *mut core::ffi::c_void) -> bool;
}
