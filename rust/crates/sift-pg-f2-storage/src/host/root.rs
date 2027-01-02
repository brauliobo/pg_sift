use super::*;
#[derive(Debug)]
pub struct RootHost {
    pub sift_cache_lru_clear: sift_pg_base::host_type!(c_unsafe, (*mut c_void), ()),
    pub sift_cache_lru_enter: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut SiftCacheLru, *const c_void),
        Result<*mut c_void, sift_host::SiftError>
    ),
    pub sift_cache_lru_evict: sift_pg_base::host_type!(c_unsafe, (*mut c_void), bool),
    pub sift_cache_lru_find: sift_pg_base::host_type!(c_unsafe, (*mut SiftCacheLru, *const c_void), *mut c_void),
    pub sift_cache_lru_oldest: sift_pg_base::host_type!(c_unsafe, (*mut c_void), u64),
    pub sift_cache_lru_remove: sift_pg_base::host_type!(c_unsafe, (*mut SiftCacheLru, *mut c_void), ()),
    pub sift_cache_lru_touch: sift_pg_base::host_type!(c_unsafe, (*mut SiftCacheLru, *mut c_void), ()),
    pub sift_am_oid_is_derived: sift_pg_base::host_type!(c_unsafe, (u32), bool),
    pub sift_col_shred_reset_keys: sift_pg_base::host_type!(c_safe, (Option<&mut SiftColShredAdapter>), ()),
    pub sift_col_shred_keep_payloads: sift_pg_base::host_type!(c_safe, (Option<&mut SiftColShredAdapter>), ()),
    pub sift_col_datum_values: sift_pg_base::host_type!(
        c_unsafe,
        (
            *const sift_pg_base::abi::sift_types::SiftColDef,
            usize,
            bool,
            *mut sift_pg_core::sys::root::col::abi::SiftColValue
        ),
        ()
    ),
    pub sift_col_values_datum: sift_pg_base::host_type!(
        c_unsafe,
        (
            *const sift_pg_base::abi::sift_types::SiftColDef,
            u32,
            i16,
            bool,
            *const sift_pg_core::sys::root::col::abi::SiftColValue,
            *mut sift_abi::HostMemCtx
        ),
        usize
    ),
    pub sift_col_numeric_exception: sift_pg_base::host_type!(c_unsafe, (*const c_char, u32), usize),
}
