use crate::common::{
    TABLE_ERR_INVALID_PARAM, TABLE_ERR_OBJ_NOT_PREREQ, TABLE_ERR_TOO_MANY_COLUMNS, cstr_bytes, cstr_str, raise_pg_err,
};
use crate::types::CColDef;
use core::ffi::{CStr, c_int};
use sift_abi::HostRel;
use sift_pg_base::c::limit_of;

use sift_pg_base::hash::hash_bytes;
use sift_pg_base::pg::RelFields;
use sift_table_am::dispatch::{
    PathHashIssue, check_path_hashes_distinct, explicit_paths_opt, path_identity_parts, pg_hash_combine,
};
use std::ffi::CString;
const SIFT_TBL_F2_MAX_COLS_DEFAULT: c_int = 1600;
use crate::leaf::aux::{pth_option_val_try, pth_table_paths_try, pth_validate_spec_try};
unsafe fn compute_path_hash(meta: &CColDef) -> u32 {
    unsafe {
        let (path, name) = (cstr_bytes(meta.path), cstr_bytes(meta.name));
        let (below, tag) =
            path_identity_parts(path, name, meta.kind, meta.store, meta.r#type, u32::from(meta.flags), meta.parent);
        let h = hash_bytes(&below);
        pg_hash_combine(h, tag) & 0x00FF_FFFF
    }
}
pub unsafe fn sift_rs_tbl_f2_paths_distinct(
    rel: &HostRel,
    defs: &[CColDef],
    name: Option<&CStr>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if defs.is_empty() {
            return Ok(());
        }
        let (slice, col_name, rname) = (defs, name.map_or("", |s| s.to_str().unwrap_or("")), rel.name());
        let hashes: Vec<u32> = slice.iter().map(|d| compute_path_hash(d)).collect();
        match check_path_hashes_distinct(&hashes) {
            None => Ok(()),
            Some(PathHashIssue::ZeroHash(i)) => {
                let pstr = cstr_str(slice[i].path);
                Err(raise_pg_err(
                    TABLE_ERR_INVALID_PARAM,
                    &format!(
                        "the path \"{pstr}\" of column \"{col_name}\" of table \"{rname}\" cannot be told apart from the column"
                    ),
                    None,
                    None,
                ))
            }
            Some(PathHashIssue::Duplicate(a, b)) => {
                let (pa, pb) = (cstr_str(slice[a].path), cstr_str(slice[b].path));
                Err(raise_pg_err(
                    TABLE_ERR_INVALID_PARAM,
                    &format!(
                        "the paths \"{pa}\" and \"{pb}\" of column \"{col_name}\" of table \"{rname}\" cannot be told apart"
                    ),
                    None,
                    None,
                ))
            }
        }
    }
}
pub(crate) fn resolved_paths(
    rel: &HostRel,
    relid: u32,
    attno: i16,
    spec: Option<&CStr>,
) -> Result<Option<CString>, sift_host::SiftError> {
    let paths = pth_table_paths_try(rel, relid, attno, spec)?;
    if paths.is_some() || attno != 0 {
        return Ok(paths);
    }
    let opt = pth_option_val_try(relid)?;
    explicit_paths(opt.as_deref())
}
fn explicit_paths(value: Option<&CStr>) -> Result<Option<CString>, sift_host::SiftError> {
    value
        .and_then(|v| explicit_paths_opt(v.to_bytes()))
        .map(CString::new)
        .transpose()
        .map_err(|_| sift_host::SiftError::invalid("invalid path definition"))
}
pub fn sift_rs_tbl_f2_check_ncols(rel: &HostRel, ncols: c_int) -> Result<(), sift_host::SiftError> {
    let max_cols = limit_of(c"tbl_f2_columns", i64::from(SIFT_TBL_F2_MAX_COLS_DEFAULT)) as i32;
    let limit = if max_cols > 0 { max_cols } else { SIFT_TBL_F2_MAX_COLS_DEFAULT };
    if ncols > limit {
        let rname = rel.name();
        return Err(raise_pg_err(
            TABLE_ERR_TOO_MANY_COLUMNS,
            &format!("table \"{rname}\" has {ncols} columns, the most a sift_table keeps is {limit}"),
            None,
            None,
        ));
    }
    Ok(())
}
fn validate_paths_spec(rel: &HostRel, paths: Option<&CStr>) -> Result<(), sift_host::SiftError> {
    let total = pth_validate_spec_try(rel, paths)?;
    let max_cols = limit_of(c"tbl_f2_columns", i64::from(SIFT_TBL_F2_MAX_COLS_DEFAULT)) as i32;
    if total > max_cols {
        let rname = rel.name();
        return Err(raise_pg_err(
            TABLE_ERR_TOO_MANY_COLUMNS,
            &format!("table \"{rname}\" has {total} columns, the most a sift_table keeps is {max_cols}"),
            None,
            None,
        ));
    }
    Ok(())
}
pub fn sift_rs_tbl_f2_paths_check(
    rel: &HostRel,
    relid: u32,
    attno: i16,
    spec: Option<&CStr>,
) -> Result<(), sift_host::SiftError> {
    let owned = resolved_paths(rel, relid, attno, spec)?;
    validate_paths_spec(rel, owned.as_deref())
}
pub fn sift_rs_tbl_f2_paths_check_opt(
    rel: &HostRel,
    relid: u32,
    value: Option<&CStr>,
) -> Result<(), sift_host::SiftError> {
    if pth_table_paths_try(rel, relid, 0, None)?.is_some() {
        let rname = rel.name();
        return Err(raise_pg_err(
            TABLE_ERR_OBJ_NOT_PREREQ,
            &format!(
                "cannot set option \"paths\" on sift_table \"{rname}\" while sift.table_paths has declarations for it"
            ),
            None,
            Some(&format!(
                "Clear them first with SELECT sift.table_set_paths('{rname}'::regclass, column_name, NULL)."
            )),
        ));
    }
    let expl = explicit_paths(value)?;
    validate_paths_spec(rel, expl.as_deref())
}
pub unsafe fn sift_rs_tbl_f2_path_identity(def: &CColDef) -> (u8, u16) {
    let h = unsafe { compute_path_hash(def) };
    ((h >> 16) as u8, h as u16)
}
