//! Format 2 pre-aggregation, cubes and scope execution.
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
use sift_pg_base::{abi, c_host, ffi_catch_or, ffi_guard, guard, pg, try_status};
#[cfg(feature = "host-pg")]
use sift_pg_core::{kll, kll_wire};

#[cfg(feature = "host-pg")]
mod pg_args;

#[cfg(feature = "host-pg")]
unsafe fn pg_result(
    rel: *mut core::ffi::c_void,
    f: impl FnOnce() -> Result<(), sift_host::SiftError>,
) {
    // SAFETY: the PG frame remains installed until the guard has dropped all Rust locals.
    unsafe { pg::frame::pg_rs_call(rel, |err| guard::run_ffi(err, f)) }
}

#[cfg(feature = "host-pg")]
unsafe fn pg_status(
    rel: *mut core::ffi::c_void,
    f: impl FnOnce(*mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus,
) {
    // SAFETY: the callback writes directly to the frame's error buffer. Only a panic needs translation.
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
fn nullable_mut<T>(values: &mut [T]) -> *mut T {
    if values.is_empty() {
        core::ptr::null_mut()
    } else {
        values.as_mut_ptr()
    }
}

#[cfg(feature = "host-pg")]
#[inline]
fn check_status(status: sift_abi::SiftStatus) -> Result<(), sift_abi::SiftStatus> {
    if status.is_ok() { Ok(()) } else { Err(status) }
}
