#[cfg(feature = "host-pg")]
use sift_abi::SiftErrBuf;
#[cfg(feature = "host-pg")]
use sift_host::SiftError;
pub use sift_pg_base::guard::*;
#[cfg(feature = "host-pg")]
pub(crate) fn write_err_buf(err_out: *mut SiftErrBuf, e: &SiftError) -> SiftStatus {
    unsafe { sift_pg_base::guard::write_error(err_out, e) }
}
