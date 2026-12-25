//! Live C-ABI cutover for remaining `src/col/am/`, `src/table/`,
//! And `src/table/f2/**`, backed by `sift-col-am`, `sift-table-am`, and
//! `sift-table-f2`.
//!
//! Zero `longjmp` ever crosses a Rust frame: every fallible PostgreSQL host
//! Callback runs inside `SIFT_HOST_TRY` / `SIFT_HOST_CATCH`, and every C
//! Entrypoint enters Rust via `SIFT_RS_CALL`.

pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub(crate) use sift_abi::pg::INVALID_OID;
pub mod cd_api;
pub mod cd_api_ext;
pub mod cd_api_io;
pub mod cd_compact;
pub mod cd_dir_cov;
pub mod cd_dir_io;
pub mod cd_flush;
pub mod cd_fold;
pub mod cd_fold_orch;
pub mod cd_gc_orch;
pub mod cd_io;
pub mod cd_maint_orch;
pub mod cd_mapcache;
pub mod cd_mapcache_ops;
pub mod cd_orch;
pub mod cd_point;
pub mod cd_scan;
pub mod cd_xlog;
pub mod col_am_conn;
pub mod col_am_lock;
pub mod col_am_options;
pub mod col_am_preds;
pub mod col_am_preds_core;
pub mod col_am_rel;
pub mod col_am_relopts;
pub mod col_am_router;
pub mod lock_esc;
pub mod lock_esc_ops;
pub mod lock_ovf;
pub mod lock_ovf_hash;
pub mod lock_row;
pub mod lock_tier1;
pub mod lock_tier1_settle;
pub mod lock_tier1_xact;
pub mod pg_leaf;
pub mod table_am_router;
pub mod table_utility;
pub mod table_utility_ddl;
pub mod tbl_am;
pub mod tbl_am_leaf;
pub mod tbl_blob;
pub mod tbl_cache_util;
pub mod tbl_chain_cache;
pub mod tbl_ddl;
pub mod tbl_defaults_paths;
pub mod tbl_dml;
pub mod tbl_f2_api_aux;
pub mod tbl_f2_api_cache;
pub mod tbl_f2_api_dml_scan;
pub mod tbl_f2_api_slot_vac;
pub mod tbl_f2_engines;
pub mod tbl_gcache;
pub mod tbl_gcache_fb;
pub mod tbl_leaf;
pub mod tbl_leaf_ext;
pub mod tbl_leaf_fast;
pub mod tbl_mvcc;
pub mod tbl_ops_upgrade;
pub mod tbl_opts_leaf;
pub mod tbl_opts_orch;
pub mod tbl_page_sample;
pub mod tbl_row_leaf;
pub mod tbl_row_orch;
pub mod tbl_scan;
pub mod tbl_scan_prune;
pub mod tbl_slot_fetch;
pub mod tbl_util_leaf;
pub mod tbl_vac_dml_scan;
pub mod tbl_vacuum;
pub mod tbl_vm;

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

pub(crate) fn matching_keys<'a, K: Copy + 'a, V: 'a>(
    iter: impl Iterator<Item = (&'a K, &'a V)>,
    pred: impl Fn(&V) -> bool,
) -> Vec<K> {
    iter.filter(|(_, v)| pred(v)).map(|(k, _)| *k).collect()
}

pub(crate) fn unsupported_format_major_err(
    kind: &str,
    major: u16,
    ver: &str,
    hint: &str,
) -> SiftError {
    raise_pg_err(
        R3_ERR_FEATURE_NOT_SUPPORTED,
        &format!("{kind} has no engine for format major {major} in pg_sift {ver}"),
        None,
        Some(hint),
    )
}

use crate::c_host::sift_host_alloc;
pub(crate) use crate::guard::err_from_buf;

