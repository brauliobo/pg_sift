//! C-ABI data shared by aggregate execution and `sift-ffi` (sys crt dispatch).

use core::ffi::c_void;

pub type CXactCb = Option<unsafe extern "C" fn(i32, *mut c_void)>;
