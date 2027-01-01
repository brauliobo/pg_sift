use super::*;
fn host() -> &'static RootHost {
    &super::host().root
}
sift_pg_base::host_table! {
RootHost;
rs_unsafe fn sift_cache_lru_enter(c: *mut SiftCacheLru, key: *const c_void) -> Result<*mut c_void, sift_host::SiftError>;
c_unsafe fn sift_cache_lru_evict(ctx: *mut c_void) -> bool;
c_unsafe fn sift_cache_lru_find(c: *mut SiftCacheLru, key: *const c_void) -> *mut c_void;
c_unsafe fn sift_cache_lru_touch(c: *mut SiftCacheLru, entry: *mut c_void);
c_unsafe fn sift_col_shred_reset_keys(a: *mut SiftColShredAdapter);
c_unsafe fn sift_col_values_datum(
    def: *const sift_pg_base::abi::sift_types::SiftColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    v: *const sift_pg_core::sys::root::col::abi::SiftColValue,
    cx: *mut sift_abi::HostMemCtx,
) -> usize;
c_unsafe fn sift_col_numeric_exception(xp: *const c_char, xplen: u32) -> usize;
}