pub const LOCK_WAIT_BLOCK: c_int = 0;
pub const LOCK_WAIT_SKIP: c_int = 1;
pub const R3_ERR_SERIALIZATION: c_int = 9;
pub const SIFT_CDDIR_CHAIN_MASK: u16 = 1;
pub const SIFT_CDDIR_MAGIC: u32 = 0x4344_4452;
pub const SIFT_CDDIR_VER: u16 = 1;
pub const SIFT_CDLA_INDEXED_DIR: u16 = 1 << 4;
pub const SIFT_CDPG_LEAVES: u16 = 1 << 3;
pub const SIFT_META_QUARANTINED: u32 = 0x0004_0000;
pub const SIFT_PARTENTRY_HAS_COL_DELTA: u32 = 1 << 5;
pub const SIFT_PD_TID_MASK: u64 = (1u64 << 48) - 1;
pub const SK_SEARCHARRAY: u32 = 0x0020;
pub const SNAPSHOT_ANY: c_int = 2;
pub const SNAPSHOT_DIRTY: c_int = 4;
pub const SNAPSHOT_MVCC: c_int = 0;
pub const SUBXACT_EVENT_ABORT_SUB: c_int = 2;
pub const SUBXACT_EVENT_COMMIT_SUB: c_int = 1;
pub const TM_BEING_MODIFIED: c_int = 5;
pub const TM_DELETED: c_int = 4;
pub const TM_OK: c_int = 0;
pub const TM_SELF_MODIFIED: c_int = 2;
pub const TM_UPDATED: c_int = 3;
pub const XACT_EVENT_ABORT: c_int = 2;
pub const XACT_EVENT_COMMIT: c_int = 0;
pub const XACT_EVENT_PARALLEL_ABORT: c_int = 3;
pub const XACT_EVENT_PARALLEL_COMMIT: c_int = 1;
pub const XACT_EVENT_PREPARE: c_int = 4;
pub const XACT_EVENT_PRE_COMMIT: c_int = 5;

#[inline]
pub(crate) fn oom_err() -> SiftError {
    SiftError::Oom {
        msg: "out of memory".to_owned(),
        hint: String::new(),
    }
}

/// PostgreSQL-compatible `hash_combine(a, b)` (`src/include/common/hashfn.h`).
#[inline]
pub(crate) fn pg_hash_combine(a: u32, b: u32) -> u32 {
    a ^ b
        .wrapping_add(0x9e37_79b9)
        .wrapping_add(a << 6)
        .wrapping_add(a >> 2)
}

/// Converts a nullable C string pointer to `&[u8]` (empty if null).
///
/// # Safety
/// If non-null, `p` must point to a valid NUL-terminated C string.
#[inline]
pub(crate) unsafe fn cstr_bytes<'a>(p: *const c_char) -> &'a [u8] {
    if p.is_null() {
        b""
    } else {
        // SAFETY: caller guarantees `p` is a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(p) }.to_bytes()
    }
}

/// Converts a nullable C string pointer to UTF-8 `&str` (empty if null or non-UTF8).
///
/// # Safety
/// If non-null, `p` must point to a valid NUL-terminated C string.
#[inline]
pub(crate) unsafe fn cstr_str<'a>(p: *const c_char) -> &'a str {
    // SAFETY: caller guarantees `p` is null or a valid NUL-terminated C string.
    core::str::from_utf8(unsafe { cstr_bytes(p) }).unwrap_or("")
}

