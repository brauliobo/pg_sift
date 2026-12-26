//! C-ABI data shared by aggregate execution and `sift-ffi` (plan node pipe).

use core::ffi::c_void;
use core::ptr;

/// Argument/result block for `sift_agg_pipe_pg_host` (`SIFT_HOST_TRY`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPipePgArgs {
    pub pipe: *mut c_void,
    pub ptr_a: *mut c_void,
    pub ptr_b: *mut c_void,
    pub ptr_c: *mut c_void,
    pub i32_a: i32,
    pub i32_b: i32,
    pub u32_a: u32,
    pub flag_a: bool,
}

impl Default for CPipePgArgs {
    fn default() -> Self {
        Self {
            pipe: ptr::null_mut(),
            ptr_a: ptr::null_mut(),
            ptr_b: ptr::null_mut(),
            ptr_c: ptr::null_mut(),
            i32_a: 0,
            i32_b: 0,
            u32_a: 0,
            flag_a: false,
        }
    }
}
