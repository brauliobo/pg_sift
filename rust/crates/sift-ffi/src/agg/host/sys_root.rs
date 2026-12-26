//! `sift-ffi` targets of the aggregate planner's host table: sys root.

use sift_pg_agg_plan::hooks::SysRootHooks;

pub const SYS_ROOT: SysRootHooks = SysRootHooks {
    host_alloc_in: crate::sys::root::host_alloc_in,
    sift_cache_lru_clear: crate::sys::root::cache::lru::sift_cache_lru_clear,
    sift_cache_lru_enter: crate::sys::root::cache::lru::sift_cache_lru_enter,
    sift_cache_lru_evict: crate::sys::root::cache::lru::sift_cache_lru_evict,
    sift_cache_lru_find: crate::sys::root::cache::lru::sift_cache_lru_find,
    sift_cache_lru_oldest: crate::sys::root::cache::lru::sift_cache_lru_oldest,
    sift_cache_lru_remove: crate::sys::root::cache::lru::sift_cache_lru_remove,
    sift_cache_lru_touch: crate::sys::root::cache::lru::sift_cache_lru_touch,
    sift_col_nan_numeric: crate::sys::root::col::types::sift_col_nan_numeric,
    sift_col_numeric_key_exact: crate::sys::root::col::types::sift_col_numeric_key_exact,
    sift_col_numeric_key_fits: crate::sys::root::col::types::sift_col_numeric_key_fits,
    zone_cover: {
        unsafe extern "C" fn zone_cover(a0: *mut core::ffi::c_void, a1: i64, a2: i64) {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::root::zoneoff::zone_cover(a0.cast(), a1, a2) }
        }
        zone_cover
    },
    zone_is_utc: crate::sys::root::zoneoff::zone_is_utc,
    zone_offset_at: {
        unsafe extern "C" fn zone_offset_at(a0: *const core::ffi::c_void, a1: i64) -> i64 {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::root::zoneoff::zone_offset_at(a0.cast(), a1) }
        }
        zone_offset_at
    },
};