/// Allocates `bytes` in `cx` (null => `CurrentMemoryContext`) via `sift_host_alloc`.
pub(crate) fn pg_alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` runs under `SIFT_HOST_TRY` and populates `eb` on failure.
    let ptr = unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 8, zero, &mut eb) };
    if ptr.is_null() {
        return Err(if eb.status != 0 {
            err_from_buf(SiftStatus::ErrOom, &eb)
        } else {
            oom_err()
        });
    }
    Ok(ptr)
}

/// Duplicates `bytes` as a NUL-terminated C string in `cx` (null => `CurrentMemoryContext`).
pub(crate) fn pg_strdup_in(cx: *mut HostMemCtx, bytes: &[u8]) -> Result<*mut c_char, SiftError> {
    let raw = pg_alloc_in(cx, bytes.len() + 1, false)?.cast::<u8>();
    // SAFETY: `raw` has capacity `bytes.len() + 1` freshly allocated by `pg_alloc_in`.
    unsafe {
        if !bytes.is_empty() {
            ptr::copy_nonoverlapping(bytes.as_ptr(), raw, bytes.len());
        }
        *raw.add(bytes.len()) = 0;
    }
    Ok(raw.cast::<c_char>())
}

unsafe extern "C" {
    pub(crate) fn sift_r3_raise_err_try(
        code_tag: c_int,
        msg: *const c_char,
        detail: *const c_char,
        hint: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Well-known SQLSTATE tags understood by `sift_r3_raise_err_try`.
pub(crate) const R3_ERR_INTERNAL: c_int = 0;
pub(crate) const R3_ERR_INVALID_PARAM: c_int = 1;
pub(crate) const R3_ERR_FEATURE_NOT_SUPPORTED: c_int = 2;
pub(crate) const R3_ERR_PROGRAM_LIMIT_EXCEEDED: c_int = 3;
pub(crate) const R3_ERR_LOCK_NOT_AVAILABLE: c_int = 4;
pub(crate) const R3_ERR_UNDEFINED_COLUMN: c_int = 5;
pub(crate) const R3_ERR_UNDEFINED_OBJECT: c_int = 6;
pub(crate) const R3_ERR_EVENT_TRIGGER_PROTOCOL: c_int = 7;
pub(crate) const R3_ERR_WRONG_OBJECT_TYPE: c_int = 8;
pub(crate) const R3_ERR_SERIALIZATION_FAILURE: c_int = 9;
pub(crate) const R3_ERR_TOO_MANY_COLUMNS: c_int = 10;
pub(crate) const R3_ERR_OBJ_NOT_PREREQ: c_int = 11;
pub(crate) const R3_ERR_DEPENDENT_OBJECTS: c_int = 12;
pub(crate) const R3_ERR_DUPLICATE_COLUMN: c_int = 13;
pub(crate) const R3_ERR_DATATYPE_MISMATCH: c_int = 14;
pub(crate) const R3_ERR_DATA_CORRUPTED: c_int = 15;
pub(crate) const R3_ERR_UNDEFINED_TABLE: c_int = 16;

/// Raises a PostgreSQL error with an exact SQLSTATE via `SIFT_HOST_TRY` so
/// `sift_ffi_top->saved_err` preserves the exact PG `ErrorData` without
/// `longjmp` ever crossing a Rust frame.
pub(crate) fn raise_pg_err(
    code_tag: c_int,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> SiftError {
    let c_msg =
        CString::new(msg).unwrap_or_else(|_| CString::new("sift error").unwrap_or_default());
    let c_det = detail.and_then(|s| CString::new(s).ok());
    let c_hnt = hint.and_then(|s| CString::new(s).ok());
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_raise_err_try` captures the PG `ErrorData` inside `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_r3_raise_err_try(
            code_tag,
            c_msg.as_ptr(),
            c_det.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            c_hnt.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            &mut eb,
        )
    };
    err_from_buf(st, &eb)
}

/// Invokes fallible Rust logic inside a `SiftFfiFrame` and raises any `SiftError` via PG.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread; `rel` is null or a valid `Relation`.
#[inline]
pub(crate) unsafe fn tbl_pg_void(rel: *mut c_void, f: impl FnOnce() -> Result<(), SiftError>) {
    // SAFETY: `pg_rs_call` pushes/pops `SiftFfiFrame` and diverges only after `f` drops.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| crate::guard::run_ffi(eb, f));
    }
}

/// Invokes fallible Rust logic returning `T: Default` inside a `SiftFfiFrame`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread; `rel` is null or a valid `Relation`.
#[inline]
pub(crate) unsafe fn tbl_pg_val<T: Default>(
    rel: *mut c_void,
    f: impl FnOnce() -> Result<T, SiftError>,
) -> T {
    let mut out = T::default();
    // SAFETY: `pg_rs_call` pushes/pops `SiftFfiFrame` and diverges only after `f` drops.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| {
            crate::guard::run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        });
    }
    out
}

/// Invokes fallible Rust logic returning `*mut T` inside a `SiftFfiFrame`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread; `rel` is null or a valid `Relation`.
#[inline]
pub(crate) unsafe fn tbl_pg_ptr<T>(
    rel: *mut c_void,
    f: impl FnOnce() -> Result<*mut T, SiftError>,
) -> *mut T {
    let mut out: *mut T = ptr::null_mut();
    // SAFETY: `pg_rs_call` pushes/pops `SiftFfiFrame` and diverges only after `f` drops.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| {
            crate::guard::run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        });
    }
    out
}

/// Invokes fallible Rust logic returning `*const T` inside a `SiftFfiFrame`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread; `rel` is null or a valid `Relation`.
#[inline]
pub(crate) unsafe fn tbl_pg_cptr<T>(
    rel: *mut c_void,
    f: impl FnOnce() -> Result<*const T, SiftError>,
) -> *const T {
    let mut out: *const T = ptr::null();
    // SAFETY: `pg_rs_call` pushes/pops `SiftFfiFrame` and diverges only after `f` drops.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| {
            crate::guard::run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        });
    }
    out
}

/// Invokes a `(*mut SiftErrBuf) -> SiftStatus` Rust FFI body inside a `SiftFfiFrame`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread; `rel` is null or a valid `Relation`.
#[inline]
pub(crate) unsafe fn rs_void(rel: *mut c_void, f: impl FnOnce(*mut SiftErrBuf) -> SiftStatus) {
    // SAFETY: delegates to `pg_rs_call`.
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(rel, f) };
}

/// Invokes a `(*mut T, *mut SiftErrBuf) -> SiftStatus` Rust FFI body inside a `SiftFfiFrame`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread; `rel` is null or a valid `Relation`.
#[inline]
pub(crate) unsafe fn rs_out<T: Copy>(
    rel: *mut c_void,
    init: T,
    f: impl FnOnce(*mut T, *mut SiftErrBuf) -> SiftStatus,
) -> T {
    let mut out = init;
    // SAFETY: delegates to `pg_rs_call`.
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| f(&mut out, eb)) };
    out
}
