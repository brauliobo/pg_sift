use crate::crt::host::leaf::{op_sql, q_sql};
use crate::crt::host::sql_inspect;
use crate::crt::host::{ERRCODE_OBJECT_NOT_IN_PREREQ, pg_err};
use crate::csys::sql_api::CApiRel;
use crate::csys::sql_status::ST_NCOLS;
use core::ffi::{c_int, c_void};
use sift_abi::HostRel;
use sift_abi::pg::{BOOLOID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_base::pg::frame::{global as pg_global, pg_result};
use sift_pg_sys::pg::XIDOID;
pub(super) const MAINTAIN_TYPES: [u32; 7] = [BOOLOID, INT8OID, INT4OID, INT4OID, INT8OID, INT8OID, TEXTOID];
pub(super) const PART_TYPES: [u32; 14] = [
    INT8OID, INT8OID, INT2OID, TEXTOID, INT8OID, INT8OID, INT8OID, INT4OID, INT4OID, BOOLOID, BOOLOID, XIDOID, XIDOID,
    INT8OID,
];
pub(super) const SPACE_TYPES: [u32; 18] = [
    TEXTOID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT4OID,
    INT8OID,
    INT8OID,
    INT8OID,
    BOOLOID,
    TIMESTAMPTZOID,
    TEXTOID,
    INT8OID,
    INT8OID,
];
pub(super) const STATUS_TYPES: [u32; ST_NCOLS + 1] = [
    REGCLASSOID,
    REGCLASSOID,
    TEXTOID,
    INT2OID,
    INT2OID,
    TEXTOID,
    TEXTOID,
    BOOLOID,
    TEXTOID,
    INT8OID,
    INT8OID,
    INT8OID,
    NUMERICOID,
    INT8OID,
    INT8OID,
    NUMERICOID,
    NUMERICOID,
    NUMERICOID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT8OID,
    INT4OID,
    INT4OID,
    INT4OID,
    INT4OID,
    INT4OID,
    INT4OID,
    INT4OID,
    INT8OID,
    INT2OID,
    INT8OID,
    BOOLOID,
    TEXTOID,
    INT4OID,
    TIMESTAMPTZOID,
    TIMESTAMPTZOID,
    TEXTOID,
    BOOLOID,
    INT8OID,
    NUMERICOID,
    INT8OID,
    INT2OID,
    INT8OID,
    TEXTOID,
];
pub(crate) fn sift_sql_host_maintain_f2_probe(relid: u32) -> Result<bool, SiftError> {
    op_sql::sql_maint_f2_probe(u64::from(relid))
}
pub(crate) fn sift_sql_host_relid_is_derived(relid: u32) -> Result<bool, SiftError> {
    Ok(op_sql::sql_relid_is_der(u64::from(relid)))
}
pub(crate) fn sift_sql_host_may_inspect(relid: u32) -> Result<bool, SiftError> {
    sql_inspect::may_inspect_inner(relid)
}
pub fn api_open_rel(relid: u32, lock: c_int) -> Result<(usize, bool), SiftError> {
    let r = op_sql::sql_api_open(relid, lock)?;
    Ok((r.rel.expose_provenance(), r.am == 1))
}
pub extern "C" fn sift_api_open(relid: u32, lock: c_int) -> CApiRel {
    unsafe {
        pg_global::result_out(CApiRel::default(), |out| {
            *out = op_sql::sql_api_open(relid, lock)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_api_close(r: Option<&mut CApiRel>, lock: c_int) {
    if let Some(r) = r {
        q_sql::sql_api_close(r, lock);
    }
}
pub fn with_api_rel(
    relid: u32,
    lock: c_int,
    f: &mut dyn FnMut(&HostRel, u32, u16) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let mut r = op_sql::sql_api_open(relid, lock)?;
    let res = f(r.relation(), r.am, r.peek.major);
    q_sql::sql_api_close(&mut r, lock);
    res
}
pub(super) fn check_desc_inner(
    desc: &sift_abi::PgTupleDesc,
    types: &[u32],
    nmin: c_int,
    ncols: c_int,
) -> Result<(), SiftError> {
    // SAFETY: the caller passes the live result descriptor.
    check_columns(sift_pg_base::pg::sql_call::column_types(desc), types, nmin, ncols)
}
/// Whether the SQL declaration of the function has `nmin` to `ncols` columns of these types.
pub fn check_columns(
    actual: impl ExactSizeIterator<Item = u32>,
    types: &[u32],
    nmin: c_int,
    ncols: c_int,
) -> Result<(), SiftError> {
    let natts = actual.len() as c_int;
    if (nmin..=ncols).contains(&natts)
        && (natts as usize) <= types.len()
        && actual.eq(types[..natts as usize].iter().copied())
    {
        return Ok(());
    }
    let msg = format!(
        "the SQL declaration of this pg_sift function does not match the library (a result row of {natts} columns, the library writes {ncols})"
    );
    Err(pg_err(
        ERRCODE_OBJECT_NOT_IN_PREREQ as u32,
        &msg,
        None,
        Some("Run ALTER EXTENSION pg_sift UPDATE in this database."),
    ))
}
pub unsafe extern "C" fn sift_api_check_desc(
    desc: *mut sift_abi::PgTupleDesc,
    types: *const u32,
    nmin: c_int,
    ncols: c_int,
) {
    unsafe {
        let desc = &*desc;
        let slice = sift_pg_base::guard::opt_slice(types, ncols.max(0) as usize);
        pg_global::result(|| check_desc_inner(desc, slice, nmin, ncols));
    }
}
pub extern "C" fn sift_api_percent(part: u64, whole: u64) -> usize {
    unsafe {
        pg_global::result_out(0usize, |out| {
            *out = crate::csys::sql_api::percent_datum(part, whole)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_api_ratio(num: u64, den: u64) -> usize {
    unsafe {
        pg_global::result_out(0usize, |out| {
            *out = crate::csys::sql_api::ratio_datum(num, den)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_inspect_lock_busy(tag: *const c_void, mode: c_int) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = sift_pg_base::pg::guard(|| {
                let mut h: c_int = 0;
                let conflicts = sift_pg_sys::pg::GetLockConflicts(tag.cast(), mode, &raw mut h);
                sift_pg_sys::pg::pfree(conflicts.cast());
                h > 0
            })?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_inspect_maintain_table_acl(rel: Option<&HostRel>) {
    let Some(rel) = rel else { return };
    unsafe { pg_result(rel.as_ptr(), || op_sql::sql_maint_tbl_acl(rel)) };
}
use crate::abi::consts::REGCLASSOID;
