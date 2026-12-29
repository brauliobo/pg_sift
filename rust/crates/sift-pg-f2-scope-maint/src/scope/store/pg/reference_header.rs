use crate::scope::store::scan_storage::CSiftScopeStorage;
use sift_abi::ffi::CSiftManifestScopeRef;
pub(crate) unsafe fn sift_pg_scope_am_ref_header(
    st: *const CSiftScopeStorage,
    sref: *mut CSiftManifestScopeRef,
    hdr: *mut sift_f2_wire::caps::SiftDerivedLinkHeader,
    found_out: &mut bool,
    has_ref_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *has_ref_out = false;
        crate::scope::store::pg::host_try_copy(err, || {
            *has_ref_out = crate::scope::store::am_rt::sift_scope_am_ref_header(
                st.cast(),
                sref,
                hdr.cast(),
                found_out,
            )
        })
    })
}
