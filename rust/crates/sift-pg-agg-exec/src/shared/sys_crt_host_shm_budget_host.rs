//! C-ABI data shared by aggregate execution and `sift-ffi` (sys crt host shm budget host).

use core::ffi::c_int;

pub type PgOnExitCb = unsafe extern "C" fn(c_int, usize);
