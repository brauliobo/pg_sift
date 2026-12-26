//! C-ABI data shared by the aggregate planner and `sift-ffi` (sys crt entry pg ops).

use core::ffi::c_char;
use core::ffi::c_int;
use core::ffi::c_void;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCorePgReq {
    pub p: [*mut c_void; 8],
    pub u64s: [u64; 4],
    pub i64s: [i64; 4],
    pub f64s: [f64; 2],
    pub u32s: [u32; 6],
    pub i32s: [i32; 6],
    pub b: [bool; 6],
}

impl Default for SiftCorePgReq {
    #[inline]
    fn default() -> Self {
        Self {
            p: [core::ptr::null_mut(); 8],
            u64s: [0; 4],
            i64s: [0; 4],
            f64s: [0.0; 2],
            u32s: [0; 6],
            i32s: [0; 6],
            b: [false; 6],
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PgConfigEnumEntry {
    pub name: *const c_char,
    pub val: c_int,
    pub hidden: bool,
}

unsafe impl Sync for PgConfigEnumEntry {}

pub const ERRCODE_OUT_OF_MEM: i32 = 8389;

pub const ERRCODE_FEATURE_NOT_SUPP: i32 = 1088;

pub const ERRCODE_SERIALIZATION_FAIL: i32 = 16777220;
