//! Pure-Rust data records and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_F2_GATE_BITMAP_VIEW: c_int = 32;

pub const SIFT_COLTAG_WIDE_RAW: u8 = 253;

#[derive(Debug)]
pub struct GranuleHdrPrefix {
    pub _pad: [u8; 4],
    pub nrows: u16,
    pub nchunks: u16,
}
