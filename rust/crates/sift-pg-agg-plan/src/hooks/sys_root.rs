//! Hooks into `sift-ffi`: sys root.

crate::agg_plan_hooks! {
    sys_root: SysRootHooks;
    [unsafe ] unsafe fn host_alloc_in(cx: *mut sift_abi::HostMemCtx, bytes: usize, align: usize, zero: bool) -> *mut core::ffi::c_void;
    [unsafe extern "C" ] unsafe fn sift_cache_lru_clear(ctx: *mut core::ffi::c_void);
    [unsafe extern "C" ] unsafe fn sift_cache_lru_enter(c: *mut sift_pg_agg_abi::sys_root_cache_lru::SiftCacheLru, key: *const core::ffi::c_void) -> *mut core::ffi::c_void;
    [unsafe extern "C" ] unsafe fn sift_cache_lru_evict(ctx: *mut core::ffi::c_void) -> bool;
    [unsafe extern "C" ] unsafe fn sift_cache_lru_find(c: *mut sift_pg_agg_abi::sys_root_cache_lru::SiftCacheLru, key: *const core::ffi::c_void) -> *mut core::ffi::c_void;
    [unsafe extern "C" ] unsafe fn sift_cache_lru_oldest(ctx: *mut core::ffi::c_void) -> u64;
    [unsafe extern "C" ] unsafe fn sift_cache_lru_remove(c: *mut sift_pg_agg_abi::sys_root_cache_lru::SiftCacheLru, entry: *mut core::ffi::c_void);
    [unsafe extern "C" ] unsafe fn sift_cache_lru_touch(c: *mut sift_pg_agg_abi::sys_root_cache_lru::SiftCacheLru, entry: *mut core::ffi::c_void);
    [extern "C" ] safe fn sift_col_nan_numeric() -> usize;
    [unsafe extern "C" ] unsafe fn sift_col_numeric_key_exact(scale: core::ffi::c_int, value: usize, key: *mut i64) -> bool;
    [extern "C" ] safe fn sift_col_numeric_key_fits(scale: core::ffi::c_int, value: usize) -> bool;
    [unsafe extern "C" ] unsafe fn zone_cover(z: *mut core::ffi::c_void, lo: i64, hi: i64);
    [unsafe extern "C" ] unsafe fn zone_is_utc(tz: *const core::ffi::c_void) -> bool;
    [unsafe extern "C" ] unsafe fn zone_offset_at(z: *const core::ffi::c_void, t: i64) -> i64;
}
