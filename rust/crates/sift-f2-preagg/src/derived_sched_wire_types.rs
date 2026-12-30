//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScheduleRunPlanC {
    pub workers: c_int,
    pub derived_state: u8,
    pub scheduled: bool,
    pub use_sort: bool,
    pub pad: u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftIdleTailCandC {
    pub part_gen: u64,
    pub hi_block: u32,
    pub is_immovable: bool,
    pub is_live_part: bool,
    pub pad: [u8; 2],
}
