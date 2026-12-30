use crate::scope::store::scan_storage::CSiftScopeStorage;
use sift_abi::ffi::CSiftManifestScopeRef;
#[inline]
pub(crate) unsafe fn sift_pg_scope_am_ref_header(
    st: *const CSiftScopeStorage,
    sref: *mut CSiftManifestScopeRef,
    hdr: *mut sift_f2_wire::caps::SiftDerivedLinkHeader,
    found_out: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    let mut has_ref = false;
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            has_ref = crate::scope::store::am_rt::sift_scope_am_ref_header(
                st.cast(),
                sref,
                hdr.cast(),
                found_out,
            )
        })
    }?;
    Ok(has_ref)
}
