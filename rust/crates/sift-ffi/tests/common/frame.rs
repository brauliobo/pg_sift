use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};

#[unsafe(no_mangle)]
extern "C" fn sift_ffi_frame_push(_frame: *mut c_void, _rel: *mut c_void) -> bool {
    false
}

#[unsafe(no_mangle)]
extern "C" fn sift_ffi_frame_pop(_frame: *mut c_void) {}

#[unsafe(no_mangle)]
extern "C" fn sift_ffi_frame_run(_frame: *mut c_void, body: extern "C" fn(*mut c_void), arg: *mut c_void) {
    body(arg);
}

#[unsafe(no_mangle)]
extern "C" fn sift_pg_raise_status(_frame: *mut c_void, status: SiftStatus, _err: *const SiftErrBuf) -> ! {
    panic!("the server would raise {status:?}")
}
