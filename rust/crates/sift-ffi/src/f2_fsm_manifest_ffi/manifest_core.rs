//! Live C-ABI FFI exports backed by `sift-f2-manifest` + `CAbiHost` for
//! `PartDir`, `PartList`, `MetaPage` counters, and structural `sift_manifest_check`,
//! replacing `src/core/f2/manifest/{check.c,counters.c}`.

use core::slice;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::bounds::{BoundBytes, SIFT_BOUND_BYTES, bound_contains, bound_overlaps};
use sift_f2_manifest::check::check_manifest_directory;
use sift_f2_manifest::partdir::build_initial_partdir_root;
use sift_f2_manifest::partlist::format_partlist_checkpoint_page;
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftPartDesc};
use sift_host::{BlockNo, SiftError};

use crate::c_host::CAbiHost;
use crate::ffi_guard;

use super::{page_mut, require_rel};

/// Direct C-ABI export replacing `sift_partdir_build_root` (`src/core/f2/manifest/manifest.c`).
///
/// # Safety
/// `page` must point to a writable `SIFT_RS_BLCKSZ`-byte page buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_partdir_build_root(page: *mut u8, tail_backed: bool) {
    // SAFETY: caller provides a writable BLCKSZ page buffer.
    if let Ok(buf) = unsafe { page_mut(page, "sift_partdir_build_root") } {
        let _ = build_initial_partdir_root(buf, tail_backed);
    }
}

/// Direct C-ABI export replacing `sift_manifest_contains` (`src/core/f2/manifest/part_edit.c`).
///
/// # Safety
/// `lo`, `hi`, and `key` must each point to `SIFT_BOUND_BYTES` (40) readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_contains(
    lo: *const u8,
    hi: *const u8,
    key: *const u8,
) -> bool {
    if lo.is_null() || hi.is_null() || key.is_null() {
        return false;
    }
    // SAFETY: caller guarantees each bound pointer holds `SIFT_BOUND_BYTES` readable bytes.
    let lo_b = unsafe { &*lo.cast::<BoundBytes>() };
    // SAFETY: caller guarantees `hi` holds `SIFT_BOUND_BYTES` readable bytes.
    let hi_b = unsafe { &*hi.cast::<BoundBytes>() };
    // SAFETY: caller guarantees `key` holds `SIFT_BOUND_BYTES` readable bytes.
    let key_b = unsafe { &*key.cast::<BoundBytes>() };
    bound_contains(lo_b, hi_b, key_b)
}

/// Direct C-ABI export replacing `sift_manifest_overlaps` (`src/core/f2/manifest/manifest.c`).
///
/// # Safety
/// `lo` and `hi` must point to `SIFT_BOUND_BYTES` readable bytes; `qlo` and `qhi` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_overlaps(
    lo: *const u8,
    hi: *const u8,
    qlo: *const u8,
    qhi: *const u8,
) -> bool {
    if lo.is_null() || hi.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `lo` and `hi` point to `SIFT_BOUND_BYTES` readable bytes.
    let lo_b = unsafe { &*lo.cast::<BoundBytes>() };
    // SAFETY: caller guarantees `hi` points to `SIFT_BOUND_BYTES` readable bytes.
    let hi_b = unsafe { &*hi.cast::<BoundBytes>() };
    // SAFETY: `qlo` is optional; when non-null it points to `SIFT_BOUND_BYTES` readable bytes.
    let qlo_b = unsafe { qlo.cast::<BoundBytes>().as_ref() };
    // SAFETY: `qhi` is optional; when non-null it points to `SIFT_BOUND_BYTES` readable bytes.
    let qhi_b = unsafe { qhi.cast::<BoundBytes>().as_ref() };
    bound_overlaps(lo_b, hi_b, qlo_b, qhi_b)
}

/// Live `sift_manifest_check` backed by `sift_f2_manifest::check::check_manifest_directory`
/// over `CAbiHost`, replacing `src/core/f2/manifest/check.c`.
///
/// When `out_owner_visits` is non-null, writes `[root_visited, nodes_visited, slots_visited]`
/// so the C host bridge records the matching `core.manifest.{ownership,inspect}` phase visits.
///
/// # Safety
/// `rel` must be a valid `HostRel`; `out_nparts` must be writable; `out_owner_visits` may be null
/// or point to 3 writable `u64`s; `err` null or writable.
pub unsafe extern "C" fn sift_rs_manifest_check(
    rel: *mut HostRel,
    out_nparts: *mut u64,
    out_owner_visits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_nparts.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_manifest_check: out_nparts must not be null".to_owned(),
            });
        }
        let rel_h = require_rel(rel, "sift_rs_manifest_check")?;
        let (_meta, report) = check_manifest_directory(&CAbiHost, rel_h, false)?;
        // SAFETY: `out_nparts` is non-null and writable per caller contract.
        unsafe { *out_nparts = report.total_parts };
        if !out_owner_visits.is_null() {
            // SAFETY: caller guarantees `out_owner_visits` has 3 writable `u64` slots.
            unsafe {
                *out_owner_visits = u64::from(report.owner_root_visited);
                *out_owner_visits.add(1) = report.owner_nodes_visited;
                *out_owner_visits.add(2) = report.owner_slots_visited;
            }
        }
        Ok(())
    })
}

/// Formats one sealed `PLST` checkpoint page into `img`.
///
/// # Safety
/// `img` must be a writable BLCKSZ page; `parts` holds `nparts` readable descriptors; `anchor` optional.
pub(crate) unsafe fn sift_rs_partlist_format_page(
    img: *mut u8,
    part_id: u64,
    generation: u64,
    next_blk: u32,
    parts: *const SiftPartDesc,
    nparts: i32,
    anchor: *const SiftColDeltaAnchor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `img` is a writable BLCKSZ buffer per caller contract.
        let page = unsafe { page_mut(img, "sift_rs_partlist_format_page") }?;
        let slice = if nparts <= 0 || parts.is_null() {
            &[][..]
        } else {
            // SAFETY: caller guarantees `parts` holds `nparts` readable descriptors.
            unsafe { slice::from_raw_parts(parts, nparts as usize) }
        };
        // SAFETY: `anchor` is optional; valid when non-null.
        let anc = unsafe { anchor.as_ref() };
        format_partlist_checkpoint_page(
            page,
            part_id,
            generation,
            slice,
            BlockNo::new(next_blk),
            anc,
        )
    })
}

/// Compile-time guard ensuring bound size matches C `SIFT_BOUND_BYTES`.
const _: () = assert!(SIFT_BOUND_BYTES == 40);
