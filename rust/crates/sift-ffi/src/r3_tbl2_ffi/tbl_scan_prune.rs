//! Live C-ABI cutover for `src/table/f2/scan_prune.c` and
//! `src/table/f2/scan_parallel.c`.

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::ffi_guard;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScanRoot {
    pub block: u32,
    pub level: u16,
    pub version: u64,
}

use crate::r3_tbl2_ffi::pg_leaf::scan_prune::{
    pr_granule_try as sift_r3_pr_granule_try, pr_init_hook as sift_r3_pr_init_hook,
    pr_part as sift_r3_pr_part, pr_rows_try as sift_r3_pr_rows_try, pr_slab as sift_r3_pr_slab,
    pr_spans_try as sift_r3_pr_spans_try, sp_freeze_parts as sift_r3_sp_freeze_parts,
    sp_freeze_required_try as sift_r3_sp_freeze_required_try,
    sp_next_partition_try as sift_r3_sp_next_partition_try,
    sp_read_root_try as sift_r3_sp_read_root_try, sp_reinit as sift_r3_sp_reinit,
};

/// Entrypoint for `sift_tbl_f2_prune_part`.
///
/// # Safety
/// `p` (nullable) and `d` must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_prune_part(
    p: *const c_void,
    has_col_delta: bool,
    d: *const c_void,
) -> bool {
    if p.is_null() {
        return false;
    }
    // SAFETY: checks key-pruning eligibility and part overlap.
    unsafe { sift_r3_pr_part(p, has_col_delta, d) }
}

/// Entrypoint for `sift_tbl_f2_prune_slab`.
///
/// # Safety
/// `p` (nullable) and `tv` must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_prune_slab(p: *const c_void, tv: *const c_void) -> bool {
    if p.is_null() {
        return false;
    }
    // SAFETY: checks L0 slab bounds against key set and time window.
    unsafe { sift_r3_pr_slab(p, tv) }
}

/// Entrypoint for `sift_tbl_f2_prune_spans`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_tbl_f2_prune_spans(
    p: *const c_void,
    rel: *mut c_void,
    store: *mut c_void,
    entry: *const c_void,
    has_col_delta: bool,
    d: *const c_void,
    spans: *mut c_void,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: computes granule spans inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_pr_spans_try(p, rel, store, entry, has_col_delta, d, spans, out, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_prune_granule`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_prune_granule(
    p: *const c_void,
    rel: *mut c_void,
    store: *const c_void,
    pin: *mut c_void,
    g: u32,
    gm: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: evaluates zone/dict/skip pruning inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_pr_granule_try(p, rel, store, pin, g, gm, out, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_prune_rows`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_prune_rows(
    p: *const c_void,
    gb: *mut c_void,
    sel: *mut u64,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: evaluates pre-slot row predicates inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_pr_rows_try(p, gb, sel, out, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_prune_init`.
pub(crate) fn sift_rs_tbl_f2_prune_init() {
    // SAFETY: installs ExecutorStart hook once at `_PG_init`.
    unsafe { sift_r3_pr_init_hook() };
}

/// Entrypoint for `sift_scan_freeze_required`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_scan_freeze_required(
    rel: *mut c_void,
    store: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: checks structural read and flushes L0 slabs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_sp_freeze_required_try(rel, store, out, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_scan_freeze_parts`.
///
/// # Safety
/// `par` and `view` must be valid.
pub(crate) unsafe fn sift_rs_scan_freeze_parts(par: *mut c_void, view: *const c_void, end: usize) {
    // SAFETY: copies frozen partition references and CDDIR entries into DSM.
    unsafe { sift_r3_sp_freeze_parts(par, view, end) };
}

/// Entrypoint for `sift_tbl_f2_read_root`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_read_root(
    rel: *mut c_void,
    out: *mut CScanRoot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: reads partdir root from metapage inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_sp_read_root_try(rel, out, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_parallelscan_reinitialize`.
///
/// # Safety
/// `pscan` must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_parallelscan_reinitialize(pscan: *mut c_void) {
    // SAFETY: resets parallel scan cursor/window state.
    unsafe { sift_r3_sp_reinit(pscan) };
}

/// Entrypoint for `sift_scan_next_partition`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_scan_next_partition(
    rel: *mut c_void,
    root: CScanRoot,
    cursor: *mut c_void,
    work: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: advances directory cursor to next partition inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_sp_next_partition_try(rel, root, cursor, work, out, eb) }
        })?;
        Ok(())
    })
}
