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
pub unsafe fn callback_result<T: Copy + Default>(result: Result<T, SiftError>) -> T {
    result.unwrap_or_else(|error| {
        #[cfg(feature = "host-pg")]
        unsafe {
            super::frame::global::result(|| Err(error))
        }
        #[cfg(not(feature = "host-pg"))]
        crate::kept::keep(error);
        T::default()
    })
}
