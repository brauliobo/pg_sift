use super::*;
use sift_host::SiftError;
fn host() -> &'static ShmHost {
    &super::host().shm
}
sift_pg_base::host_table! {
ShmHost;
rs_unsafe fn sift_comb_pool_init(pool: *mut CCombPool);
rs_unsafe fn sift_shm_dhash_delete(loc: &CDHashLocal, key: &[u8], hash: u64) -> bool;
rs_unsafe fn sift_shm_dhash_delete_if(loc: &CDHashLocal, matches: &mut dyn FnMut(&[u8]) -> bool) -> u64;
rs_unsafe fn sift_shm_dhash_pin_or_insert(
    loc: &CDHashLocal,
    key: &[u8],
    hash: u64,
    init: &mut dyn FnMut(&[core::cell::Cell<u8>]),
) -> Option<CDHashPin>;
rs_unsafe fn sift_shm_dhash_unpin(loc: &CDHashLocal, pin: &CDHashPin);
rs_safe fn sift_lease_gen_cursor(loc: &sift_shm::RelFileLocator) -> Result<u64, SiftError>;
rs_safe fn sift_lease_page_drain(loc: &sift_shm::RelFileLocator, pages: &mut [u32; 32]) -> Result<usize, SiftError>;
rs_safe fn sift_lease_page_fill(pages: &[u32]) -> usize;
rs_safe fn sift_lease_page_recovered();
rs_safe fn sift_lease_page_room(loc: &sift_shm::RelFileLocator) -> Result<Option<bool>, SiftError>;
rs_safe fn lease_generations_take(loc: &sift_shm::RelFileLocator, n: u64) -> Result<Option<u64>, SiftError>;
rs_safe fn lease_pages_take(loc: &sift_shm::RelFileLocator, pages: &mut [u32]) -> Result<bool, SiftError>;
rs_safe fn sift_lease_retired_drain(loc: &sift_shm::RelFileLocator, pages: &mut [u32; 32]) -> Result<Option<usize>, SiftError>;
#[cfg(feature = "testing")]
rs_safe fn sift_lease_test_evict(loc: &sift_shm::RelFileLocator) -> Result<i32, SiftError>;
rs_safe fn sift_lease_vblock_cursor(loc: &sift_shm::RelFileLocator) -> Result<u64, SiftError>;
rs_safe fn manifest_invalidate(locator: &sift_shm::RelFileLocator) -> Result<(), SiftError>;
rs_safe fn sift_shm_manifest_register_invalidator(
    on_rel: core::option::Option<unsafe extern "C" fn(*const sift_shm::RelFileLocator)>,
    on_db: core::option::Option<unsafe extern "C" fn(u32)>,
);
}
