//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-agg` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftAggTotalsCol` (`src/col/f2/part/ffi.h`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggTotalsCol {
    pub leaf: u16,
    pub kind: u8,
    pub flags: u8,
    pub scale: i32,
    pub sums_off: u64,
    pub nn: u64,
    pub sum_lo: u64,
    pub sum_hi: i64,
    pub min: i64,
    pub max: i64,
    pub sums_crc: u32,
    pub reserved: u32,
}

/// C-ABI mirror of `SiftGranSum` (`src/col/f2/part/ffi.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGranSum {
    pub lo: u64,
    pub hi: i64,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CTotalsAggInfo {
    pub kind: u32,
    pub fclause: u32,
    pub nxcols: c_int,
    pub derive: c_int,
    pub jleaf: c_int,
    pub attno: i16,
    pub typid: u32,
    pub scale: i32,
}
