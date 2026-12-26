//! C-ABI data shared by aggregate execution and `sift-ffi` (plan node).

use core::ffi::c_void;
use core::ptr;

/// C-ABI argument block matching `CoreAArgs` in `src/host_pg/agg_exec_pg_core_a.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CoreAArgs {
    pub p: [*mut c_void; 8],
    pub u: [u64; 6],
    pub i: [i64; 4],
    pub w: [u32; 6],
    pub s: [i32; 4],
    pub f: [f64; 4],
    pub b: [bool; 6],
}

impl Default for CoreAArgs {
    #[inline]
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 8],
            u: [0; 6],
            i: [0; 4],
            w: [0; 6],
            s: [0; 4],
            f: [0.0; 4],
            b: [false; 6],
        }
    }
}
