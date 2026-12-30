//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartDescHead {
    pub part_gen: u64,
    pub level: u8,
    pub ext_flags: u8,
    pub _pad: [u8; 46],
    pub nrows: u64,
}

/// C-ABI mirror of `SiftF2PullMask` (`src/col/f2/part/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PullMask {
    pub leaf: c_int,
}

/// C-ABI mirror of `SiftStoreTimeWindow` (`src/col/f2/scan/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftStoreTimeWindow {
    pub r#use: bool,
    pub lo: i64,
    pub hi: i64,
}
