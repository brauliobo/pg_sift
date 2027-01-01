use super::*;
use sift_abi::handles::SiftCc;
#[derive(Debug)]
pub struct StorageRuntimeHost {
    pub sift_shm_manifest_invalidate: sift_pg_base::host_type!(c_unsafe, (*const sift_shm::RelFileLocator), ()),
    pub sift_cc_close: sift_pg_base::host_type!(c_unsafe, (*mut SiftCc), ()),
    pub sift_cc_rs_handle: sift_pg_base::host_type!(rs_unsafe, (*const c_void), *mut c_void),
}
