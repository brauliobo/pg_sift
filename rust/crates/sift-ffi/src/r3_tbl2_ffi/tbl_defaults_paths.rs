//! Live C-ABI cutover for `src/table/f2/defaults.c` and `src/table/f2/paths.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_table_am::dispatch::{
    PathHashIssue, check_path_hashes_distinct, explicit_paths_opt, path_identity_parts,
    pg_hash_combine,
};

use crate::c_host::{sift_host_free, sift_host_hash_bytes, sift_host_limit_get};
use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_tbl2_ffi::{
    R3_ERR_INVALID_PARAM, R3_ERR_OBJ_NOT_PREREQ, R3_ERR_PROGRAM_LIMIT_EXCEEDED,
    R3_ERR_TOO_MANY_COLUMNS, cstr_bytes, cstr_str, pg_strdup_in, raise_pg_err,
};

const SIFT_DEFAULTS_OK: c_int = 0;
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

use crate::r3_tbl2_ffi::pg_leaf::aux::{
    def_attach_scan_try as sift_r3_def_attach_scan_try,
    def_build_col_remap_try as sift_r3_def_build_col_remap_try, def_natts as sift_r3_def_natts,
    pth_add_leaves_try as sift_r3_pth_add_leaves_try, pth_changed_try as sift_r3_pth_changed_try,
    pth_leaf_count_try as sift_r3_pth_leaf_count_try, pth_leaf_meta as sift_r3_pth_leaf_meta,
    pth_option_val_try as sift_r3_pth_option_val_try, pth_ready_try as sift_r3_pth_ready_try,
    pth_table_paths_try as sift_r3_pth_table_paths_try,
    pth_validate_spec_try as sift_r3_pth_validate_spec_try,
};

unsafe extern "C" {
    fn sift_r3_host_rel_name(rel: *mut c_void) -> *const c_char;
}

