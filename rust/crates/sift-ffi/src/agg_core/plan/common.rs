//! Shared portable C-ABI request types and helpers for `agg_core::plan`.

use core::ffi::c_void;

/// Shared C-ABI request/response envelope for consolidated `sift_rs_f6_*_op` dispatchers.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRsF6OpReq {
    pub u64: [u64; 4],
    pub i64: [i64; 2],
    pub f64: [f64; 8],
    pub p: [*const c_void; 12],
    pub pm: [*mut c_void; 6],
    pub out_u64: [u64; 2],
    pub out_f64: [f64; 4],
    pub u32: [u32; 8],
    pub i32: [i32; 8],
    pub out_i32: [i32; 4],
    pub out_u32: [u32; 2],
}
