//! Pure-Rust data records and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_CGORD_L_WHOLE: c_int = 0;

pub const SIFT_CGORD_L_COMPACT: c_int = 1;

pub const SIFT_CGORD_L_AUTO: c_int = 2;

pub const SIFT_CGORD_OL_AUTO: u8 = 0;

pub const SIFT_CGORD_OL_WHOLE: u8 = 1;

pub const SIFT_CGORD_OL_COMPACT: u8 = 2;

pub const SIFT_CGORD_PAY_PROBES: usize = 16;

pub const SIFT_CGORD_PAY_UNIT_BLOCKS: f64 = 1.0;

pub const SIFT_CGORD_PAY_UNIT_BITS: f64 = 0.7;

pub const SIFT_CGORD_PAY_BLOCK: f64 = 65536.0;

/// C-ABI mirror of `SiftCGOrdPay` in `src/col/f1/gorder/gorder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCGOrdPayC {
    pub units: f64,
    pub blocks: f64,
    pub saved: f64,
    pub bytes: f64,
    pub complete: bool,
}