/// Entrypoint for `sift_tbl_f2_defaults_attach`.
///
/// # Safety
/// `rel`, `store`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_tbl_f2_defaults_attach(
    rel: *mut c_void,
    store: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut bad_att: c_int = 0;
        let mut bad_st: c_int = SIFT_DEFAULTS_OK;
        let mut bad_text: *const c_char = ptr::null();
        let mut encode_failed = false;
        crate::guard::host_try(|eb| {
            // SAFETY: scans descriptor defaults and attaches encoded bytes inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_def_attach_scan_try(
                    rel,
                    store,
                    &mut bad_att,
                    &mut bad_st,
                    &mut bad_text,
                    &mut encode_failed,
                    eb,
                )
            }
        })?;
        if bad_st != SIFT_DEFAULTS_OK {
            // SAFETY: returns valid NUL-terminated relation name and status text.
            let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
            // SAFETY: `bad_text` is a static NUL-terminated status text.
            let stxt = unsafe { cstr_str(bad_text) };
            return Err(raise_pg_err(
                R3_ERR_PROGRAM_LIMIT_EXCEEDED,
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
            // SAFETY: returns valid NUL-terminated relation name.
            let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
            return Err(raise_pg_err(
                R3_ERR_PROGRAM_LIMIT_EXCEEDED,
                &format!("the defaults of sift_table \"{rname}\" are larger than a part keeps"),
                None,
                Some(
                    "Drop a column that has a large default, or rewrite the table with VACUUM FULL so that no part keeps the old ones.",
                ),
            ));
        }
        // SAFETY: reads relation attribute count, never throws.
        let _ = unsafe { sift_r3_def_natts(rel) };
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_build_col_remap`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_build_col_remap(
    store: *const c_void,
    rel: *mut c_void,
    part: *const c_void,
    cx: *mut c_void,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: builds col map, verifies/widens defaults, constructs `SiftColRemap`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_def_build_col_remap_try(store, rel, part, cx, out, eb)
        })
    }
}

/// Computes the 24-bit path identity hash matching `paths.c::path_hash`.
pub(crate) fn compute_path_hash(meta: &CR3PathDefMeta) -> u32 {
    // SAFETY: `path` and `name` are NUL-terminated C strings from `SiftColDef`.
    let (path, name) = unsafe { (cstr_bytes(meta.path), cstr_bytes(meta.name)) };
    let (below, tag) = path_identity_parts(
        path,
        name,
        meta.kind,
        meta.store,
        meta.col_type,
        meta.flags,
        meta.parent,
    );
    // SAFETY: pure PostgreSQL `hash_bytes` over `below`.
    let h = unsafe { sift_host_hash_bytes(below.as_ptr(), below.len()) };
    pg_hash_combine(h, tag) & 0x00FF_FFFF
}

/// Checks distinctness of `k` path definitions for column `name` of `rel`.
///
/// # Safety
/// `rel`, `defs` (length `k`), `name`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tbl_f2_paths_distinct(
    rel: *mut c_void,
    defs: *const CR3PathDefMeta,
    k: c_int,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if k <= 0 || defs.is_null() {
            return Ok(());
        }
        // SAFETY: `defs` has `k` entries; `name` and relation name are NUL-terminated.
        let (slice, col_name, rname) = unsafe {
            (
                core::slice::from_raw_parts(defs, k as usize),
                cstr_str(name),
                cstr_str(sift_r3_host_rel_name(rel)),
            )
        };
        let hashes: Vec<u32> = slice.iter().map(compute_path_hash).collect();
        match check_path_hashes_distinct(&hashes) {
            None => Ok(()),
            Some(PathHashIssue::ZeroHash(i)) => {
                // SAFETY: `slice[i].path` is NUL-terminated.
                let pstr = unsafe { cstr_str(slice[i].path) };
                Err(raise_pg_err(
                    R3_ERR_INVALID_PARAM,
                    &format!(
                        "the path \"{pstr}\" of column \"{col_name}\" of table \"{rname}\" cannot be told apart from the column"
                    ),
                    None,
                    None,
                ))
            }
            Some(PathHashIssue::Duplicate(a, b)) => {
                // SAFETY: `path` fields are NUL-terminated.
                let (pa, pb) = unsafe { (cstr_str(slice[a].path), cstr_str(slice[b].path)) };
                Err(raise_pg_err(
                    R3_ERR_INVALID_PARAM,
                    &format!(
                        "the paths \"{pa}\" and \"{pb}\" of column \"{col_name}\" of table \"{rname}\" cannot be told apart"
                    ),
                    None,
                    None,
                ))
            }
        }
    })
}

/// Entrypoint for `sift_tbl_f2_declared_paths`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_declared_paths(
    rel: *mut c_void,
    paths_relid: u32,
    attno: i16,
    spec_of: *const c_char,
    cx: *mut HostMemCtx,
    out_paths: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let result = match resolve_table_paths_bytes(rel, paths_relid, attno, spec_of)? {
            Some(bytes) => pg_strdup_in(cx, &bytes)?,
            None => ptr::null_mut(),
        };
        // SAFETY: caller provides writable `out_paths`.
        unsafe { *out_paths = result };
        Ok(())
    })
}

fn resolve_table_paths_bytes(
    rel: *mut c_void,
    relid: u32,
    attno: i16,
    spec: *const c_char,
) -> Result<Option<Vec<u8>>, sift_host::SiftError> {
    let mut raw: *mut c_char = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: reads `sift.table_paths` plus `spec` inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_pth_table_paths_try(rel, relid, attno, spec, &mut raw, eb) }
    })?;
    let mut out: Option<Vec<u8>> = None;
    if !raw.is_null() {
        // SAFETY: `raw` is a NUL-terminated string.
        let b = unsafe { cstr_bytes(raw) };
        if !b.is_empty() {
            out = Some(b.to_vec());
        }
        // SAFETY: frees temporary buffer.
        unsafe { sift_host_free(raw.cast()) };
    }
    if out.is_none() && attno == 0 {
        let mut opt_ptr: *const c_char = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: reads `paths` option inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_pth_option_val_try(relid, &mut opt_ptr, eb) }
        })?;
        if !opt_ptr.is_null() {
            // SAFETY: `opt_ptr` is NUL-terminated.
            if let Some(expl) = explicit_paths_opt(unsafe { cstr_bytes(opt_ptr) }) {
                out = Some(expl.to_vec());
            }
        }
    }
    Ok(out)
}

/// Entrypoint for `sift_tbl_f2_path_leaf_count`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_path_leaf_count(
    rel: *mut c_void,
    store: *mut c_void,
    paths: *const c_char,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if paths.is_null() {
            // SAFETY: caller provides writable `out_n`.
            unsafe { *out_n = 0 };
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: creates shred adapter and counts leaves inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_pth_leaf_count_try(rel, store, paths, out_n, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_check_ncols`.
///
/// # Safety
/// `rel` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_tbl_f2_check_ncols(
    rel: *mut c_void,
    ncols: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads `sift_limit(tbl_f2_columns, SIFT_TBL_F2_MAX_COLS)`.
        let max_cols = unsafe {
            sift_host_limit_get(
                c"tbl_f2_columns".as_ptr(),
                i64::from(SIFT_TBL_F2_MAX_COLS_DEFAULT),
            )
        } as c_int;
        let limit = if max_cols > 0 {
            max_cols
        } else {
            SIFT_TBL_F2_MAX_COLS_DEFAULT
        };
        if ncols > limit {
            // SAFETY: returns valid NUL-terminated relation name.
            let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
            return Err(raise_pg_err(
                R3_ERR_TOO_MANY_COLUMNS,
                &format!(
                    "table \"{rname}\" has {ncols} columns, the most a sift_table keeps is {limit}"
                ),
                None,
                None,
            ));
        }
        Ok(())
    })
}

