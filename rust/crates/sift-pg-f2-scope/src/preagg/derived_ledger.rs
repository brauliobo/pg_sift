//! `ffi_guard!`-protected C-ABI exports backing `src/col/f2/derived/{ledger,ledger_epochs}.c`
//! via `#![forbid(unsafe_code)]` `sift-f2-derived::ledger_ops`.

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_derived::ledger_ops::{check_legacy_link_page_header, compute_ledger_publish_meta};
use sift_f2_wire::epoch_wire::SiftDerivedEpoch as WireEpoch;

use crate::ffi_guard;

use super::derived_epochs::SiftDerivedEpoch;

#[inline]
pub(super) fn to_wire_epoch(e: &SiftDerivedEpoch) -> WireEpoch {
    WireEpoch {
        src_gen: e.src_gen,
        dv_gen: e.dv_gen,
        ndead: e.ndead,
        part_id: e.part_id,
        settled: e.settled,
    }
}

#[inline]
pub(super) fn from_wire_epoch(e: WireEpoch) -> SiftDerivedEpoch {
    SiftDerivedEpoch {
        src_gen: e.src_gen,
        dv_gen: e.dv_gen,
        ndead: e.ndead,
        part_id: e.part_id,
        settled: e.settled,
    }
}

/// Validates a legacy derived link page header (`check_header` in `ledger.c`).
///
/// # Safety
/// `out_ok` and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_derived_check_legacy_link_header(
    page_used: usize,
    link_header_size: usize,
    legacy_record_bytes: usize,
    link_cap: usize,
    n: u16,
    derived_state: u8,
    link_mode: u8,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_ok` is writable.
        unsafe {
            *out_ok = check_legacy_link_page_header(
                page_used,
                link_header_size,
                legacy_record_bytes,
                link_cap,
                n,
                derived_state,
                link_mode,
            );
        }
        Ok(())
    })
}

/// Computes updated metapage compat_flags, ro_compat_flags, and format_minor
/// (`sift_derived_ledger_write_below` in `ledger.c`).
///
/// # Safety
/// `compat_flags`, `ro_compat_flags`, `format_minor`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_derived_ledger_publish_meta(
    compat_flags: *mut u64,
    ro_compat_flags: *mut u64,
    format_minor: *mut u16,
    directory: bool,
    v3: bool,
    v4: bool,
    has_diag: bool,
    has_lookup_refs: bool,
    has_slices: bool,
    has_contrib_node: bool,
    link_mode: u8,
    corr_ack_seq: u64,
    next_slice_id: u32,
    links_base_rows: bool,
    scope_absorbed: bool,
    f25_write_allowed: bool,
    f24_write_allowed: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: output pointers are valid and writable.
        let (cf, rcf, fm) = unsafe {
            (
                &mut *compat_flags,
                &mut *ro_compat_flags,
                &mut *format_minor,
            )
        };
        let res = compute_ledger_publish_meta(
            *cf,
            *rcf,
            *fm,
            directory,
            v3,
            v4,
            has_diag,
            has_lookup_refs,
            has_slices,
            has_contrib_node,
            link_mode,
            corr_ack_seq,
            next_slice_id,
            links_base_rows,
            scope_absorbed,
            f25_write_allowed,
            f24_write_allowed,
        );
        *cf = res.compat_flags;
        *rcf = res.ro_compat_flags;
        *fm = res.format_minor;
        Ok(())
    })
}
