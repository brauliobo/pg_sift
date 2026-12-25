//! Live C-ABI table AM router (`sift_tbl_*`), backed by `sift-table-am::dispatch`.

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_host::SiftError;
use sift_table_am::dispatch::{
    CatalogForgetTarget, TableFormatMajor, catalog_forget_targets, new_file_major,
};

use crate::r3_tbl2_ffi::tbl_leaf::{
    OP_CHECK_REQ, OP_OPS_CALL, OP_OWNER_SQL, Q_REL_NAME, sift_tbl_is_table, syscat, syscat_ptr,
    tbl_call, tbl_q_cstr,
};
use crate::r3_tbl2_ffi::{
    INVALID_OID, R3_ERR_WRONG_OBJECT_TYPE, cstr_str, raise_pg_err, tbl_pg_cptr, tbl_pg_ptr,
    tbl_pg_val, tbl_pg_void,
};

const SIFT_FORMAT2_MAJOR: u16 = 2;
const ACCESS_SHARE_LOCK: i64 = 1;
const ACCESS_EXCL_LOCK: i64 = 8;
const ACL_MAINTAIN: u64 = 1 << 14;
const SIFT_FMT_EMPTY: u64 = 0;

use crate::r3_core_ffi::meta_peek::sift_new_relation_format_major;

unsafe extern "C" {
    static sift_tbl_f1_ops: c_void;
    static sift_tbl_v2_ops: c_void;

    fn sift_r3_module_version() -> *const c_char;
}

#[inline]
pub(crate) fn tbl_ops_ptr(major: u16) -> Result<*const c_void, SiftError> {
    match TableFormatMajor::from_u16(major) {
        Ok(TableFormatMajor::F1) => Ok(&raw const sift_tbl_f1_ops),
        Ok(TableFormatMajor::F2) => Ok(&raw const sift_tbl_v2_ops),
        Err(_) => {
            // SAFETY: returns static NUL-terminated version string.
            let ver = unsafe { cstr_str(sift_r3_module_version()) };
            Err(super::unsupported_format_major_err(
                "sift_table",
                major,
                ver,
                "Install the pg_sift release that wrote the table.",
            ))
        }
    }
}

pub(crate) fn forget_catalogs_impl(relid: u32, tier: bool) -> Result<(), SiftError> {
    for target in catalog_forget_targets(tier) {
        let (cat, key) = match target {
            CatalogForgetTarget::TableOptionValues => (c"table_option_values", c"rel"),
            CatalogForgetTarget::TablePaths => (c"table_paths", c"relid"),
            CatalogForgetTarget::TtlPolicies => (c"ttl_policies", c"relid"),
            CatalogForgetTarget::TierPolicies => (c"tier_policies", c"relid"),
        };
        let _ = tbl_call(
            OP_OWNER_SQL,
            &[
                cat.as_ptr().cast_mut().cast(),
                key.as_ptr().cast_mut().cast(),
            ],
            &[u64::from(relid)],
            &[0],
        )?;
    }
    Ok(())
}

/// Direct C-ABI entrypoint `sift_tbl_ops_of_major`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_ops_of_major(major: u16) -> *const c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { tbl_pg_cptr(ptr::null_mut(), || tbl_ops_ptr(major)) }
}

/// Direct C-ABI entrypoint `sift_tbl_ops_for_new`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_ops_for_new() -> *const c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_cptr(ptr::null_mut(), || {
            let major = sift_new_relation_format_major();
            tbl_ops_ptr(major)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_forget_catalogs`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_forget_catalogs(relid: u32, tier: bool) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { tbl_pg_void(ptr::null_mut(), || forget_catalogs_impl(relid, tier)) };
}

/// Direct C-ABI entrypoint `sift_tbl_dropping`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_dropping(relid: u32, temp: bool) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            for ops in [&raw const sift_tbl_f1_ops, &raw const sift_tbl_v2_ops] {
                let _ = tbl_call(OP_OPS_CALL, &[ops.cast_mut()], &[u64::from(relid)], &[5])?;
            }
            if temp {
                forget_catalogs_impl(relid, false)?;
            }
            Ok(())
        })
    };
}

/// Direct C-ABI entrypoint `sift_tbl_new_file_ops` enforcing no-downgrade invariant.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_new_file_ops(rel: *mut c_void) -> *const c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_cptr(rel, || {
            let from = super::table_utility::rewrite_source_impl(rel)?;
            let req_raw = sift_new_relation_format_major();
            let eff_major = if from == INVALID_OID {
                req_raw
            } else {
                let old_rel = syscat_ptr(35, &[], &[u64::from(from)], 0)?;
                let ops = syscat_ptr(22, &[old_rel], &[], 0)?;
                let major = syscat(19, &[old_rel], &[], 0, 0)? as u16;
                let _ = syscat(40, &[old_rel], &[], 0, 0);
                let _ = ops;
                let old_raw = major;
                match (
                    TableFormatMajor::from_u16(req_raw),
                    TableFormatMajor::from_u16(old_raw),
                ) {
                    (Ok(req), Ok(old)) => new_file_major(req, Some(old)).as_u16(),
                    _ => req_raw.max(old_raw),
                }
            };
            tbl_ops_ptr(eff_major)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_require`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_require(rel: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            if !sift_tbl_is_table(rel) {
                let name = cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0));
                return Err(raise_pg_err(
                    R3_ERR_WRONG_OBJECT_TYPE,
                    &format!("\"{name}\" is not a sift_table"),
                    None,
                    None,
                ));
            }
            Ok(())
        })
    };
}