fn validate_paths_spec(rel: *mut c_void, paths: *const c_char) -> Result<(), sift_host::SiftError> {
    let mut total: c_int = 0;
    crate::guard::host_try(|eb| {
        // SAFETY: parses paths, checks distinctness, and counts total leaves inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_pth_validate_spec_try(rel, paths, &mut total, eb) }
    })?;
    // SAFETY: reads column limit.
    let max_cols = unsafe {
        sift_host_limit_get(
            c"tbl_f2_columns".as_ptr(),
            i64::from(SIFT_TBL_F2_MAX_COLS_DEFAULT),
        )
    } as c_int;
    if total > max_cols {
        // SAFETY: returns valid NUL-terminated relation name.
        let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
        return Err(raise_pg_err(
            R3_ERR_TOO_MANY_COLUMNS,
            &format!(
                "table \"{rname}\" has {total} columns, the most a sift_table keeps is {max_cols}"
            ),
            None,
            None,
        ));
    }
    Ok(())
}

/// Entrypoint for `sift_tbl_f2_paths_check`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_paths_check(
    rel: *mut c_void,
    relid: u32,
    attno: i16,
    spec: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let owned =
            resolve_table_paths_bytes(rel, relid, attno, spec)?.and_then(|b| CString::new(b).ok());
        let ptr_spec = owned.as_ref().map_or(ptr::null(), |c| c.as_ptr());
        validate_paths_spec(rel, ptr_spec)
    })
}

/// Entrypoint for `sift_tbl_f2_paths_check_opt`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_paths_check_opt(
    rel: *mut c_void,
    relid: u32,
    value: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut raw: *mut c_char = ptr::null_mut();
        // SAFETY: checks whether `sift.table_paths` has any declarations for `relid`.
        host_try(|eb| unsafe {
            sift_r3_pth_table_paths_try(rel, relid, 0, ptr::null(), &mut raw, eb)
        })?;
        let has_decl = if raw.is_null() {
            false
        } else {
            // SAFETY: `raw` is NUL-terminated.
            let non_empty = !unsafe { cstr_bytes(raw) }.is_empty();
            // SAFETY: frees temporary buffer.
            unsafe { sift_host_free(raw.cast()) };
            non_empty
        };
        if has_decl {
            // SAFETY: returns relation name.
            let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
            return Err(raise_pg_err(
                R3_ERR_OBJ_NOT_PREREQ,
                &format!(
                    "cannot set option \"paths\" on sift_table \"{rname}\" while sift.table_paths has declarations for it"
                ),
                None,
                Some(&format!(
                    "Clear them first with SELECT sift.table_set_paths('{rname}'::regclass, column_name, NULL)."
                )),
            ));
        }
        // SAFETY: `value` is null or NUL-terminated.
        let expl =
            explicit_paths_opt(unsafe { cstr_bytes(value) }).and_then(|b| CString::new(b).ok());
        validate_paths_spec(rel, expl.as_ref().map_or(ptr::null(), |c| c.as_ptr()))
    })
}

/// Entrypoint for `sift_tbl_f2_path_identity`.
///
/// # Safety
/// `store`, `flags_out`, and `hash16_out` must be valid pointers.
pub(crate) unsafe fn sift_rs_tbl_f2_path_identity(
    store: *const c_void,
    leaf: c_int,
    flags_out: *mut u8,
    hash16_out: *mut u16,
) {
    let mut is_path = false;
    let mut meta = CR3PathDefMeta::default();
    // SAFETY: reads leaf path metadata from `SiftF2Store`.
    unsafe { sift_r3_pth_leaf_meta(store, leaf, &mut is_path, &mut meta) };
    let h = if is_path { compute_path_hash(&meta) } else { 0 };
    // SAFETY: caller provides writable outputs.
    unsafe {
        *flags_out = (h >> 16) as u8;
        *hash16_out = h as u16;
    }
}

/// Entrypoint for `sift_tbl_f2_paths_changed`.
///
/// # Safety
/// `rel` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_tbl_f2_paths_changed(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: flushes slabs, invalidates rel, notes uncommitted layout inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_pth_changed_try(rel, eb)) }
}

/// Entrypoint for `sift_tbl_f2_add_path_leaves`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_add_path_leaves(
    rel: *mut c_void,
    store: *mut c_void,
    attno: c_int,
    n: c_int,
    out_next: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut k: c_int = 0;
        let mut attname: *const c_char = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: populates `path_def[n..n+k]` inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_pth_add_leaves_try(rel, store, attno, n, &mut k, &mut attname, eb) }
        })?;
        if k > 0 {
            let mut defs = Vec::with_capacity(k as usize);
            for i in 0..k {
                let mut is_path = false;
                let mut meta = CR3PathDefMeta::default();
                // SAFETY: reads initialized leaf metadata from `store`.
                unsafe { sift_r3_pth_leaf_meta(store, n + i, &mut is_path, &mut meta) };
                defs.push(meta);
            }
            // SAFETY: checks distinctness of `defs`.
            host_try(|eb| unsafe {
                sift_rs_tbl_f2_paths_distinct(rel, defs.as_ptr(), k, attname, eb)
            })?;
        }
        // SAFETY: caller provides writable `out_next`.
        unsafe { *out_next = n + k };
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_paths_ready`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_paths_ready(
    rel: *mut c_void,
    store: *mut c_void,
    ready_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks all parts in snapshot for path leaves inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| sift_r3_pth_ready_try(rel, store, ready_out, eb))
    }
}
