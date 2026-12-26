//! Format 1 live C-ABI cutover (`r3_f1_bm_ffi`):
//! `src/col/f1/{seg_write,seg,order,keycols,scope,conn,track,build,maint,...}`
//! And `src/col/f1_engine/**`, backed by `sift-f1-col` + `sift-f1-store`.
//!
//! Strictly `f1 ⊥ f2`: zero imports from any `sift-f2-*` or `f2*` module.
//! Zero `longjmp` ever crosses a Rust stack frame. Every `unsafe` block is
//! Documented with `// SAFETY:`, and zero `mul_add` is used.

pub mod abi;
pub mod b1_exports;
pub mod build;
pub mod conn;
pub mod f1_engine;
pub mod keycols;
pub mod leaf_b1;
pub mod leaf_b1_seg;
pub mod leaf_b1_sort;
pub mod leaf_b2;
pub mod maint;
pub mod order;
pub mod pg_req_a;
pub mod root;
pub mod scope;
pub mod seg;
pub mod seg_write;
pub mod track;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

#[inline]
pub(crate) fn corrupt_err(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptData {
        msg: msg.into(),
        detail: String::new(),
    }
}

#[inline]
pub(crate) fn invalid_err(msg: impl Into<String>) -> SiftError {
    SiftError::InvalidParam { msg: msg.into() }
}

#[inline]
pub(crate) fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    crate::guard::err_from_buf(st, eb)
}

#[inline]
pub(crate) fn check_host_st(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, eb))
    }
}

/// Allocates `bytes` in `cx` (or `CurrentMemoryContext` when null) via `sift_host_alloc_huge`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[inline]
pub(crate) unsafe fn alloc_huge_in(
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
    zero: bool,
) -> Result<*mut core::ffi::c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc_huge` wraps PG allocation in `SIFT_HOST_TRY`.
    let p =
        unsafe { crate::flip5_agg_exec::sift_host_alloc_huge(cx, bytes.max(1), 0, zero, &mut eb) };
    if p.is_null() {
        let st = if eb.status != 0 {
            SiftStatus::from_u32(eb.status)
        } else {
            SiftStatus::ErrOom
        };
        return Err(err_from_buf(st, &eb));
    }
    Ok(p)
}

/// Allocates in `cx` when `cur` is null, else grows `cur` via `sift_host_realloc_huge`.
///
/// # Safety
/// `cx` must be null or valid `MemoryContext`; `cur` must be null or a live PG allocation.
#[inline]
pub(crate) unsafe fn regrow_huge_in(
    cx: *mut sift_abi::HostMemCtx,
    cur: *mut core::ffi::c_void,
    bytes: usize,
) -> Result<*mut core::ffi::c_void, SiftError> {
    if cur.is_null() {
        // SAFETY: forwarded from caller.
        return unsafe { alloc_huge_in(cx, bytes, false) };
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_realloc_huge` wraps `repalloc_huge` in `SIFT_HOST_TRY`.
    let p = unsafe { crate::flip5_agg_exec::sift_host_realloc_huge(cur, bytes.max(1), &mut eb) };
    if p.is_null() {
        let st = if eb.status != 0 {
            SiftStatus::from_u32(eb.status)
        } else {
            SiftStatus::ErrOom
        };
        return Err(err_from_buf(st, &eb));
    }
    Ok(p)
}

#[inline]
pub(crate) const fn align8(x: usize) -> usize {
    (x + 7) & !7
}

#[inline]
pub(crate) const fn align8_u64(x: u64) -> u64 {
    (x + 7) & !7
}

#[inline]
pub(crate) const fn zero_si() -> crate::am_table_ffi::f1_gorder::StringInfoDataC {
    crate::am_table_ffi::f1_gorder::StringInfoDataC {
        data: core::ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
    }
}

#[inline]
pub(crate) fn status_from_u32(v: u32) -> SiftStatus {
    match v {
        0 => SiftStatus::Ok,
        1 => SiftStatus::ErrCorruptData,
        2 => SiftStatus::ErrCorruptIndex,
        3 => SiftStatus::ErrLimit,
        4 => SiftStatus::ErrInvalidParam,
        5 => SiftStatus::ErrUnsupported,
        6 => SiftStatus::ErrOom,
        7 => SiftStatus::ErrCanceled,
        _ => SiftStatus::ErrHostPropagate,
    }
}
