use sift_pg_f2_storage::host::StorageRuntimeHost;
pub(super) const RUNTIME_HOST: StorageRuntimeHost = StorageRuntimeHost {
    sift_shm_manifest_invalidate: crate::sys::shm::manifest_epoch::sift_shm_manifest_invalidate,
    sift_cc_close: crate::sys::runtime::codec::sift_cc_close,
    sift_cc_rs_handle: crate::sys::runtime::codec::sift_cc_rs_handle,
};