/// Direct C-ABI entrypoint `sift_tbl_open_verifiable`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_open_verifiable(relid: u32) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_ptr(ptr::null_mut(), || {
            let id = syscat(18, &[], &[u64::from(relid)], 0, 0)?;
            let _ = tbl_call(OP_CHECK_REQ, &[], &[id, ACL_MAINTAIN], &[0])?;
            let r = syscat_ptr(36, &[], &[u64::from(relid)], ACCESS_SHARE_LOCK)?;
            let _ = tbl_call(OP_CHECK_REQ, &[r], &[], &[2])?;
            let _ = tbl_call(OP_CHECK_REQ, &[], &[u64::from(relid), ACL_MAINTAIN], &[0])?;
            Ok(r)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_check`.
///
/// # Safety
/// `ck` must be a valid `SiftCheck *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_check(ck: *mut c_void, relid: u32) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let r = syscat_ptr(34, &[], &[u64::from(relid)], 0)?;
            let st = syscat(20, &[r], &[], 0, 0)?;
            let res = if st != SIFT_FMT_EMPTY {
                let ops = syscat_ptr(22, &[r], &[], 0)?;
                tbl_call(OP_OPS_CALL, &[ops, ck, r], &[], &[6]).map(|_| ())
            } else {
                Ok(())
            };
            let _ = syscat(41, &[r], &[], ACCESS_SHARE_LOCK, 0);
            res
        })
    };
}

/// Direct C-ABI entrypoint `sift_tbl_is_f2`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_is_f2(rel: *mut c_void) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            if !sift_tbl_is_table(rel) {
                return Ok(false);
            }
            let major = syscat(19, &[rel], &[], 0, 0)? as u16;
            Ok(major == SIFT_FORMAT2_MAJOR)
        })
    }
}

fn oid_is_f2_pair(relid: u32) -> Result<(bool, bool), SiftError> {
    let is_s = syscat(6, &[], &[u64::from(relid)], 0, 0)? != 0;
    let mut f2 = false;
    if is_s {
        let r = syscat_ptr(36, &[], &[u64::from(relid)], 0)?;
        // SAFETY: `r` is a valid open PG `Relation`.
        f2 = unsafe { sift_tbl_is_table(r) }
            && syscat(19, &[r], &[], 0, 0)? == u64::from(SIFT_FORMAT2_MAJOR);
        let _ = syscat(41, &[r], &[], 0, 0);
    }
    Ok((f2, is_s))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_is_f2_oid(relid: u32) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { tbl_pg_val(ptr::null_mut(), || Ok(oid_is_f2_pair(relid)?.0)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_is_f1_oid(relid: u32) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(ptr::null_mut(), || {
            let (f2, is_s) = oid_is_f2_pair(relid)?;
            Ok(is_s && !f2)
        })
    }
}

pub(crate) unsafe fn sift_tbl_paths_trg_notify(old_relid: u32, has_new: bool, new_relid: u32) {
    let notify = |id: u32| -> Result<(), SiftError> {
        if id == INVALID_OID || syscat(12, &[], &[u64::from(id)], 0, 0)? == 0 {
            return Ok(());
        }
        let tbl_am = syscat(10, &[c"sift_table".as_ptr().cast_mut().cast()], &[], 0, 0)? as u32;
        let rel_am = syscat(2, &[], &[u64::from(id)], 0, 0)? as u32;
        if tbl_am != INVALID_OID && rel_am == tbl_am {
            let rel = syscat_ptr(35, &[], &[u64::from(id)], ACCESS_EXCL_LOCK)?;
            let ops = syscat_ptr(22, &[rel], &[], 0)?;
            let res = tbl_call(OP_OPS_CALL, &[ops, rel], &[], &[4]).map(|_| ());
            let _ = syscat(40, &[rel], &[], 0, 0);
            res?;
        }
        Ok(())
    };
    // SAFETY: runs path change notification inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            notify(old_relid)?;
            if has_new && new_relid != old_relid {
                notify(new_relid)?;
            }
            Ok(())
        });
    }
}
