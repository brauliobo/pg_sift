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

/// The tests raise no PostgreSQL error, so no caught error reaches the two functions below.
#[unsafe(no_mangle)]
extern "C" fn sift_host_pg_mcxt_delete(_cx: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    std::process::abort()
}

#[unsafe(no_mangle)]
extern "C" fn sift_rethrow(_caught: *const c_void) -> ! {
    std::process::abort()
}
