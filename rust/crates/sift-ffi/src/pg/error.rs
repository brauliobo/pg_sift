//! Shared safe error-buffer, `SIFT_HOST_TRY`, and interrupt-check wrappers.

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_check_interrupts, sift_host_interrupt_pending};

/// Converts a non-Ok `(SiftStatus, SiftErrBuf)` from a C host callback into [`SiftError`].
#[inline]
pub(crate) fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    #[cfg(feature = "host-pg")]
    {
        crate::guard::err_from_buf(st, eb)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        SiftError::from_err_buf(st, eb)
    }
}

/// Runs a fallible `SIFT_HOST_TRY` C callback, returning `Ok(())` on `SiftStatus::Ok`
/// or translating the populated `SiftErrBuf` into [`SiftError`].
#[inline]
pub(crate) fn pg_try(f: impl FnOnce(*mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    #[cfg(feature = "host-pg")]
    {
        crate::guard::host_try(|eb| f(eb as *mut SiftErrBuf))
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let mut eb = SiftErrBuf::zeroed();
        let st = f(&mut eb);
        if st == SiftStatus::Ok {
            Ok(())
        } else {
            Err(err_from_buf(st, &eb))
        }
    }
}

/// Checks for pending host interrupts (query cancel / backend shutdown) via the
/// fast volatile flag and only enters `SIFT_HOST_TRY` on the cold path.
#[inline]
pub(crate) fn check_interrupts() -> Result<(), SiftError> {
    // SAFETY: `sift_host_interrupt_pending` performs a volatile load and never fails.
    if !unsafe { sift_host_interrupt_pending() } {
        return Ok(());
    }
    // SAFETY: `sift_host_check_interrupts` wraps `CHECK_FOR_INTERRUPTS()` in `SIFT_HOST_TRY`.
    pg_try(|eb| unsafe { sift_host_check_interrupts(eb) })
}
