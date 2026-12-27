//! Live C-ABI cutover for `src/table/f2/scan_prune.c` and
//! `src/table/f2/scan_parallel.c`.

use core::ffi::c_void;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::ffi_guard;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScanRoot {
    pub block: u32,
    pub level: u16,
    pub version: u64,
}

use crate::pg_leaf::scan_prune::{
    pr_granule_try, pr_init_hook, pr_part, pr_rows_try as sift_r3_pr_rows_try, pr_slab,
    sp_freeze_parts, sp_reinit,
};

/// Entrypoint for `sift_tbl_f2_prune_part`.
///
/// # Safety
/// `p` (nullable) and `d` must be valid.
pub unsafe fn sift_rs_tbl_f2_prune_part(
    p: *const c_void,
    has_col_delta: bool,
    d: *const c_void,
) -> bool {
    if p.is_null() {
        return false;
    }
    // SAFETY: checks key-pruning eligibility and part overlap.
    unsafe { pr_part(p, has_col_delta, d) }
}

/// Entrypoint for `sift_tbl_f2_prune_slab`.
///
/// # Safety
/// `p` (nullable) and `tv` must be valid.
pub unsafe fn sift_rs_tbl_f2_prune_slab(p: *const c_void, tv: *const c_void) -> bool {
    if p.is_null() {
        return false;
    }
    // SAFETY: checks L0 slab bounds against key set and time window.
    unsafe { pr_slab(p, tv) }
}

/// Entrypoint for `sift_tbl_f2_prune_granule`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_prune_granule(
    p: *const c_void,
    rel: *mut HostRel,
    store: *const c_void,
    pin: *mut c_void,
    g: u32,
    gm: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { pr_granule_try(p, rel, store, pin, g, gm, out) }?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_prune_rows`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_prune_rows(
    p: *const c_void,
    gb: *mut c_void,
    sel: *mut u64,
    out: *mut u16,
) -> Result<(), sift_host::SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: evaluates pre-slot row predicates inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_pr_rows_try(p, gb, sel, out, eb) }
    })?;
    Ok(())
}

/// Entrypoint for `sift_tbl_f2_prune_init`.
pub fn sift_rs_tbl_f2_prune_init() {
    // SAFETY: installs ExecutorStart hook once at `_PG_init`.
    unsafe { pr_init_hook() };
}

/// Entrypoint for `sift_scan_freeze_parts`.
///
/// # Safety
/// `par` and `view` must be valid.
pub unsafe fn sift_rs_scan_freeze_parts(par: *mut c_void, view: *const c_void, end: usize) {
    // SAFETY: copies frozen partition references and CDDIR entries into DSM.
    unsafe { sp_freeze_parts(par, view, end) };
}

/// Entrypoint for `sift_tbl_f2_parallelscan_reinitialize`.
///
/// # Safety
/// `pscan` must be valid.
pub unsafe fn sift_rs_tbl_f2_parallelscan_reinitialize(pscan: *mut c_void) {
    // SAFETY: resets parallel scan cursor/window state.
    unsafe { sp_reinit(pscan) };
}
