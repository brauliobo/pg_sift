use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};

/// The `PG_TRY` frame of the server: without one, a thunk cannot raise.
#[unsafe(no_mangle)]
unsafe extern "C" fn sift_pg_try_call(
    thunk: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: the caller passes a thunk with its own argument.
    unsafe { thunk(arg) };
    SiftStatus::Ok
}
