use sift_pg_f2_storage::host::RuntimeHost;
pub(super) const RUNTIME_HOST: RuntimeHost = RuntimeHost {
    sift_cc_close: crate::sys::runtime::codec_bridge::sift_cc_close,
    sift_cc_rs_handle: crate::sys::runtime::codec_bridge::sift_cc_rs_handle,
};
