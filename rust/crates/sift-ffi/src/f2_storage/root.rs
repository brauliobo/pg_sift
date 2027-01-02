use sift_pg_f2_storage::host::RootHost;
pub(super) const ROOT_HOST: RootHost = RootHost {
    sift_cache_lru_clear: crate::sys::root::cache::lru::sift_cache_lru_clear,
    sift_cache_lru_enter: crate::sys::root::cache::lru::enter,
    sift_cache_lru_evict: crate::sys::root::cache::lru::sift_cache_lru_evict,
    sift_cache_lru_find: crate::sys::root::cache::lru::sift_cache_lru_find,
    sift_cache_lru_oldest: crate::sys::root::cache::lru::sift_cache_lru_oldest,
    sift_cache_lru_remove: crate::sys::root::cache::lru::sift_cache_lru_remove,
    sift_cache_lru_touch: crate::sys::root::cache::lru::sift_cache_lru_touch,
    sift_am_oid_is_derived: crate::f2::preagg::pdl::derived_bind::sift_am_oid_is_derived,
    sift_col_shred_reset_keys: crate::sys::root::col::jsonb::sift_col_shred_reset_keys,
    sift_col_shred_keep_payloads: crate::sys::root::col::jsonb::sift_col_shred_keep_payloads,
    sift_col_datum_values: crate::sys::root::col::types::sift_col_datum_values,
    sift_col_values_datum: crate::sys::root::col::types::sift_col_values_datum,
    sift_col_numeric_exception: crate::sys::root::col::types::sift_col_numeric_exception,
};
