//! Live C-ABI table AM router (`sift_tbl_*`), backed by `sift-table-am::dispatch`.

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;
use sift_table_am::dispatch::{
    CatalogForgetTarget, TableFormatMajor, catalog_forget_targets, new_file_major,
};

use crate::common::{
    INVALID_OID, TABLE_ERR_WRONG_OBJECT_TYPE, cstr_str, raise_pg_err, tbl_pg_cptr, tbl_pg_ptr,
    tbl_pg_val, tbl_pg_void,
};
use crate::f2::leaf::{Q_REL_NAME, sift_tbl_is_table, tbl_q_cstr};

use sift_pg_base::abi::consts::ACCESS_SHARE_LOCK;
#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::SIFT_FORMAT2_MAJOR;
const ACCESS_EXCL_LOCK: i64 = 8;
use sift_pg_base::abi::consts::SIFT_FMT_EMPTY;
#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::ACL_MAINTAIN;

use crate::host::sift_new_relation_format_major;

unsafe extern "C" {
    static sift_tbl_f1_ops: c_void;
    static sift_tbl_v2_ops: c_void;

}

#[inline]
pub fn tbl_ops_ptr(major: u16) -> Result<*const c_void, SiftError> {
    crate::common::router_ops_or_err(
        "sift_table",
        major,
        &raw const sift_tbl_f1_ops,
        &raw const sift_tbl_v2_ops,
        "Install the pg_sift release that wrote the table.",
    )
}

pub fn forget_catalogs_impl(relid: u32, tier: bool) -> Result<(), SiftError> {
    for target in catalog_forget_targets(tier) {
        let (cat, key) = match target {
            CatalogForgetTarget::TableOptionValues => (c"table_option_values", c"rel"),
            CatalogForgetTarget::TablePaths => (c"table_paths", c"relid"),
            CatalogForgetTarget::TtlPolicies => (c"ttl_policies", c"relid"),
            CatalogForgetTarget::TierPolicies => (c"tier_policies", c"relid"),
        };
        crate::f2::pg::delete_policy(
            cat.as_ptr().cast_mut().cast(),
            key.as_ptr().cast_mut().cast(),
            relid,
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
pub unsafe fn sift_tbl_forget_catalogs(relid: u32, tier: bool) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { tbl_pg_void(ptr::null_mut(), || forget_catalogs_impl(relid, tier)) };
}

/// Direct C-ABI entrypoint `sift_tbl_dropping`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread.
pub unsafe fn sift_tbl_dropping(relid: u32, temp: bool) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            for ops in [&raw const sift_tbl_f1_ops, &raw const sift_tbl_v2_ops] {
                crate::f2::pg::dropping(ops.cast_mut(), relid)?;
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
pub unsafe extern "C" fn sift_tbl_new_file_ops(rel: *mut sift_abi::HostRel) -> *const c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_cptr(rel, || {
            let from = crate::am::utility_pg::rewrite_source_impl(rel)?;
            let req_raw = sift_new_relation_format_major();
            let eff_major = if from == INVALID_OID {
                req_raw
            } else {
                let old_rel = crate::f2::pg::open_relation(from, 0)?;
                let ops = crate::f2::pg::format_ops(old_rel.cast())?;
                let major = crate::f2::tuple_ops::resolve_major(old_rel.cast())? as u16;
                let _ = crate::f2::pg::close_relation(old_rel.cast(), 0);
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
pub unsafe extern "C" fn sift_tbl_require(rel: *mut sift_abi::HostRel) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            if !sift_tbl_is_table(rel) {
                let name = cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0));
                return Err(raise_pg_err(
                    TABLE_ERR_WRONG_OBJECT_TYPE,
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
pub unsafe extern "C" fn sift_tbl_open_verifiable(relid: u32) -> *mut sift_abi::HostRel {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_ptr(ptr::null_mut(), || {
            let id = u64::from(crate::f2::pg::require_relation(relid)?);
            crate::f2::pg::require_acl(id as u32, ACL_MAINTAIN as u32)?;
            let r = crate::f2::pg::open_table(relid, ACCESS_SHARE_LOCK)?;
            crate::f2::pg::require_table(r.cast())?;
            crate::f2::pg::require_acl(relid, ACL_MAINTAIN as u32)?;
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
            let r = crate::f2::pg::open_verifiable(relid)?;
            let st = crate::f2::pg::meta_status(r.cast())?;
            let res = if st != SIFT_FMT_EMPTY as i32 {
                let ops = crate::f2::pg::format_ops(r.cast())?;
                crate::f2::pg::check(ops, ck, r.cast()).map(|_| ())
            } else {
                Ok(())
            };
            let _ = crate::f2::pg::close_table(r.cast(), ACCESS_SHARE_LOCK);
            res
        })
    };
}

/// Direct C-ABI entrypoint `sift_tbl_is_f2`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
pub unsafe fn sift_tbl_is_f2(rel: *mut sift_abi::HostRel) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            if !sift_tbl_is_table(rel) {
                return Ok(false);
            }
            let major = crate::f2::tuple_ops::resolve_major(rel)? as u16;
            Ok(major == SIFT_FORMAT2_MAJOR)
        })
    }
}

fn oid_is_f2_pair(relid: u32) -> Result<(bool, bool), SiftError> {
    let is_s = crate::f2::pg::is_sift_table(relid)?;
    let mut f2 = false;
    if is_s {
        let r = crate::f2::pg::open_table(relid, 0)?;
        // SAFETY: `r` is a valid open PG `Relation`.
        f2 = unsafe { sift_tbl_is_table(r.cast()) }
            && crate::f2::tuple_ops::resolve_major(r.cast())? == u64::from(SIFT_FORMAT2_MAJOR);
        let _ = crate::f2::pg::close_table(r.cast(), 0);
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

pub unsafe fn sift_tbl_paths_trg_notify(old_relid: u32, has_new: bool, new_relid: u32) {
    let notify = |id: u32| -> Result<(), SiftError> {
        if id == INVALID_OID || !crate::f2::pg::relation_exists(id)? {
            return Ok(());
        }
        let tbl_am = crate::f2::pg::table_am_oid(c"sift_table".as_ptr().cast_mut().cast())?;
        let rel_am = crate::f2::pg::rel_am(id)?;
        if tbl_am != INVALID_OID && rel_am == tbl_am {
            let rel = crate::f2::pg::open_relation(id, ACCESS_EXCL_LOCK as i32)?;
            let ops = crate::f2::pg::format_ops(rel.cast())?;
            let res = crate::f2::pg::paths_changed(ops, rel.cast()).map(|_| ());
            let _ = crate::f2::pg::close_relation(rel.cast(), 0);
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
