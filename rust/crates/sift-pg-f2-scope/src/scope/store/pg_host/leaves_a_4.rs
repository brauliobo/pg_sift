//! Thin Rust leaf wrappers backed by `sift_f2s_pg_query`, `sift_f2s_pg_op_a`,
//! `sift_f2s_phase_visit`, `pl_cte_leaf`, `c_host`, and Rust-owned statics.

use sift_abi::ffi::CSiftManifestScopeRef;
use sift_abi::{SiftErrBuf, SiftStatus};

use super::super::scan_storage::CSiftScopeStorage;

pub(crate) unsafe fn sift_pg_scope_am_ref_header(
    st: *const CSiftScopeStorage,
    sref: *mut CSiftManifestScopeRef,
    hdr: *mut sift_f2_wire::caps::SiftDerivedLinkHeader,
    found_out: *mut bool,
    has_ref_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *has_ref_out = false;
        super::host_try_copy(
            || {
                *has_ref_out = super::super::am_rt::sift_scope_am_ref_header(
                    st.cast(),
                    sref.cast(),
                    hdr.cast(),
                    found_out,
                );
            },
            err,
        )
    }
}
