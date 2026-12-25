//! Live C-ABI vacuum index batch, col_delta fold, and F2 cost helpers, backed by
//! `#![forbid(unsafe_code)]` `sift_table_f2::{vacuum, scan}`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_table_am::cost::SIFT_TBL_COST_UNIT_US;
use sift_table_f2::scan::tbl_f2_fetch_cost;
use sift_table_f2::vacuum::tbl_vacuum_tid_limit;

use crate::f1_tbl_dml_ffi::f2_lock_vm_vac::CItemPointerData;
use crate::guard::host_try;
use crate::r3_tbl2_ffi::tbl_cache_util::{
    sift_rs_f2_orphan_batch_free, sift_rs_f2_orphan_batch_new, sift_rs_f2_orphan_batch_take,
};
use crate::r3_tbl2_ffi::{R3_ERR_OBJ_NOT_PREREQ, cstr_str, raise_pg_err, tbl_pg_void};

#[repr(C)]
#[derive(Debug)]
pub struct CSiftVacOrphanBatch {
    pub limit: u64,
    pub rs: *mut c_void,
    pub deferred: bool,
}

use crate::r3_tbl2_ffi::pg_leaf::vm::{
    maint_step_info as sift_pg_maint_step_info,
    vm_fold_col_deltas_try as sift_pg_vm_fold_col_deltas_try,
};

unsafe extern "C" {
    fn sift_pg_tbl_rel_name(rel: *mut c_void) -> *const c_char;
}

/// Computes the budgeted dead-TID limit for a maintenance vacuum step.
pub fn sift_rs_tbl_vacuum_tid_limit(
    step_active: bool,
    step_spent: bool,
    used_bytes: u64,
    cap: u64,
    nindexes: c_int,
) -> u64 {
    tbl_vacuum_tid_limit(step_active, step_spent, used_bytes, cap, nindexes)
}

/// Computes the F2 index fetch cost for an `IndexPath`.
pub fn sift_rs_tbl_f2_fetch_cost(
    is_index_only: bool,
    nrows: f64,
    nattrs: c_int,
    bounded_key_follows_storage: bool,
) -> f64 {
    tbl_f2_fetch_cost(
        is_index_only,
        nrows,
        nattrs,
        bounded_key_follows_storage,
        SIFT_TBL_COST_UNIT_US,
    )
}

/// Direct C-ABI entrypoint `sift_tbl_f2_fetch_cost_eval` for `f2_fetch_cost_cb`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_f2_fetch_cost_eval(
    is_index_only: bool,
    nrows: f64,
    nattrs: c_int,
    bounded_key_follows_storage: bool,
) -> f64 {
    sift_rs_tbl_f2_fetch_cost(is_index_only, nrows, nattrs, bounded_key_follows_storage)
}

/// Direct C-ABI entrypoint `sift_tbl_vacuum_tid_limit`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_vacuum_tid_limit(cap: u64, nindexes: c_int) -> u64 {
    let mut active = false;
    let mut spent = false;
    let mut bytes = 0u64;
    // SAFETY: reads backend maintenance step state.
    unsafe { sift_pg_maint_step_info(cap, &mut active, &mut spent, &mut bytes) };
    tbl_vacuum_tid_limit(active, spent, bytes, cap, nindexes)
}

/// Direct C-ABI entrypoint `sift_tbl_vacuum_orphan_batch_init`.
///
/// # Safety
/// `batch` must be a valid writable `SiftVacOrphanBatch *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vacuum_orphan_batch_init(
    batch: *mut CSiftVacOrphanBatch,
    limit: u64,
) {
    // SAFETY: caller provides writable `batch`.
    unsafe {
        (*batch).limit = limit;
        (*batch).deferred = false;
        (*batch).rs = if limit != u64::MAX {
            sift_rs_f2_orphan_batch_new(limit)
        } else {
            ptr::null_mut()
        };
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vacuum_orphan_batch_take`.
///
/// # Safety
/// `batch` and `itemptr` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vacuum_orphan_batch_take(
    batch: *mut CSiftVacOrphanBatch,
    itemptr: *const CItemPointerData,
) -> bool {
    // SAFETY: caller guarantees valid pointers.
    unsafe {
        if (*batch).limit == u64::MAX {
            return true;
        }
        let ip = &*itemptr;
        let blk = (u64::from(ip.bi_hi) << 16) | u64::from(ip.bi_lo);
        let tid = (blk << 16) | u64::from(ip.ip_posid);
        sift_rs_f2_orphan_batch_take((*batch).rs, tid, &mut (*batch).deferred)
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vacuum_orphan_batch_free`.
///
/// # Safety
/// `batch` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vacuum_orphan_batch_free(batch: *mut CSiftVacOrphanBatch) {
    // SAFETY: frees boxed orphan batch state if allocated.
    unsafe {
        if !(*batch).rs.is_null() {
            sift_rs_f2_orphan_batch_free((*batch).rs);
            (*batch).rs = ptr::null_mut();
        }
    }
}

pub(crate) unsafe fn fold_col_deltas_res(
    rel: *mut c_void,
    operation: *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut err_kind = 0;
        host_try(|eb| sift_pg_vm_fold_col_deltas_try(rel, &mut err_kind, eb))?;
        if err_kind != 0 {
            let op = cstr_str(operation);
            let name = cstr_str(sift_pg_tbl_rel_name(rel));
            let remote = err_kind == 2;
            let msg = if remote {
                format!("cannot {op} \"{name}\" while a part in object storage has column updates")
            } else {
                format!(
                    "cannot {op} \"{name}\" while a transaction may still read its column updates"
                )
            };
            let hint = if remote {
                "A part leaves object storage when it expires or when the table is rewritten; sift.tier_status lists them."
            } else {
                "Retry once the transactions that updated or read the table have ended."
            };
            return Err(raise_pg_err(R3_ERR_OBJ_NOT_PREREQ, &msg, None, Some(hint)));
        }
        Ok(())
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_fold_col_deltas`.
///
/// # Safety
/// `rel` and `operation` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_fold_col_deltas(rel: *mut c_void, operation: *const c_char) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || fold_col_deltas_res(rel, operation));
    }
}
