use sift_pg_agg_plan::hooks::SysRootHooks;
pub const SYS_ROOT: SysRootHooks = SysRootHooks {
    sift_cache_lru_clear: crate::sys::root::cache::lru::sift_cache_lru_clear,
    sift_cache_lru_enter: crate::sys::root::cache::lru::enter,
    sift_cache_lru_evict: crate::sys::root::cache::lru::sift_cache_lru_evict,
    sift_cache_lru_find: crate::sys::root::cache::lru::sift_cache_lru_find,
    sift_cache_lru_oldest: crate::sys::root::cache::lru::sift_cache_lru_oldest,
    sift_cache_lru_remove: crate::sys::root::cache::lru::sift_cache_lru_remove,
    sift_cache_lru_touch: crate::sys::root::cache::lru::sift_cache_lru_touch,
    sift_col_nan_numeric: crate::sys::root::col::types::sift_col_nan_numeric,
    sift_col_numeric_key_exact: crate::sys::root::col::types::sift_col_numeric_key_exact,
    sift_col_numeric_key_fits: crate::sys::root::col::types::sift_col_numeric_key_fits,
    zone_cover: |a0, a1, a2| {
        crate::sys::root::zoneoff::zone_cover(
            unsafe { a0.cast::<crate::sys::root::zoneoff::ZoneOff>().as_mut() },
            a1,
            a2,
        )
    },
    zone_is_utc: crate::sys::root::zoneoff::zone_is_utc,
    zone_offset_at: |a0, a1| {
        crate::sys::root::zoneoff::zone_offset_at(
            unsafe { a0.cast::<crate::sys::root::zoneoff::ZoneOff>().as_ref() },
            a1,
        )
    },
};
