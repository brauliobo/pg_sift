//! Pure-Rust data records and constants extracted from `sift-pg-runtime` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct CSiftPlanWork {
    pub joins: u64,
    pub specs: u64,
    pub legs: u64,
    pub btrees: u64,
    pub lateral_copies: u64,
    pub plan_passes: u64,
}

#[derive(Debug)]
#[repr(C)]
pub struct CParCommonHead {
    pub heaprelid: u32,
    pub indexrelid: u32,
    pub isconcurrent: bool,
    pub _pad: [u8; 3],
    pub heaplock: c_int,
    pub indexlock: c_int,
    pub pace: [u8; 24],
}
