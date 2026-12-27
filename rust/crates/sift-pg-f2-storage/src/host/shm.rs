use super::*;
fn host() -> &'static ShmHost {
    &super::host().shm
}
sift_pg_base::host_table! {
ShmHost;
rs_unsafe fn sift_maint_req_merge(prev: *mut CMaintReq, req: *const CMaintReq);
rs_unsafe fn sift_comb_pool_init(pool: *mut CCombPool);
rs_unsafe fn sift_shm_dhash_delete(loc: *mut CDHashLocal, key: *const c_void, hash: u64) -> bool;
rs_unsafe fn sift_shm_dhash_delete_if(
    loc: *mut CDHashLocal,
    match_fn: unsafe extern "C" fn(*const c_void, *const c_void, *mut c_void) -> bool,
    arg: *mut c_void,
) -> u64;
rs_unsafe fn sift_shm_dhash_pin_or_insert(
    loc: *mut CDHashLocal,
    key: *const c_void,
    hash: u64,
    init_fn: core::option::Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
    init_arg: *mut c_void,
    pin: *mut CDHashPin,
    created: *mut bool,
) -> bool;
rs_unsafe fn sift_shm_dhash_unpin(loc: *mut CDHashLocal, pin: *mut CDHashPin);
rs_unsafe fn sift_lease_gen_cursor(loc: *const sift_shm::RelFileLocator) -> u64;
rs_unsafe fn sift_lease_page_drain(loc: *const sift_shm::RelFileLocator, blks: *mut u32) -> i32;
rs_unsafe fn sift_lease_page_fill(blks: *const u32, n: i32) -> i32;
rs_safe fn sift_lease_page_recovered();
rs_unsafe fn sift_lease_page_room(loc: *const sift_shm::RelFileLocator, lost: *mut bool) -> bool;
c_unsafe fn sift_lease_page_take(loc: *const sift_shm::RelFileLocator, blks: *mut u32, n: i32) -> bool;
rs_unsafe fn sift_lease_retired_drain(loc: *const sift_shm::RelFileLocator, pages: *mut u32) -> i32;
#[cfg(feature = "testing")]
rs_unsafe fn sift_lease_test_evict(loc: *const sift_shm::RelFileLocator) -> i32;
rs_unsafe fn sift_lease_vblock_cursor(loc: *const sift_shm::RelFileLocator) -> u64;
c_unsafe fn sift_shm_manifest_invalidate(locator: *const sift_shm::RelFileLocator);
rs_safe fn sift_shm_manifest_register_invalidator(
    on_rel: core::option::Option<unsafe extern "C" fn(*const sift_shm::RelFileLocator)>,
    on_db: core::option::Option<unsafe extern "C" fn(u32)>,
);
}
