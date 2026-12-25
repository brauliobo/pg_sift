//! Format 1 segment global-order core FFI entrypoints (`src/col/f1/seg/gorder.c` part 1).

use super::gorder_core::*;
use crate::am_table_ffi::f1_gorder_seek::SiftCGOrdGrpC;
use crate::r3_f1_bm_ffi::seg::{GOrdLeafC, SiftCGOrdBufC, SiftColSegmentC, seg_corrupt};
use core::ffi::c_int;
use sift_abi::{SiftErrBuf, SiftStatus};

/* ---------- FFI entrypoints ---------- */

/// FFI entrypoint for `sift_cseg_gorder_slot`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_gorder_slot(
    seg: *mut SiftColSegmentC,
    col: c_int,
    grouped: bool,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_gorder_slot_impl`.
        let s = unsafe { cseg_gorder_slot_impl(seg, col, grouped)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = s };
        Ok(())
    })
}

/// FFI entrypoint for `seg_gord_probe_ok`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_seg_gord_probe_ok(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_probe_ok_impl`.
        let ok = unsafe { seg_gord_probe_ok_impl(seg, g, col)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = ok };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_gorder(
    seg: *mut SiftColSegmentC,
    col: c_int,
    entries: *mut u32,
    values: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
        let g = unsafe { gord_leaf(seg, col)? };
        if g.is_null()
            // SAFETY: `g` is valid and non-null per caller contract.
            || unsafe { (*g).hdr.vtotal } != 0
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_probe_ok_impl`.
            || !unsafe { seg_gord_probe_ok_impl(seg, g, col)? }
        {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: `g` is valid and non-null per caller contract.
        unsafe {
            *entries = (*g).hdr.entries;
            *values = (*g).hdr.values;
            *out = true;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_compact`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_gorder_compact(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
        let g = unsafe { gord_leaf(seg, col)? };
        // SAFETY: `g` is valid and non-null per caller contract.
        unsafe { *out = !g.is_null() && (*g).hdr.quant != 0 };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_ends`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_gorder_ends(
    seg: *mut SiftColSegmentC,
    col: c_int,
    entries: *mut u32,
    values: *mut u32,
    head: *mut u32,
    vtotal: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
        let g = unsafe { gord_leaf(seg, col)? };
        if g.is_null()
            // SAFETY: `g` is valid and non-null per caller contract.
            || unsafe { (*g).hdr.vtotal == 0 || (*g).hdr.gcol >= 0 || (*g).hdr.strbytes != 0 }
        {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: `g` is valid and non-null per caller contract.
        unsafe {
            *entries = (*g).hdr.entries;
            *values = (*g).hdr.values;
            *head = (*g).hdr.head;
            *vtotal = (*g).hdr.vtotal;
            *out = true;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_fill`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_gorder_fill(
    seg: *mut SiftColSegmentC,
    col: c_int,
    p: u32,
    w: u32,
    buf: *mut SiftCGOrdBufC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_fill_impl`.
        unsafe { gord_fill_impl(seg, col, p, w, w != u32::MAX, &mut *buf) }
    })
}

/// FFI entrypoint for `sift_cseg_gorder_chunk`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_gorder_chunk(
    seg: *mut SiftColSegmentC,
    col: c_int,
    c: u32,
    key: *mut i64,
    addr: *mut u64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_gorder_head_impl`.
        let n = unsafe { cseg_gorder_head_impl(seg, col, c, u32::MAX, key, addr)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = n };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_group`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_gorder_group(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
        let g = unsafe { gord_leaf(seg, col)? };
        // SAFETY: `g` is valid and non-null per caller contract.
        unsafe { *out = if g.is_null() { -1 } else { (*g).hdr.gcol } };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_range`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_gorder_range(
    seg: *mut SiftColSegmentC,
    col: c_int,
    group: i64,
    vs: *mut u32,
    ve: *mut u32,
    ns: *mut u32,
    ne: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_gorder_range_impl`.
        unsafe { cseg_gorder_range_impl(seg, col, group, vs, ve, ns, ne) }
    })
}

/// FFI entrypoint for `sift_cseg_gorder_ngroups`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_gorder_ngroups(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `gord_leaf`.
        let g = unsafe { gord_leaf(seg, col)? };
        if g.is_null() {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} is not there."
            )));
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `if`.
        unsafe {
            *out = if (*g).hdr.gcol < 0 {
                1
            } else {
                (*g).hdr.ngroups
            };
        }
        Ok(())
    })
}

/// FFI entrypoint for `seg_gord_grp_read`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_seg_gord_grp_read(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    i: u32,
    n: u32,
    out: *mut SiftCGOrdGrpC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_gord_grp_read_impl`.
        unsafe { seg_gord_grp_read_impl(seg, g, col, i, n, out) }
    })
}

/// FFI entrypoint for `sift_cseg_gorder_group_at`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_gorder_group_at(
    seg: *mut SiftColSegmentC,
    col: c_int,
    gi: u32,
    group: *mut i64,
    vs: *mut u32,
    ve: *mut u32,
    ns: *mut u32,
    ne: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_gorder_group_at_impl`.
        unsafe { cseg_gorder_group_at_impl(seg, col, gi, group, vs, ve, ns, ne) }
    })
}
