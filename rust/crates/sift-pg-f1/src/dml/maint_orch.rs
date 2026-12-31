use crate::dml::core::{dir_pressure_rs, maint_lock_rs};
use crate::dml::core_gscan::sift_rs_f1_load_reg_find;
use crate::dml::load_exec::{load_publish_c_rs, load_refused_c_rs};
use crate::dml::promote::promote_sealed;
use crate::dml::seg_maint::{freeze_groups_rs, merge_rs};
use crate::table::common::{tbl_pg_val, tbl_pg_void};
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
fn with_f1_maint_lock(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    oldest: u32,
    wait: bool,
    f: impl FnOnce() -> Result<c_int, SiftError>,
) -> Result<c_int, SiftError> {
    if !maint_lock_rs(rel, st, wait, oldest)? {
        return Ok(0);
    }
    let res = f();
    // SAFETY: this backend took the maintenance lock of the open relation above.
    unsafe { crate::table::f2::pg::sift_table_pg_maint_unlock(rel) };
    res
}
pub(crate) fn promote_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    oldest: u32,
    vacuum: bool,
) -> Result<c_int, SiftError> {
    with_f1_maint_lock(rel, st, oldest, vacuum, || {
        // SAFETY: `rel` is open, with `st` as its state.
        unsafe { promote_sealed(rel, st, oldest, vacuum) }
    })
}
pub(crate) fn settle_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    oldest: u32,
    wait: bool,
    steps: c_int,
) -> Result<c_int, SiftError> {
    with_f1_maint_lock(rel, st, oldest, wait, || {
        // SAFETY: `rel` is open, with `st` as its state.
        let promoted = unsafe { promote_sealed(rel, st, oldest, false) }?;
        freeze_groups_rs(rel, st, oldest)?;
        for _ in 0..steps {
            if !dir_pressure_rs(st) || merge_rs(rel, st, oldest)? == 0 {
                break;
            }
            crate::table::f2::leaf_fast::check_interrupts()?;
        }
        Ok(promoted)
    })
}
pub unsafe fn sift_tbl_promote(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    oldest: u32,
    vacuum: bool,
) -> c_int {
    unsafe { tbl_pg_val(rel, || promote_rs(rel, st, oldest, vacuum)) }
}
pub fn sift_tbl_bulk_load_pending(relid: u32) -> bool {
    let ld = sift_rs_f1_load_reg_find(relid);
    !ld.is_null() && !load_refused_c_rs(ld.cast())
}
pub fn sift_tbl_bulk_load_publish(relid: u32) {
    let ld = sift_rs_f1_load_reg_find(relid);
    if !ld.is_null() {
        unsafe { tbl_pg_void(ptr::null_mut(), || load_publish_c_rs(ld)) };
    }
}
