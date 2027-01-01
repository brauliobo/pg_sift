//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftPendDelRec` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CPendDelRec {
    pub tid: u64,
    pub xmax: u32,
    pub cmax: u32,
}

pub const SIFT_F2_MAX_RANGES: usize = 16;

pub const SIFT_PD_CHAIN_ALL: c_int = 0;

/// C-ABI mirror of `SiftMarkRange` (`src/col/f2/key/plan.h`, 83 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMarkRange {
    pub lo: [u8; 40],
    pub hi: [u8; 40],
    pub has_lo: bool,
    pub has_hi: bool,
    pub hi_exact: bool,
}
