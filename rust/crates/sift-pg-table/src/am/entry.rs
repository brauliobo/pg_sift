//! Live C-ABI cutover for `src/table/f2/am.c`.

use core::ffi::{c_char, c_void};
use sift_abi::pg::BLCKSZ;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::common::{TABLE_ERR_FEATURE_NOT_SUPPORTED, raise_pg_err};

use crate::leaf::am::am_index_validate_try as sift_r3_am_index_validate_try;
use crate::leaf::am::am_set_new_filelocator_try;
use crate::leaf::am::dml_blcksz;

/// Entrypoint for `sift_tbl_f2_relation_set_new_filelocator`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_relation_set_new_filelocator(
    rel: *mut HostRel,
    newloc: *const c_void,
    persistence: c_char,
    freeze_xid: *mut u32,
    minmulti: *mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: returns compiled `BLCKSZ`.
    let bs = dml_blcksz();
    if bs != (BLCKSZ as i32) {
        return Err(raise_pg_err(
            TABLE_ERR_FEATURE_NOT_SUPPORTED,
            "sift_table needs BLCKSZ 8192",
            Some(&format!("This server has BLCKSZ {bs}.")),
            Some("Use a PostgreSQL build with the default 8 kB block size."),
        ));
    }
    unsafe { am_set_new_filelocator_try(rel, newloc, persistence, freeze_xid, minmulti) }?;
    Ok(())
}

/// Entrypoint for `sift_tbl_f2_index_validate_scan`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_index_validate_scan(
    tbl: *mut c_void,
    idx: *mut HostRel,
    info: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    state: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: executes concurrent index validation scan inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_r3_am_index_validate_try(tbl, idx.cast(), info, snap.cast(), state)
        })
    }
}
