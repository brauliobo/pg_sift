//! Checked PostgreSQL C-API gateway returning `Result<..., SiftError>`.
//!
//! Consolidates non-throwing `MCXT_ALLOC_NO_OOM` allocation wrappers and
//! `PG_TRY`-guarded relation/array helpers so downstream crates never call
//! throwing PG C functions without an explicit error boundary.

use core::ffi::{c_char, c_int};

use sift_abi::handles::ArrayType;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::consts::{MCXT_ALLOC_HUGE, PG_MAX_ALLOC_SIZE};

const PG_ALLOC_NO_OOM: c_int = 0x02;

use super::error::err_from_buf;
use super::externs;
use super::mcxt::{mcxt_current, pg_alloc_cur, pg_alloc_in};
use super::rel::PgRel;
use super::server;
use super::try_call::pg_try_call;
use super::types::LockMode;

/// Checked wrapper around PostgreSQL's `MemoryContextAllocExtended` that always
/// forces `MCXT_ALLOC_NO_OOM` and validates `PG_MAX_ALLOC_SIZE` for non-huge
/// allocations so PostgreSQL never `ereport(ERROR)` longjmps.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[inline]
pub unsafe fn mcxt_alloc_extended_checked(
    cx: *mut HostMemCtx,
    bytes: usize,
    flags: c_int,
) -> Result<*mut u8, SiftError> {
    let huge = (flags & MCXT_ALLOC_HUGE) != 0;
    if !huge && bytes > PG_MAX_ALLOC_SIZE {
        return Err(SiftError::oom(
            "allocation exceeds MaxAllocSize",
            "Reduce allocation size or use MCXT_ALLOC_HUGE.",
        ));
    }
    let mcx = if cx.is_null() {
        // SAFETY: backend thread has a valid `CurrentMemoryContext`.
        unsafe { mcxt_current() }
    } else {
        cx
    };
    if mcx.is_null() {
        return Err(SiftError::invariant("null MemoryContext"));
    }
    let sz = bytes.max(1);
    // SAFETY: `mcx` is non-null, `MCXT_ALLOC_NO_OOM` is set, and non-huge `sz <= PG_MAX_ALLOC_SIZE`.
    let ptr = unsafe { externs::MemoryContextAllocExtended(mcx, sz, flags | PG_ALLOC_NO_OOM) };
    if ptr.is_null() {
        return Err(SiftError::oom(
            "out of memory",
            "Raise work_mem or reduce concurrent query memory.",
        ));
    }
    Ok(ptr)
}

/// Allocates `bytes` (at least 1) uninitialized bytes in `cx` (or
/// `CurrentMemoryContext` when null) without `ereport(ERROR)`.
#[inline]
pub fn palloc_in_checked(cx: *mut HostMemCtx, bytes: usize) -> Result<*mut u8, SiftError> {
    pg_alloc_in(cx, bytes, false)
}

/// Allocates `bytes` (at least 1) zero-initialized bytes in `cx` (or
/// `CurrentMemoryContext` when null) without `ereport(ERROR)`.
#[inline]
pub fn palloc0_in_checked(cx: *mut HostMemCtx, bytes: usize) -> Result<*mut u8, SiftError> {
    pg_alloc_in(cx, bytes, true)
}

/// Allocates `bytes` (at least 1) uninitialized bytes in `CurrentMemoryContext`
/// without `ereport(ERROR)`.
#[inline]
pub fn palloc_checked(bytes: usize) -> Result<*mut u8, SiftError> {
    pg_alloc_cur(bytes, false)
}

/// Allocates `bytes` (at least 1) zero-initialized bytes in `CurrentMemoryContext`
/// without `ereport(ERROR)`.
#[inline]
pub fn palloc0_checked(bytes: usize) -> Result<*mut u8, SiftError> {
    pg_alloc_cur(bytes, true)
}

