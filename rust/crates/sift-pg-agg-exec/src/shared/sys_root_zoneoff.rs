//! C-ABI data shared by aggregate execution and `sift-ffi` (sys root zoneoff).

use core::ffi::c_int;
use core::ffi::c_void;
use sift_abi::HostMemCtx;

/// Piecewise-constant timezone offset cache (`src/core/zoneoff.h` `ZoneOff`).
#[repr(C)]
#[derive(Debug)]
pub struct ZoneOff {
    pub tz: *const c_void,
    pub cxt: *mut HostMemCtx,
    pub n: c_int,
    pub cap: c_int,
    pub from: *mut i64,
    pub off: *mut i64,
    pub lo: i64,
    pub hi: i64,
    pub reach: i64,
}
