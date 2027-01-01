use super::*;
use sift_abi::handles::SiftCc;
fn host() -> &'static RuntimeHost {
    &super::host().runtime
}
sift_pg_base::host_table! {
RuntimeHost;
c_unsafe fn sift_shm_manifest_invalidate(locator: *const sift_shm::RelFileLocator);
c_unsafe fn sift_cc_close(c: *mut SiftCc);
rs_unsafe fn sift_cc_rs_handle(c: *const c_void) -> *mut c_void;
}
