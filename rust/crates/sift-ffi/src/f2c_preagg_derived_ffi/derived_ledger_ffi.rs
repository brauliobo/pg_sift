//! `ffi_guard!`-protected C-ABI exports backing `src/col/f2/derived/{ledger,ledger_epochs}.c`
//! via `#![forbid(unsafe_code)]` `sift-f2-derived::ledger_ops`.

use core::ffi::c_int;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_derived::ledger_ops::{
    check_legacy_link_page_header, cmp_epoch, compare_ledger_records, compute_ledger_publish_meta,
    cursor_is_before, epoch_of_part, merge_settled_epochs, payload_slack_bytes,
};
use sift_f2_wire::epoch_wire::{
    SiftDerivedEpoch as WireEpoch, SiftDerivedResumeCursor as WireResume,
};

use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use super::derived_abi::{SiftDerivedRecord, SiftDerivedResumeCursor};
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

/// Compares two derived records under `link_mode` (`sift_derived_record_cmp`).
///
/// # Safety
/// `a`, `b`, `out_cmp`, `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_record_cmp(
    link_mode: u8,
    a: *const SiftDerivedRecord,
    b: *const SiftDerivedRecord,
    out_cmp: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `a`, `b`, and `out_cmp` are valid per caller contract.
        let (ra, rb, oc) = unsafe { (&*a, &*b, &mut *out_cmp) };
        *oc = compare_ledger_records(
            link_mode,
            ra.link.src_gen,
            ra.link.derived_gen,
            ra.granule,
            rb.link.src_gen,
            rb.link.derived_gen,
            rb.granule,
        );
        Ok(())
    })
}

/// Validates a legacy derived link page header (`check_header` in `ledger.c`).
///
/// # Safety
/// `out_ok` and `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_check_legacy_link_header(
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

/// Computes payload slack bytes for a derived record (`record_slack` in `ledger.c`).
///
/// # Safety
/// `out_slack` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_payload_slack(
    derived_gen: u64,
    nbytes: u64,
    out_slack: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_slack` is writable.
        unsafe {
            *out_slack = payload_slack_bytes(derived_gen, nbytes);
        }
        Ok(())
    })
}

/// Evaluates `sift_derived_cursor_before` in safe Rust.
///
/// # Safety
/// `cursor`, `out_before`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_cursor_before(
    cursor: *const SiftDerivedResumeCursor,
    src_gen: u64,
    out_before: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `cursor` and `out_before` are valid.
        let (c, ob) = unsafe { (&*cursor, &mut *out_before) };
        let w = WireResume {
            src_gen: c.src_gen,
            granule: c.granule,
            flags: c.flags,
        };
        *ob = cursor_is_before(&w, src_gen);
        Ok(())
    })
}

/// Compares two `SiftDerivedEpoch`s canonically (`sift_derived_epoch_cmp`).
///
/// # Safety
/// `a`, `b`, `out_cmp`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_epoch_cmp(
    a: *const SiftDerivedEpoch,
    b: *const SiftDerivedEpoch,
    out_cmp: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `a`, `b`, `out_cmp` are valid.
        let (ea, eb, oc) = unsafe { (&*a, &*b, &mut *out_cmp) };
        *oc = cmp_epoch(&to_wire_epoch(ea), &to_wire_epoch(eb)) as c_int;
        Ok(())
    })
}

/// Builds a `SiftDerivedEpoch` from `(part_id, part)` (`sift_derived_epoch_of`).
///
/// # Safety
/// `part`, `out_epoch`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_epoch_of(
    part_id: u32,
    part: *const SiftPartDesc,
    out_epoch: *mut SiftDerivedEpoch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `part` and `out_epoch` are valid.
        let (p, oe) = unsafe { (&*part, &mut *out_epoch) };
        *oe = from_wire_epoch(epoch_of_part(
            part_id, p.part_gen, p.dv_blk, p.dv_gen, p.ndead, p.flags,
        ));
        Ok(())
    })
}

/// Merges `previous[..nprev]` and `settled[..nsettled]` into `out[..nprev+nsettled]`
/// (`merge_settled_epochs` in `ledger.c`).
///
/// # Safety
/// Input and output slices cover their lengths; `out_n`, `out_has_dv`, `err` valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_merge_settled_epochs(
    previous: *const SiftDerivedEpoch,
    nprev: u32,
    settled: *const SiftDerivedEpoch,
    nsettled: u32,
    out: *mut SiftDerivedEpoch,
    out_n: *mut u32,
    out_has_dv: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_MERGE_SETTLED_EPOCHS,
    );
    ffi_guard!(err, {
        let cap = (nprev as usize).saturating_add(nsettled as usize);
        // SAFETY: input/output arrays match caller lengths.
        let (prev_sl, set_sl, out_sl, on, odv) = unsafe {
            (
                opt_slice(previous, nprev as usize),
                opt_slice(settled, nsettled as usize),
                opt_slice_mut(out, cap),
                &mut *out_n,
                &mut *out_has_dv,
            )
        };
        let pw: Vec<WireEpoch> = prev_sl.iter().map(to_wire_epoch).collect();
        let sw: Vec<WireEpoch> = set_sl.iter().map(to_wire_epoch).collect();
        let (merged, has_dv) = merge_settled_epochs(&pw, &sw);
        let n = merged.len().min(out_sl.len());
        for (dst, src) in out_sl[..n].iter_mut().zip(merged.iter()) {
            *dst = from_wire_epoch(*src);
        }
        *on = n as u32;
        *odv = has_dv;
        Ok(())
    })
}

/// Computes updated metapage compat_flags, ro_compat_flags, and format_minor
/// (`sift_derived_ledger_write_below` in `ledger.c`).
///
/// # Safety
/// `compat_flags`, `ro_compat_flags`, `format_minor`, and `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_derived_ledger_publish_meta(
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
