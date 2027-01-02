use crate::c::{sift_host_check_interrupts, sift_host_interrupt_pending};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[inline]
pub fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    crate::guard::err_from_buf(st, eb)
}
#[inline]
pub fn check_status(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    crate::guard::check_status(st, eb)
}
#[inline]
pub fn pg_try(f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    #[cfg(feature = "host-pg")]
    {
        crate::guard::call_host(f)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let mut eb = SiftErrBuf::default();
        let st = f(&mut eb);
        check_status(st, &eb)
    }
}
#[inline]
pub fn check_interrupts() -> Result<(), SiftError> {
    unsafe {
        if !sift_host_interrupt_pending() {
            return Ok(());
        }
        pg_try(|eb| sift_host_check_interrupts(eb))
    }
}

/// Finish a callback without an error parameter. Embedded calls keep the error for the enclosing guard.
///
/// # Safety
/// PostgreSQL may raise here. No Rust value needing drop may be live across the callback.
#[inline]
pub fn callback_result<T: Copy + Default>(result: Result<T, SiftError>) -> T {
    result.unwrap_or_else(|error| {
        #[cfg(feature = "host-pg")]
        super::frame::global::result(|| Err(error));
        #[cfg(not(feature = "host-pg"))]
        crate::kept::keep(error);
        T::default()
    })
}

/// Raises or logs a PostgreSQL report with the given level, SQLSTATE, message, and optional hint.
#[cfg(feature = "host-pg")]
pub fn pg_ereport(elevel: core::ffi::c_int, sqlstate: sift_host::SqlState, msg: &str, hint: Option<&str>) {
    use sift_pg_sys::pg;
    let cmsg = crate::cstr::cstring_lossy(msg);
    let chint = hint.map(crate::cstr::cstring_lossy);
    unsafe {
        if pg::errstart(elevel, core::ptr::null()) {
            let _ = pg::errcode(sqlstate.0 as core::ffi::c_int);
            let _ = pg::errmsg_internal(c"%s".as_ptr(), cmsg.as_ptr());
            if let Some(h) = &chint {
                let _ = pg::errhint(c"%s".as_ptr(), h.as_ptr());
            }
            pg::errfinish(core::ptr::null(), 0, core::ptr::null());
        }
    }
}

/// Logs a PostgreSQL message at the given `elevel` (e.g. `DEBUG1 = 14`).
#[cfg(feature = "host-pg")]
pub fn pg_log(elevel: core::ffi::c_int, msg: &str) {
    use sift_pg_sys::pg;
    let cmsg = crate::cstr::cstring_lossy(msg);
    unsafe {
        if pg::errstart(elevel, core::ptr::null()) {
            let _ = pg::errmsg_internal(c"%s".as_ptr(), cmsg.as_ptr());
            pg::errfinish(core::ptr::null(), 0, core::ptr::null());
        }
    }
}

/// Raises a PostgreSQL ERROR with SQLSTATE, message, optional detail, and optional hint.
#[cfg(feature = "host-pg")]
pub fn pg_ereport_full(sqlstate: sift_host::SqlState, msg: &str, detail: Option<&str>, hint: Option<&str>) {
    use sift_pg_sys::pg;
    let cmsg = crate::cstr::cstring_lossy(msg);
    let cdetail = detail.map(crate::cstr::cstring_lossy);
    let chint = hint.map(crate::cstr::cstring_lossy);
    unsafe {
        if pg::errstart(pg::ERROR, core::ptr::null()) {
            let _ = pg::errcode(sqlstate.0 as core::ffi::c_int);
            let _ = pg::errmsg_internal(c"%s".as_ptr(), cmsg.as_ptr());
            if let Some(d) = &cdetail {
                let _ = pg::errdetail(c"%s".as_ptr(), d.as_ptr());
            }
            if let Some(h) = &chint {
                let _ = pg::errhint(c"%s".as_ptr(), h.as_ptr());
            }
            pg::errfinish(core::ptr::null(), 0, core::ptr::null());
        }
    }
}

/// Cross-version `sift_tupdesc_finalize` (`TupleDescFinalize` on PG 19+, no-op on PG 17/18).
///
/// # Safety
/// `desc` must be a valid `TupleDesc`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn tupdesc_finalize(desc: sift_pg_sys::pg::TupleDesc) {
    #[cfg(feature = "pg19")]
    unsafe {
        sift_pg_sys::pg::TupleDescFinalize(desc);
    }
    #[cfg(not(feature = "pg19"))]
    {
        let _ = desc;
    }
}
