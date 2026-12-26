//! [`sift_pg_base::guard`], with the safe-signature `write_err_buf` that manifest code calls.

#[cfg(feature = "host-pg")]
use sift_abi::SiftErrBuf;
#[cfg(feature = "host-pg")]
use sift_host::SiftError;

pub use sift_pg_base::guard::*;

/// Writes `e` into `err_out` (if non-null) and returns its `SiftStatus`.
#[cfg(feature = "host-pg")]
pub(crate) fn write_err_buf(err_out: *mut SiftErrBuf, e: &SiftError) -> SiftStatus {
    // SAFETY: callers pass null or the writable `SiftErrBuf` their C caller handed in.
    unsafe { sift_pg_base::guard::write_error(err_out, e) }
}
