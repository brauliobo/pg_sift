use crate::common::SIFT_DEFAULTS_OK;
use crate::common::{
    TABLE_ERR_INVALID_PARAM, TABLE_ERR_OBJ_NOT_PREREQ, TABLE_ERR_PROGRAM_LIMIT_EXCEEDED, TABLE_ERR_TOO_MANY_COLUMNS,
    cstr_bytes, cstr_str, raise_pg_err,
};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_pg_base::c::{limit_of, sift_host_free};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes;
use sift_pg_base::pg::RelFields;
use sift_table_am::dispatch::{
    PathHashIssue, check_path_hashes_distinct, explicit_paths_opt, path_identity_parts, pg_hash_combine,
};
use std::ffi::CString;
const SIFT_TBL_F2_MAX_COLS_DEFAULT: c_int = 1600;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CR3PathDefMeta {
    pub path: *const c_char,
    pub name: *const c_char,
    pub kind: u8,
    pub store: u8,
    pub col_type: u8,
    pub flags: u32,
    pub parent: i16,
}
use crate::leaf::aux::{
    def_attach_scan_try, def_natts, pth_add_leaves_try, pth_leaf_count_try, pth_leaf_meta, pth_option_val_try,
    pth_table_paths_try, pth_validate_spec_try,
};
pub unsafe fn sift_rs_tbl_f2_defaults_attach(
    rel: &HostRel,
    store: &mut crate::types::CSiftF2Store,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut bad_att: c_int = 0;
        let mut bad_st: c_int = SIFT_DEFAULTS_OK;
        let (mut bad_text, mut encode_failed) = (ptr::null(), false);
        def_attach_scan_try(rel, ptr::from_mut(store), &mut bad_att, &mut bad_st, &mut bad_text, &mut encode_failed)?;
        if bad_st != SIFT_DEFAULTS_OK {
            let (rname, stxt) = (rel.name(), cstr_str(bad_text));
            return Err(raise_pg_err(
                TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
                &format!(
                    "the default of column {bad_att} of sift_table \"{rname}\" cannot be kept in its parts: {stxt}"
                ),
                None,
                Some(
                    "Set the default on a column of fewer or smaller defaults, or rewrite the table with VACUUM FULL so that no part keeps an old one.",
                ),
            ));
        }
        if encode_failed {
            let rname = rel.name();
            return Err(raise_pg_err(
                TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
                &format!("the defaults of sift_table \"{rname}\" are larger than a part keeps"),
                None,
                Some(
                    "Drop a column that has a large default, or rewrite the table with VACUUM FULL so that no part keeps the old ones.",
                ),
            ));
        }
        let _ = def_natts(rel);
        Ok(())
    }
}
pub fn compute_path_hash(meta: &CR3PathDefMeta) -> u32 {
    unsafe {
        let (path, name) = (cstr_bytes(meta.path), cstr_bytes(meta.name));
        let (below, tag) =
            path_identity_parts(path, name, meta.kind, meta.store, meta.col_type, meta.flags, meta.parent);
        let h = hash_bytes(&below);
        pg_hash_combine(h, tag) & 0x00FF_FFFF
    }
}
pub unsafe fn sift_rs_tbl_f2_paths_distinct(
    rel: &HostRel,
    defs: &[CR3PathDefMeta],
    k: c_int,
    name: Option<&CStr>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if k <= 0 || defs.is_empty() {
            return Ok(());
        }
        let (slice, col_name, rname) = (defs, name.map_or("", |s| s.to_str().unwrap_or("")), rel.name());
        let hashes: Vec<u32> = slice.iter().map(compute_path_hash).collect();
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
    unsafe {
        let mut raw = ptr::null_mut();
        pth_table_paths_try(rel, relid, attno, spec.map_or(ptr::null(), CStr::as_ptr), &mut raw)?;
        let mut out: Option<CString> = None;
        if !raw.is_null() {
            let b = cstr_bytes(raw);
            if !b.is_empty() {
                out = Some(CStr::from_ptr(raw).to_owned());
            }
            sift_host_free(raw);
        }
        if out.is_none() && attno == 0 {
            let mut opt_ptr = ptr::null();
            (pth_option_val_try(relid, &mut opt_ptr))?;
            if !opt_ptr.is_null() {
                if let Some(expl) = explicit_paths_opt(cstr_bytes(opt_ptr)) {
                    out =
                        Some(CString::new(expl).map_err(|_| sift_host::SiftError::invalid("invalid path definition"))?);
                }
            }
        }
        Ok(out)
    }
}
pub unsafe fn sift_rs_tbl_f2_path_leaf_count(
    rel: &HostRel,
    store: &mut crate::types::CSiftF2Store,
    paths: Option<&CStr>,
) -> Result<c_int, sift_host::SiftError> {
    let Some(paths) = paths else {
        return Ok(0);
    };
    let mut out_n = 0;
    unsafe { pth_leaf_count_try(rel, ptr::from_mut(store), paths.as_ptr(), &mut out_n) }?;
    Ok(out_n)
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
    let mut total: c_int = 0;
    let max_cols = unsafe {
        pth_validate_spec_try(rel, paths.map_or(ptr::null(), CStr::as_ptr), &mut total)?;
        limit_of(c"tbl_f2_columns", i64::from(SIFT_TBL_F2_MAX_COLS_DEFAULT)) as i32
    };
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
    let has_decl = unsafe {
        let mut raw = ptr::null_mut();
        pth_table_paths_try(rel, relid, 0, ptr::null(), &mut raw)?;
        if raw.is_null() {
            false
        } else {
            let non_empty = !cstr_bytes(raw).is_empty();
            sift_host_free(raw);
            non_empty
        }
    };
    if has_decl {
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
    let expl = value.and_then(|v| explicit_paths_opt(v.to_bytes())).and_then(|b| CString::new(b).ok());
    validate_paths_spec(rel, expl.as_deref())
}
pub unsafe fn sift_rs_tbl_f2_path_identity(store: &crate::types::CSiftF2Store, leaf: c_int) -> (u8, u16) {
    let (mut is_path, mut meta) = (false, CR3PathDefMeta::default());
    unsafe { pth_leaf_meta(store, leaf, &mut is_path, &mut meta) };
    let h = if is_path { compute_path_hash(&meta) } else { 0 };
    ((h >> 16) as u8, h as u16)
}
pub unsafe fn sift_rs_tbl_f2_add_path_leaves(
    rel: &HostRel,
    store: &mut crate::types::CSiftF2Store,
    attno: c_int,
    n: c_int,
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        let mut k: c_int = 0;
        let mut attname = ptr::null();
        pth_add_leaves_try(rel, store, attno, n, &mut k, &mut attname)?;
        if k > 0 {
            let mut defs = Vec::with_capacity(k as usize);
            for i in 0..k {
                let (mut is_path, mut meta) = (false, CR3PathDefMeta::default());
                pth_leaf_meta(store, n + i, &mut is_path, &mut meta);
                defs.push(meta);
            }
            let attname = (!attname.is_null()).then(|| CStr::from_ptr(attname));
            sift_rs_tbl_f2_paths_distinct(rel, opt_slice(defs.as_ptr(), k.max(0) as usize), k, attname)?;
        }
        Ok(n + k)
    }
}
