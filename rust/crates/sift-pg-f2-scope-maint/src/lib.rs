//! Format 2 cold scope store, cube build/refresh, and preagg maintenance.
pub use sift_pg_f2_storage::consts;
#[cfg(feature = "host-pg")]
pub mod cube;
#[cfg(feature = "host-pg")]
pub mod host;
#[cfg(feature = "host-pg")]
pub mod preagg;
#[cfg(feature = "host-pg")]
pub mod scope;
pub mod shared;
#[cfg(feature = "host-pg")]
mod f2 {
    pub use crate::{consts, cube, preagg, scope};
}
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::frame::pg_result;
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn pg_result_val<T>(
    rel: *mut sift_abi::HostRel,
    f: impl FnOnce() -> Result<T, sift_host::SiftError>,
) -> T {
    let mut out = None;
    unsafe {
        pg_result(rel, || {
            out = Some(f()?);
            Ok(())
        });
    }
    match out {
        Some(v) => v,
        None => sift_pg_base::guard::diverge_abort("pg_result_val"),
    }
}
#[cfg(feature = "host-pg")]
use sift_pg_base::{abi, c, ffi_catch_or, guard, pg};
#[cfg(feature = "host-pg")]
use sift_pg_core::{kll, kll_wire};
#[cfg(feature = "host-pg")]
pub unsafe fn pg_status(
    rel: *mut sift_abi::HostRel,
    f: impl FnOnce(&mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus,
) {
    unsafe {
        pg::frame::pg_rs_call(rel, |err| {
            let mut status = sift_abi::SiftStatus::Ok;
            let guard = guard::run_ffi(err, || {
                status = f(err);
                Ok(())
            });
            if guard.is_ok() { status } else { guard }
        })
    }
}
#[cfg(feature = "host-pg")]
pub fn nullable_mut<T>(values: &mut [T]) -> *mut T {
    if values.is_empty() {
        core::ptr::null_mut()
    } else {
        values.as_mut_ptr()
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn check_status(status: sift_abi::SiftStatus) -> Result<(), sift_abi::SiftStatus> {
    if status.is_ok() { Ok(()) } else { Err(status) }
}
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn pg_try_fn(
    rel: *mut sift_abi::HostRel,
    f: impl FnOnce() -> Result<(), sift_host::SiftError>,
) {
    unsafe { sift_pg_base::pg::frame::pg_result(rel, f) }
}
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn cast_fn_ptr<F: Copy>(p: *const core::ffi::c_void) -> F {
    unsafe { core::ptr::read((&raw const p).cast::<F>()) }
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn call_host_ptr(
    f: impl FnOnce(*mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus,
) -> Result<(), sift_host::SiftError> {
    guard::call_host(|eb| f(eb))
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn call_host_val<T>(
    f: impl FnOnce(*mut sift_abi::SiftErrBuf) -> Result<T, sift_abi::SiftStatus>,
) -> Result<T, sift_host::SiftError> {
    let mut out: Option<T> = None;
    guard::call_host(|eb| match f(eb) {
        Ok(v) => {
            out = Some(v);
            sift_abi::SiftStatus::Ok
        }
        Err(st) => st,
    })?;
    out.ok_or_else(|| {
        err_of(
            sift_abi::SiftStatus::ErrInvariant,
            "call_host_val missing output",
        )
    })
}
#[cfg(feature = "host-pg")]
#[inline]
pub fn status_of(
    err: *mut sift_abi::SiftErrBuf,
    res: Result<(), sift_host::SiftError>,
) -> sift_abi::SiftStatus {
    match res {
        Ok(()) => sift_abi::SiftStatus::Ok,
        Err(e) => unsafe { guard::write_error(err, &e) },
    }
}
#[cfg(feature = "host-pg")]
#[cold]
#[inline(never)]
pub fn err_of(status: sift_abi::SiftStatus, msg: &str) -> sift_host::SiftError {
    let mut eb = sift_abi::SiftErrBuf::default();
    eb.set(status, msg, "", "");
    guard::err_from_buf(status, &eb)
}
#[cfg(feature = "host-pg")]
#[cold]
#[inline(never)]
pub fn err_of_hint(status: sift_abi::SiftStatus, msg: &str, hint: &str) -> sift_host::SiftError {
    let mut eb = sift_abi::SiftErrBuf::default();
    eb.set(status, msg, "", hint);
    guard::err_from_buf(status, &eb)
}
