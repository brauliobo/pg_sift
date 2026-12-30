use crate::c::{sift_host_alloc, sift_host_free};
pub use crate::guard::{opt_slice as c_slice, opt_slice_mut as c_slice_mut};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::frame::global as pg_global;
#[inline]
pub unsafe fn write_opt<T>(out: *mut T, val: T) {
    if let Some(slot) = unsafe { out.as_mut() } {
        *slot = val;
    }
}
#[inline]
pub unsafe fn req_ref<'a, T>(p: *const T, what: &str) -> Result<&'a T, SiftError> {
    unsafe { p.as_ref() }.ok_or_else(|| SiftError::invalid(format!("{what}: null pointer")))
}
#[inline]
pub unsafe fn req_mut<'a, T>(p: *mut T, what: &str) -> Result<&'a mut T, SiftError> {
    unsafe { p.as_mut() }.ok_or_else(|| SiftError::invalid(format!("{what}: null pointer")))
}
pub unsafe fn host_regrow_in<T>(
    cxt: *mut HostMemCtx,
    buf: &mut *mut T,
    len: u32,
    cap: &mut u32,
    need: u32,
    first_cap: u32,
) {
    unsafe {
        if need <= *cap {
            return;
        }
        let base = if *cap != 0 {
            cap.saturating_mul(2)
        } else {
            first_cap
        };
        let ncap = need
            .checked_next_power_of_two()
            .unwrap_or(u32::MAX)
            .max(base);
        let bytes = (ncap as usize) * size_of::<T>();
        let mut eb = SiftErrBuf::default();
        let raw = sift_host_alloc(cxt, ptr::null_mut(), bytes, align_of::<T>(), false, &mut eb)
            .cast::<T>();
        if raw.is_null() {
            return;
        }
        let old = *buf;
        if !old.is_null() {
            if len > 0 {
                sift_pg_base::guard::copy_opt(old, raw, len as usize);
            }
            sift_host_free(old);
        }
        *buf = raw;
        *cap = ncap;
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn pg_call<F>(f: F)
where
    F: FnOnce() -> Result<(), SiftError>,
{
    let body = |eb: &mut sift_abi::SiftErrBuf| unsafe { crate::guard::run_ffi(eb, || f()) };
    unsafe { pg_global::call(body) };
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn pg_call_ret<T: Copy, F>(default: T, f: F) -> T
where
    F: FnOnce() -> Result<T, SiftError>,
{
    unsafe {
        let mut out = default;
        let body = |eb: &mut sift_abi::SiftErrBuf| {
            crate::guard::run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        };
        pg_global::call(body);
        out
    }
}
pub fn set_err(
    err: *mut SiftErrBuf,
    status: SiftStatus,
    msg: &str,
    hint: Option<&str>,
) -> SiftStatus {
    if err.is_null() {
        return status;
    }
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
