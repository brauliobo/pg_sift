use crate::common::{TABLE_ERR_OBJ_NOT_PREREQ, cstr_str, raise_pg_err, tbl_pg_void};
use crate::leaf::vac::{UpdatesLeft, fold_all_column_updates};
use crate::leaf::vm::maint_step_info;
use core::ffi::{c_char, c_int};
use sift_pg_base::pg::externs::sift_pg_tbl_rel_name;
use sift_pg_base::pg::vacuum::VacuumRel;
use sift_table_am::cost::SIFT_TBL_COST_UNIT_US;
use sift_table_f2::scan::tbl_f2_fetch_cost;
use sift_table_f2::vacuum::tbl_vacuum_tid_limit;
pub fn sift_rs_tbl_vacuum_tid_limit(
    step_active: bool,
    step_spent: bool,
    used_bytes: u64,
    cap: u64,
    nindexes: c_int,
) -> u64 {
    tbl_vacuum_tid_limit(step_active, step_spent, used_bytes, cap, nindexes)
}
pub fn sift_rs_tbl_f2_fetch_cost(
    is_index_only: bool,
    nrows: f64,
    nattrs: c_int,
    bounded_key_follows_storage: bool,
) -> f64 {
    tbl_f2_fetch_cost(is_index_only, nrows, nattrs, bounded_key_follows_storage, SIFT_TBL_COST_UNIT_US)
}
pub extern "C" fn sift_tbl_f2_fetch_cost_eval(
    is_index_only: bool,
    nrows: f64,
    nattrs: c_int,
    bounded_key_follows_storage: bool,
) -> f64 {
    sift_rs_tbl_f2_fetch_cost(is_index_only, nrows, nattrs, bounded_key_follows_storage)
}
pub fn sift_tbl_vacuum_tid_limit(cap: u64, nindexes: c_int) -> u64 {
    let (mut active, mut spent, mut bytes) = (false, false, 0u64);
    maint_step_info(cap, &mut active, &mut spent, &mut bytes);
    tbl_vacuum_tid_limit(active, spent, bytes, cap, nindexes)
}
pub unsafe fn fold_col_deltas_res(
    rel: *mut sift_abi::HostRel,
    operation: *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if let Some(left) = fold_all_column_updates(VacuumRel::new(rel))? {
            let op = cstr_str(operation);
            let name = cstr_str(sift_pg_tbl_rel_name(rel));
            let remote = left == UpdatesLeft::InObjectStorage;
            let msg = if remote {
                format!("cannot {op} \"{name}\" while a part in object storage has column updates")
            } else {
                format!("cannot {op} \"{name}\" while a transaction may still read its column updates")
            };
            let hint = if remote {
                "A part leaves object storage when it expires or when the table is rewritten; sift.tier_status lists them."
            } else {
                "Retry once the transactions that updated or read the table have ended."
            };
            return Err(raise_pg_err(TABLE_ERR_OBJ_NOT_PREREQ, &msg, None, Some(hint)));
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_tbl_f2_fold_col_deltas(rel: *mut sift_abi::HostRel, operation: *const c_char) {
    unsafe { tbl_pg_void(rel, || fold_col_deltas_res(rel, operation)) };
}
