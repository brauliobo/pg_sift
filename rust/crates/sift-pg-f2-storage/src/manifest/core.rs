use super::rel_handle;
use crate::c::CAbiHost;
use crate::f2::manifest::edit::{Lock, PgBuf};
use sift_abi::HostRel;
use sift_f2_manifest::bounds::{BoundBytes, SIFT_BOUND_BYTES, bound_overlaps};
use sift_f2_manifest::check::check_manifest_directory_with_meta;
use sift_f2_manifest::meta::MetaPage;
pub unsafe extern "C" fn sift_manifest_overlaps(lo: *const u8, hi: *const u8, qlo: *const u8, qhi: *const u8) -> bool {
    unsafe {
        if lo.is_null() || hi.is_null() {
            return false;
        }
        let (lo_b, hi_b) = (&*lo.cast::<BoundBytes>(), &*hi.cast::<BoundBytes>());
        let qlo_b = qlo.cast::<BoundBytes>().as_ref();
        let qhi_b = qhi.cast::<BoundBytes>().as_ref();
        bound_overlaps(lo_b, hi_b, qlo_b, qhi_b)
    }
}
pub fn sift_rs_manifest_check(rel: &HostRel) -> Result<sift_f2_manifest::check::CheckReport, sift_host::SiftError> {
    let buf = PgBuf::lock_meta(rel, Lock::Share)?;
    let meta = MetaPage::decode(buf.page(), None, false)?;
    check_manifest_directory_with_meta(&CAbiHost, rel_handle(rel), &meta, false)
}
const _: () = assert!(SIFT_BOUND_BYTES == 40);