/// Allocates `bytes` (at least 1) bytes aligned to `align` in `cx` (or
/// `CurrentMemoryContext` when null) without `ereport(ERROR)`.
///
/// `align` must be `0` (default PG alignment) or a power of two.
#[inline]
pub fn palloc_aligned_in_checked(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> Result<*mut u8, SiftError> {
    if align != 0 && !align.is_power_of_two() {
        return Err(SiftError::invalid(
            "palloc_aligned_checked: alignment must be a power of two",
        ));
    }
    let mut eb = SiftErrBuf::default();
    let sz = bytes.max(1);
    // SAFETY: `sift_host_alloc` uses `MCXT_ALLOC_NO_OOM` and populates `eb` on null return.
    let ptr =
        unsafe { crate::c::sift_host_alloc(cx, core::ptr::null_mut(), sz, align, zero, &mut eb) };
    if ptr.is_null() {
        return Err(err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(ptr)
}

/// Allocates `bytes` (at least 1) bytes aligned to `align` in `CurrentMemoryContext`
/// without `ereport(ERROR)`.
#[inline]
pub fn palloc_aligned_checked(
    bytes: usize,
    align: usize,
    zero: bool,
) -> Result<*mut u8, SiftError> {
    palloc_aligned_in_checked(core::ptr::null_mut(), bytes, align, zero)
}

/// Copies `values` into `cx` (or `CurrentMemoryContext` when null) without `ereport(ERROR)`.
/// The memory context owns the copy.
#[inline]
pub fn palloc_copy_in_checked<T: Copy>(
    cx: *mut HostMemCtx,
    values: &[T],
) -> Result<*mut T, SiftError> {
    let bytes = core::mem::size_of_val(values);
    let ptr = palloc_aligned_in_checked(cx, bytes, core::mem::align_of::<T>(), false)?.cast::<T>();
    // SAFETY: the fresh allocation is aligned for `T`, holds `values.len()` slots and cannot overlap `values`.
    unsafe { ptr.copy_from_nonoverlapping(values.as_ptr(), values.len()) };
    Ok(ptr)
}

/// Reallocates `ptr` to `new_bytes` (at least 1) inside `SIFT_HOST_TRY`, returning
/// `Err(SiftError)` instead of `ereport(ERROR)` on failure.
///
/// If `ptr` is null, allocates a fresh chunk in `CurrentMemoryContext`.
///
/// # Safety
/// When non-null, `ptr` must be a live PostgreSQL `palloc`-allocated pointer.
#[inline]
pub unsafe fn repalloc_checked(ptr: *mut u8, new_bytes: usize) -> Result<*mut u8, SiftError> {
    if ptr.is_null() {
        return palloc_checked(new_bytes);
    }
    let mut eb = SiftErrBuf::default();
    let sz = new_bytes.max(1);
    // SAFETY: `sift_host_realloc` wraps `repalloc` in `SIFT_HOST_TRY` and populates `eb` on error.
    let out = unsafe { crate::c::sift_host_realloc(ptr, core::ptr::null_mut(), sz, &mut eb) };
    if out.is_null() {
        return Err(err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(out)
}

/// Duplicates `bytes` with a trailing NUL byte into `cx` (or `CurrentMemoryContext`
/// when null) using `pg_alloc_in` — never triggers `ereport(ERROR)`.
#[inline]
pub fn pstrdup_bytes_in_checked(
    cx: *mut HostMemCtx,
    bytes: &[u8],
) -> Result<*mut c_char, SiftError> {
    let total = bytes
        .len()
        .checked_add(1)
        .ok_or_else(|| SiftError::oom("pstrdup length overflow", "Reduce string length."))?;
    let ptr = pg_alloc_in(cx, total, false)?;
    // SAFETY: `pg_alloc_in` returned a writable allocation of `bytes.len() + 1` bytes.
    unsafe { crate::guard::write_cstr(ptr, bytes) };
    Ok(ptr.cast::<c_char>())
}

/// Duplicates `s` with a trailing NUL byte into `cx` (or `CurrentMemoryContext`
/// when null) using `pg_alloc_in` — never triggers `ereport(ERROR)`.
#[inline]
pub fn pstrdup_in_checked(cx: *mut HostMemCtx, s: &str) -> Result<*mut c_char, SiftError> {
    pstrdup_bytes_in_checked(cx, s.as_bytes())
}

/// Duplicates `s` with a trailing NUL byte into `CurrentMemoryContext` using
/// `pg_alloc_in` — never triggers `ereport(ERROR)`.
#[inline]
pub fn pstrdup_checked(s: &str) -> Result<*mut c_char, SiftError> {
    pstrdup_in_checked(core::ptr::null_mut(), s)
}

/// Opens table `relid` with `lockmode` inside `PG_TRY`, returning an RAII [`PgRel`].
///
/// # Safety
/// Must be called on a PostgreSQL backend thread in a valid transaction state.
#[inline]
pub unsafe fn table_open_try(relid: u32, lockmode: LockMode) -> Result<PgRel, SiftError> {
    // SAFETY: `table_open` is executed inside `pg_try_call` with no Rust `Drop` locals.
    let raw = unsafe { pg_try_call(|| server::table_open(relid, lockmode.as_raw())) }?;
    // SAFETY: `raw` was opened with `table_open(..., lockmode)`.
    unsafe { PgRel::from_table(raw, lockmode.as_raw()) }
        .ok_or_else(|| SiftError::invariant("table_open returned null"))
}

/// Opens index `relid` with `lockmode` inside `PG_TRY`, returning an RAII [`PgRel`].
///
/// # Safety
/// Must be called on a PostgreSQL backend thread in a valid transaction state.
#[inline]
pub unsafe fn index_open_try(relid: u32, lockmode: LockMode) -> Result<PgRel, SiftError> {
    // SAFETY: `index_open` is executed inside `pg_try_call` with no Rust `Drop` locals.
    let raw = unsafe { pg_try_call(|| server::index_open(relid, lockmode.as_raw())) }?;
    // SAFETY: `raw` was opened with `index_open(..., lockmode)`.
    unsafe { PgRel::from_index(raw, lockmode.as_raw()) }
        .ok_or_else(|| SiftError::invariant("index_open returned null"))
}

/// Opens relation `relid` with `lockmode` inside `PG_TRY`, returning an RAII [`PgRel`].
///
/// # Safety
/// Must be called on a PostgreSQL backend thread in a valid transaction state.
#[inline]
pub unsafe fn relation_open_try(relid: u32, lockmode: LockMode) -> Result<PgRel, SiftError> {
    // SAFETY: `relation_open` is executed inside `pg_try_call` with no Rust `Drop` locals.
    let raw = unsafe { pg_try_call(|| server::relation_open(relid, lockmode.as_raw())) }?;
    // SAFETY: `raw` was opened with `relation_open(..., lockmode)`.
    unsafe { PgRel::from_relation(raw, lockmode.as_raw()) }
        .ok_or_else(|| SiftError::invariant("relation_open returned null"))
}

/// Calls PostgreSQL `construct_array` inside `PG_TRY`.
///
/// # Safety
/// `elems` must be valid for `nelems` readable `Datum`s when `nelems > 0`, and
/// `elmtype`/`elmlen`/`elmbyval`/`elmalign` must match the element type.
#[inline]
pub unsafe fn construct_array_try(
    elems: *mut usize,
    nelems: c_int,
    elmtype: u32,
    elmlen: c_int,
    elmbyval: bool,
    elmalign: c_char,
) -> Result<*mut ArrayType, SiftError> {
    // SAFETY: `construct_array` is executed inside `pg_try_call` with no Rust `Drop` locals.
    unsafe {
        pg_try_call(|| externs::construct_array(elems, nelems, elmtype, elmlen, elmbyval, elmalign))
    }
}

/// Calls PostgreSQL `construct_array_builtin` inside `PG_TRY`.
///
/// # Safety
/// `elems` must be valid for `nelems` readable `Datum`s when `nelems > 0`, and
/// `elmtype` must be a built-in type supported by `construct_array_builtin`.
#[inline]
pub unsafe fn construct_array_builtin_try(
    elems: *mut usize,
    nelems: c_int,
    elmtype: u32,
) -> Result<*mut u8, SiftError> {
    // SAFETY: `construct_array_builtin` is executed inside `pg_try_call` with no Rust `Drop` locals.
    unsafe { pg_try_call(|| externs::construct_array_builtin(elems, nelems, elmtype)) }
}
