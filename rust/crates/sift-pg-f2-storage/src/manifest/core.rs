use super::{page_mut, require_rel};
use crate::c::CAbiHost;
use crate::f2::manifest::pg_io::{BUFFER_LOCK_SHARE, PgBuf};
use core::slice;
use sift_abi::HostRel;
use sift_f2_manifest::bounds::{BoundBytes, SIFT_BOUND_BYTES, bound_contains, bound_overlaps};
use sift_f2_manifest::check::check_manifest_directory_with_meta;
use sift_f2_manifest::meta::MetaPage;
use sift_f2_manifest::partdir::build_initial_partdir_root;
use sift_f2_manifest::partlist::format_partlist_checkpoint_page;
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftPartDesc};
use sift_host::BlockNo;
pub unsafe fn sift_partdir_build_root(page: *mut u8, tail_backed: bool) {
    if let Ok(buf) = unsafe { page_mut(page, "sift_partdir_build_root") } {
        let _ = build_initial_partdir_root(buf, tail_backed);
    }
}
pub unsafe fn sift_manifest_contains(lo: *const u8, hi: *const u8, key: *const u8) -> bool {
    if lo.is_null() || hi.is_null() || key.is_null() {
        return false;
    }
    let (lo_b, hi_b, key_b) = unsafe {
        (
            &*lo.cast::<BoundBytes>(),
            &*hi.cast::<BoundBytes>(),
            &*key.cast::<BoundBytes>(),
        )
    };
    bound_contains(lo_b, hi_b, key_b)
}
pub unsafe extern "C" fn sift_manifest_overlaps(
    lo: *const u8,
    hi: *const u8,
    qlo: *const u8,
    qhi: *const u8,
) -> bool {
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
    rel: *mut HostRel,
    out_nparts: &mut u64,
    out_owner_visits: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rel_h = require_rel(rel, "sift_rs_manifest_check")?;
        let buf0 = PgBuf::lock_meta(rel, BUFFER_LOCK_SHARE)?;
        let meta = MetaPage::decode(buf0.bytes(), None, false)?;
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
pub(crate) unsafe fn sift_rs_partlist_format_page(
    img: *mut u8,
    part_id: u64,
    generation: u64,
    next_blk: u32,
    parts: *const SiftPartDesc,
    nparts: i32,
    anchor: *const SiftColDeltaAnchor,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let page = page_mut(img, "sift_rs_partlist_format_page")?;
        let slice = if nparts <= 0 || parts.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(parts, nparts as usize)
        };
        let anc = anchor.as_ref();
        format_partlist_checkpoint_page(
            page,
            part_id,
            generation,
            slice,
            BlockNo::new(next_blk),
            anc,
        )
    }
}
const _: () = assert!(SIFT_BOUND_BYTES == 40);
