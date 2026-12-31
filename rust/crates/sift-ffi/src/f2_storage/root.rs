use sift_pg_f2_storage::host::RootHost;
pub(super) const ROOT_HOST: RootHost = RootHost {
    sift_cache_lru_enter: crate::sys::root::cache::lru::sift_cache_lru_enter,
    sift_cache_lru_evict: crate::sys::root::cache::lru::sift_cache_lru_evict,
    sift_cache_lru_find: crate::sys::root::cache::lru::sift_cache_lru_find,
    sift_cache_lru_touch: crate::sys::root::cache::lru::sift_cache_lru_touch,
    sift_col_shred_reset_keys: crate::sys::root::col::jsonb::sift_col_shred_reset_keys,
    sift_col_values_datum: crate::sys::root::col::types::sift_col_values_datum,
    sift_col_numeric_exception: crate::sys::root::col::types::sift_col_numeric_exception,
};
