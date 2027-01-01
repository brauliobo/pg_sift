use super::require_rel;
use crate::c::CAbiHost;
use crate::f2::manifest::edit::{Lock, PgBuf};
use sift_abi::HostRel;
use sift_f2_manifest::bounds::{BoundBytes, SIFT_BOUND_BYTES, bound_contains, bound_overlaps};
use sift_f2_manifest::check::check_manifest_directory_with_meta;
use sift_f2_manifest::meta::MetaPage;
pub unsafe fn sift_manifest_contains(lo: *const u8, hi: *const u8, key: *const u8) -> bool {
    if lo.is_null() || hi.is_null() || key.is_null() {
        return false;
    }
    let (lo_b, hi_b, key_b) =
        unsafe { (&*lo.cast::<BoundBytes>(), &*hi.cast::<BoundBytes>(), &*key.cast::<BoundBytes>()) };
    bound_contains(lo_b, hi_b, key_b)
}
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
pub unsafe fn sift_rs_manifest_check(
    rel: &HostRel,
    out_nparts: &mut u64,
    out_owner_visits: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rel_h = require_rel(rel.as_ptr(), "sift_rs_manifest_check")?;
        let buf0 = PgBuf::lock_meta(rel, Lock::Share)?;
        let meta = MetaPage::decode(buf0.page(), None, false)?;
        let report = check_manifest_directory_with_meta(&CAbiHost, rel_h, &meta, false)?;
        drop(buf0);
        *out_nparts = report.total_parts;
        if !out_owner_visits.is_null() {
            *out_owner_visits = u64::from(report.owner_root_visited);
            *out_owner_visits.add(1) = report.owner_nodes_visited;
            *out_owner_visits.add(2) = report.owner_slots_visited;
        }
        Ok(())
    }
}
const _: () = assert!(SIFT_BOUND_BYTES == 40);
