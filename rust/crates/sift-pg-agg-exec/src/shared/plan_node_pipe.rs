//! C-ABI data shared by aggregate execution and `sift-ffi` (plan node pipe).

use core::ffi::c_void;

/// Argument/result block for `sift_agg_pipe_pg_host` (`SIFT_HOST_TRY`).
#[repr(C)]
#[derive(Default, Copy, Clone, Debug)]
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
