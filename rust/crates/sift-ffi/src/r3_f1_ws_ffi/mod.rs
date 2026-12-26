//! Format 1 live C-ABI cutover (`src/col/f1/{wbuf/**,scan/**,amscan/**,reader*.c,src_*.c,store_ops*.c,store_prune.c,widescan.c}`),
//! Backed by `sift-f1-col` with strict `f1 ⊥ f2` isolation and zero `longjmp` across Rust frames.

use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};

pub mod abi;
pub mod abi_src;
pub mod amscan;
pub mod b3_exports;
pub mod b3_exports_wbuf;
pub mod b3_hooks_a;
pub mod b3_hooks_a2;
pub mod b3_hooks_a3;
pub mod b3_scan;
pub mod b3_scan_open;
pub mod b3_scan_scope;
pub mod b3_vtables;
pub mod b3_wbuf;
pub mod b3_wbuf_arena;
pub mod leaf_b3;
pub mod pagg_unit;
pub mod reader;
pub mod reader_meta;
pub mod reader_unit;
pub mod scan;
pub mod src_sel;
pub mod src_wide;
pub mod store_ops;
pub mod store_ops_batch;
pub mod store_ops_elem;
pub mod store_ops_member;
pub mod store_ops_par;
pub mod store_ops_zone;
pub mod store_prune;
#[cfg(feature = "testing")]
pub mod test_query;
pub mod wbuf;
pub mod widescan;

#[inline]
pub(crate) fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    SiftError::from_err_buf(st, eb)
}

#[inline]
pub(crate) fn corrupt_data_err(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptData {
        msg: msg.into(),
        detail: String::new(),
    }
}

#[inline]
pub(crate) fn unsupported_err(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::Unsupported {
        msg: msg.into(),
        detail: String::new(),
        hint: hint.into(),
    }
}

#[inline]
pub(crate) fn invariant_err(msg: impl Into<String>) -> SiftError {
    SiftError::Invariant { msg: msg.into() }
}

/// Allocates `bytes` in PostgreSQL memory context `cx` (or current context when null)
/// through `sift_host_alloc`, never allowing a `longjmp` across Rust.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
fn check_pg_alloc_ptr(p: *mut c_void, eb: &SiftErrBuf) -> Result<*mut c_void, SiftError> {
    if p.is_null() {
        if eb.status == 0 {
            return Err(SiftError::Oom {
                msg: "out of memory".to_owned(),
                hint: String::new(),
            });
        }
        return Err(err_from_buf(SiftStatus::from_u32(eb.status), eb));
    }
    Ok(p)
}

#[inline]
pub(crate) unsafe fn pg_alloc(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `cx` is null or valid `MemoryContext`; `eb` is a valid stack `SiftErrBuf`.
    let p = unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), align, zero, &mut eb) };
    check_pg_alloc_ptr(p, &eb)
}

/// Reallocates a PostgreSQL palloc'd block via `sift_host_realloc`.
///
/// # Safety
/// `ptr` must be a valid pointer previously returned by PostgreSQL `palloc`/`MemoryContextAlloc`.
#[inline]
pub(crate) unsafe fn pg_realloc(
    ptr_in: *mut c_void,
    new_bytes: usize,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `ptr_in` is a valid PG allocation; `eb` is valid stack memory.
    let p = unsafe { sift_host_realloc(ptr_in, ptr::null_mut(), new_bytes.max(1), &mut eb) };
    check_pg_alloc_ptr(p, &eb)
}

/// Frees a PostgreSQL allocation when non-null.
///
/// # Safety
/// `p` must be null or a valid pointer allocated by PostgreSQL `palloc`.
#[inline]
pub(crate) unsafe fn pg_free(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` is a valid non-null PostgreSQL allocation.
        unsafe { sift_host_free(p) };
    }
}

/// Creates a child PostgreSQL `AllocSetContext` under `parent` (or current context when null).
pub(crate) fn allocset_create(
    parent: *mut HostMemCtx,
    name: &'static core::ffi::CStr,
) -> Result<*mut HostMemCtx, SiftError> {
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: creates a child AllocSet under `SIFT_HOST_TRY`.
        unsafe { abi::r3_a_allocset_create(parent, name.as_ptr(), &mut cx, eb) }
    })?;
    Ok(cx)
}

/// Allocates `count` items of type `T` via `scan::palloc_try`.
///
/// # Safety
/// `err` must be a valid writable `SiftErrBuf`.
#[inline]
pub(crate) unsafe fn palloc_typed<T>(
    count: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let mut raw = ptr::null_mut();
    // SAFETY: allocates `count * size_of::<T>()` bytes under `SIFT_HOST_TRY`.
    let st = unsafe { scan::palloc_try(count * core::mem::size_of::<T>(), &mut raw, err) };
    if st == SiftStatus::Ok {
        Ok(raw.cast::<T>())
    } else {
        Err(st)
    }
}

/// Allocates `count` zeroed items of type `T` via `scan::palloc0_try`.
///
/// # Safety
/// `err` must be a valid writable `SiftErrBuf`.
#[inline]
pub(crate) unsafe fn palloc0_typed<T>(
    count: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let mut raw = ptr::null_mut();
    // SAFETY: allocates `count * size_of::<T>()` zeroed bytes under `SIFT_HOST_TRY`.
    let st = unsafe { scan::palloc0_try(count * core::mem::size_of::<T>(), &mut raw, err) };
    if st == SiftStatus::Ok {
        Ok(raw.cast::<T>())
    } else {
        Err(st)
    }
}

/// Allocates `count` items of type `T` in `cx` via `scan::alloc_in_try`.
///
/// # Safety
/// `cx` and `err` must be valid.
#[inline]
pub(crate) unsafe fn alloc_in_typed<T>(
    cx: *mut HostMemCtx,
    count: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let mut raw = ptr::null_mut();
    // SAFETY: allocates `count * size_of::<T>()` bytes in `cx` under `SIFT_HOST_TRY`.
    let st = unsafe { scan::alloc_in_try(cx, count * core::mem::size_of::<T>(), &mut raw, err) };
    if st == SiftStatus::Ok {
        Ok(raw.cast::<T>())
    } else {
        Err(st)
    }
}

/// Allocates `count` zeroed items of type `T` in `cx` via `scan::alloc_zero_in_try`.
///
/// # Safety
/// `cx` and `err` must be valid.
#[inline]
pub(crate) unsafe fn alloc_zero_in_typed<T>(
    cx: *mut HostMemCtx,
    count: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let mut raw = ptr::null_mut();
    // SAFETY: allocates `count * size_of::<T>()` zeroed bytes in `cx` under `SIFT_HOST_TRY`.
    let st =
        unsafe { scan::alloc_zero_in_try(cx, count * core::mem::size_of::<T>(), &mut raw, err) };
    if st == SiftStatus::Ok {
        Ok(raw.cast::<T>())
    } else {
        Err(st)
    }
}
