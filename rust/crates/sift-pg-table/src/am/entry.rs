use crate::common::{TABLE_ERR_FEATURE_NOT_SUPPORTED, raise_pg_err};
use crate::leaf::am::am_index_validate_try as sift_r3_am_index_validate_try;
use crate::leaf::am::{am_set_new_filelocator_try, dml_blcksz};
use core::ffi::{c_char, c_void};
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
pub unsafe fn sift_rs_tbl_f2_relation_set_new_filelocator(
    rel: *mut HostRel,
    newloc: *const c_void,
    persistence: c_char,
    freeze_xid: *mut u32,
    minmulti: *mut u32,
) -> Result<(), sift_host::SiftError> {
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
pub unsafe fn sift_rs_tbl_f2_index_validate_scan(
    tbl: *mut c_void,
    idx: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    snap: *mut sift_abi::HostSnap,
    state: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_r3_am_index_validate_try(tbl.cast(), idx.cast(), info.cast(), snap.cast(), state)
        })
    }
}
