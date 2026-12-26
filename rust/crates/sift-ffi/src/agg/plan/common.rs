//! Portable request types and C-ABI helpers shared across the planner domains.

use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free};
#[cfg(feature = "host-pg")]
use crate::ffi_guard;
#[cfg(feature = "host-pg")]
use crate::r3_f2_pc_ffi::pg_rs_call;

pub(crate) use crate::guard::{opt_slice as c_slice, opt_slice_mut as c_slice_mut};

/// Writes `val` to `out` when `out` is non-null.
///
/// # Safety
/// `out` must be null or point to valid writable memory for `T`.
#[inline]
pub(crate) unsafe fn write_opt<T>(out: *mut T, val: T) {
    // SAFETY: caller guarantees `out` is null or valid writable.
    if let Some(slot) = unsafe { out.as_mut() } {
        *slot = val;
    }
}

/// Dereferences a required non-null `*const T` or returns `SiftError::InvalidParam`.
///
/// # Safety
/// `p` must be null or point to a valid readable `T`.
#[inline]
pub(crate) unsafe fn req_ref<'a, T>(p: *const T, what: &str) -> Result<&'a T, SiftError> {
    // SAFETY: caller guarantees `p` is null or valid readable `T`.
    unsafe { p.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
        msg: format!("{what}: null pointer"),
    })
}

/// Dereferences a required non-null `*mut T` or returns `SiftError::InvalidParam`.
///
/// # Safety
/// `p` must be null or point to a valid writable `T`.
#[inline]
pub(crate) unsafe fn req_mut<'a, T>(p: *mut T, what: &str) -> Result<&'a mut T, SiftError> {
    // SAFETY: caller guarantees `p` is null or valid writable `T`.
    unsafe { p.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
        msg: format!("{what}: null pointer"),
    })
}

/// Regrows a host-`MemoryContext`-allocated C buffer (`*buf` of `*cap` elements) to hold `need`.
///
/// # Safety
/// `buf` must point to null or a buffer previously allocated by `sift_host_alloc` in `cxt`
/// containing at least `len <= *cap` initialized `T` elements.
pub(crate) unsafe fn host_regrow_in<T>(
    cxt: *mut HostMemCtx,
    buf: &mut *mut T,
    len: u32,
    cap: &mut u32,
    need: u32,
    first_cap: u32,
) {
    if need <= *cap {
        return;
    }
    let mut ncap = if *cap != 0 {
        cap.saturating_mul(2)
    } else {
        first_cap
    };
    while ncap < need {
        ncap = ncap.saturating_mul(2);
    }
    let bytes = (ncap as usize) * size_of::<T>();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` allocates in `cxt` wrapped in `SIFT_HOST_TRY`.
    let raw =
        unsafe { sift_host_alloc(cxt, ptr::null_mut(), bytes, align_of::<T>(), false, &mut eb) }
            .cast::<T>();
    if raw.is_null() {
        return;
    }
    if !buf.is_null() {
        if len > 0 {
            // SAFETY: old `*buf` holds `len <= *cap < ncap` initialized elements.
            unsafe { ptr::copy_nonoverlapping(*buf, raw, len as usize) };
        }
        // SAFETY: `*buf` was allocated by `sift_host_alloc`.
        unsafe { sift_host_free(buf.cast()) };
    }
    *buf = raw;
    *cap = ncap;
}

/// Runs a fallible Rust body from an exported `extern "C"` entrypoint with
/// zero live `Drop` locals across any PG `ereport(ERROR)` rethrow.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn pg_call<F>(f: F)
where
    F: FnOnce() -> Result<(), SiftError>,
{
    let body = |eb| ffi_guard!(eb, { f() });
    // SAFETY: `f` runs inside `ffi_guard!` and drops all Rust locals before
    // `pg_rs_call` invokes `sift_pg_raise_status` on any non-Ok status.
    unsafe {
        pg_rs_call(ptr::null_mut(), body);
    }
}

/// Runs a fallible Rust body returning a `Copy` (no-`Drop`) value from an
/// exported `extern "C"` entrypoint.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn pg_call_ret<T: Copy, F>(default: T, f: F) -> T
where
    F: FnOnce() -> Result<T, SiftError>,
{
    let mut out = default;
    let body = |eb| {
        ffi_guard!(eb, {
            out = f()?;
            Ok(())
        })
    };
    // SAFETY: `out` is `Copy` (no `Drop`); `f` drops all Rust locals before
    // `pg_rs_call` raises on any non-Ok status.
    unsafe {
        pg_rs_call(ptr::null_mut(), body);
    }
    out
}

/// Helper to populate a `SiftErrBuf` with status, message, and optional hint.
pub(crate) fn set_err(
    err: *mut SiftErrBuf,
    status: SiftStatus,
    msg: &str,
    hint: Option<&str>,
) -> SiftStatus {
    if err.is_null() {
        return status;
    }
    // SAFETY: caller passed a valid writable `SiftErrBuf`.
    let eb = unsafe { &mut *err };
    eb.status = status as u32;
    let mbytes = msg.as_bytes();
    let mlen = mbytes.len().min(eb.msg.len().saturating_sub(1));
    eb.msg[..mlen].copy_from_slice(&mbytes[..mlen]);
    eb.msg[mlen] = 0;
    eb.msg_len = mlen as u32;
    if let Some(h) = hint {
        let hbytes = h.as_bytes();
        let hlen = hbytes.len().min(eb.hint.len().saturating_sub(1));
        eb.hint[..hlen].copy_from_slice(&hbytes[..hlen]);
        eb.hint[hlen] = 0;
        eb.hint_len = hlen as u32;
    } else {
        eb.hint[0] = 0;
        eb.hint_len = 0;
    }
    eb.detail[0] = 0;
    eb.detail_len = 0;
    status
}

/// Shared C-ABI request/response envelope for consolidated `sift_rs_f6_*_op` dispatchers.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRsF6OpReq {
    pub u64: [u64; 4],
    pub i64: [i64; 2],
    pub f64: [f64; 8],
    pub p: [*const c_void; 12],
    pub pm: [*mut c_void; 6],
    pub out_u64: [u64; 2],
    pub out_f64: [f64; 4],
    pub u32: [u32; 8],
    pub i32: [i32; 8],
    pub out_i32: [i32; 4],
    pub out_u32: [u32; 2],
}
