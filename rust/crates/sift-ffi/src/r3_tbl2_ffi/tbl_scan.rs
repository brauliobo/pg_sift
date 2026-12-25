//! Live C-ABI cutover for `src/table/f2/scan.c`.

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::ffi_guard;
use crate::guard::host_try;

use crate::r3_tbl2_ffi::pg_leaf::scan::{
    sc_analyze_next_block_try as sift_r3_sc_analyze_next_block_try,
    sc_analyze_next_tuple_try as sift_r3_sc_analyze_next_tuple_try,
    sc_begin_try as sift_r3_sc_begin_try, sc_end_try as sift_r3_sc_end_try,
    sc_next_try as sift_r3_sc_next_try, sc_page_try as sift_r3_sc_page_try,
    sc_par_estimate_try as sift_r3_sc_par_estimate_try, sc_par_init_try as sift_r3_sc_par_init_try,
    sc_rescan_try as sift_r3_sc_rescan_try, sc_set_snapshot_try as sift_r3_sc_set_snapshot_try,
    sc_set_tidrange_try as sift_r3_sc_set_tidrange_try,
    sc_tid_valid_try as sift_r3_sc_tid_valid_try,
    sc_validate_window_try as sift_r3_sc_validate_window_try,
};

/// Entrypoint for `sift_tbl_f2_parallelscan_estimate`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_parallelscan_estimate(
    rel: *mut c_void,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: estimates DSM parallel scan size inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_sc_par_estimate_try(rel, out, eb) })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_parallelscan_initialize`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_parallelscan_initialize(
    rel: *mut c_void,
    pscan: *mut c_void,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: initializes DSM parallel scan descriptor inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_sc_par_init_try(rel, pscan, out, eb) })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_scan_begin`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_tbl_f2_scan_begin(
    rel: *mut c_void,
    snap: *mut c_void,
    nkeys: c_int,
    key: *mut c_void,
    pscan: *mut c_void,
    flags: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: opens table scan descriptor inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_sc_begin_try(rel, snap, nkeys, key, pscan, flags, out, eb)
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_scan_set_snapshot`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_set_snapshot(
    scan: *mut c_void,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: updates scan snapshot and visibility state inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_sc_set_snapshot_try(scan, snap, eb) })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_scan_end`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_end(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: releases scan resources inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_sc_end_try(scan, eb) })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_scan_rescan`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_rescan(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: resets scan state and flushes host pending if needed inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_sc_rescan_try(scan, eb) })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_scan_getnextslot` and `sift_tbl_f2_scan_getnextslot_tidrange`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_getnextslot(
    scan: *mut c_void,
    dir: c_int,
    slot: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: advances scan to next visible tuple inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_sc_next_try(scan, dir, slot, out, eb) })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_scan_set_tidrange`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_set_tidrange(
    scan: *mut c_void,
    mintid: u64,
    maxtid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: applies TID range bounds to scan inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_sc_set_tidrange_try(scan, mintid, maxtid, eb) })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_validate_window`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_validate_window(
    scan: *mut c_void,
    lo: *mut c_void,
    hi: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: advances validation TID window inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_sc_validate_window_try(scan, lo, hi, eb) })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_scan_analyze_next_block`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_analyze_next_block(
    scan: *mut c_void,
    stream: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: selects next ANALYZE block range inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_sc_analyze_next_block_try(scan, stream, out, eb) })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_scan_analyze_next_tuple`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_analyze_next_tuple(
    scan: *mut c_void,
    liverows: *mut f64,
    deadrows: *mut f64,
    slot: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: fetches next ANALYZE tuple inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_sc_analyze_next_tuple_try(scan, liverows, deadrows, slot, out, eb)
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_scan_page`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_scan_page(
    scan: *mut c_void,
    create: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: returns or lazily opens `SiftTblF2Page` inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_sc_page_try(scan, create, out, eb) })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_tuple_tid_valid`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_tuple_tid_valid(
    scan: *mut c_void,
    blk: u32,
    off: u16,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validates TID bounds against `nvblocks_clamped` inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_sc_tid_valid_try(scan, blk, off, out, eb) })?;
        Ok(())
    })
}
