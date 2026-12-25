//! Live C-ABI cutover for `src/table/f2/am.c`.

use core::ffi::{c_char, c_int, c_void};
use sift_abi::pg::BLCKSZ;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::ffi_guard;
use crate::r3_tbl2_ffi::{R3_ERR_FEATURE_NOT_SUPPORTED, raise_pg_err};

use crate::r3_tbl2_ffi::pg_leaf::am::{
    am_copy_data_try as sift_r3_am_copy_data_try,
    am_copy_for_cluster_try as sift_r3_am_copy_for_cluster_try,
    am_estimate_size_try as sift_r3_am_estimate_size_try,
    am_index_build_try as sift_r3_am_index_build_try,
    am_index_validate_try as sift_r3_am_index_validate_try,
    am_rewrite_rows_try as sift_r3_am_rewrite_rows_try,
    am_set_new_filelocator_try as sift_r3_am_set_new_filelocator_try,
    am_truncate_try as sift_r3_am_truncate_try, dml_blcksz as sift_r3_dml_blcksz,
};

/// Entrypoint for `sift_tbl_f2_relation_set_new_filelocator`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_relation_set_new_filelocator(
    rel: *mut c_void,
    newloc: *const c_void,
    persistence: c_char,
    freeze_xid: *mut u32,
    minmulti: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: returns compiled `BLCKSZ`.
        let bs = unsafe { sift_r3_dml_blcksz() };
        if bs != (BLCKSZ as i32) {
            return Err(raise_pg_err(
                R3_ERR_FEATURE_NOT_SUPPORTED,
                "sift_table needs BLCKSZ 8192",
                Some(&format!("This server has BLCKSZ {bs}.")),
                Some("Use a PostgreSQL build with the default 8 kB block size."),
            ));
        }
        crate::guard::host_try(|eb| {
            // SAFETY: initializes new storage and metapage inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_am_set_new_filelocator_try(
                    rel,
                    newloc,
                    persistence,
                    freeze_xid,
                    minmulti,
                    eb,
                )
            }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_relation_nontransactional_truncate`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_relation_truncate(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: truncates relation and reinitializes metapage inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_am_truncate_try(rel, eb)) }
}

/// Entrypoint for `sift_tbl_f2_relation_copy_data`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_relation_copy_data(
    rel: *mut c_void,
    newloc: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: flushes and copies storage forks inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_am_copy_data_try(rel, newloc, eb)) }
}

/// Entrypoint for `sift_tbl_f2_relation_estimate_size`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_relation_estimate_size(
    rel: *mut c_void,
    attr_widths: *mut i32,
    pages: *mut u32,
    tuples: *mut f64,
    allvisfrac: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: computes planner size estimate inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_am_estimate_size_try(rel, attr_widths, pages, tuples, allvisfrac, eb)
        })
    }
}

/// Entrypoint for `sift_tbl_f2_rewrite_rows`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_rewrite_rows(
    old_tbl: *mut c_void,
    new_tbl: *mut c_void,
    oldest: u32,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: rewrites readable rows into Format 2.0 table inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_am_rewrite_rows_try(old_tbl, new_tbl, oldest, out, eb)
        })
    }
}

/// Entrypoint for `sift_tbl_f2_relation_copy_for_cluster`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_tbl_f2_relation_copy_for_cluster(
    old_tbl: *mut c_void,
    new_tbl: *mut c_void,
    oldest: u32,
    xid_cutoff: *mut u32,
    multi_cutoff: *mut u32,
    num_tuples: *mut f64,
    tups_vac: *mut f64,
    tups_dead: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: rewrites versions for VACUUM FULL / CLUSTER inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_am_copy_for_cluster_try(
                old_tbl,
                new_tbl,
                oldest,
                xid_cutoff,
                multi_cutoff,
                num_tuples,
                tups_vac,
                tups_dead,
                eb,
            )
        })
    }
}

/// Entrypoint for `sift_tbl_f2_index_build_range_scan`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_tbl_f2_index_build_range_scan(
    tbl: *mut c_void,
    idx: *mut c_void,
    info: *mut c_void,
    allow_sync: bool,
    progress: bool,
    start_blk: u32,
    numblks: u32,
    cb: *const c_void,
    cb_state: *mut c_void,
    scan: *mut c_void,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: executes index build scan inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_am_index_build_try(
                tbl, idx, info, allow_sync, progress, start_blk, numblks, cb, cb_state, scan, out,
                eb,
            )
        })
    }
}

/// Entrypoint for `sift_tbl_f2_index_validate_scan`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_index_validate_scan(
    tbl: *mut c_void,
    idx: *mut c_void,
    info: *mut c_void,
    snap: *mut c_void,
    state: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: executes concurrent index validation scan inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_am_index_validate_try(tbl, idx, info, snap, state, eb)
        })
    }
}
