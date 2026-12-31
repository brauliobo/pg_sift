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

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct CArgMeta {
    pub cmp_type: u32,
    pub val_type: u32,
    pub collation: u32,
    pub cmp_len: i16,
    pub val_len: i16,
    pub cmp_byval: bool,
    pub val_byval: bool,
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

#[derive(Debug, Copy, Clone, Default)]
pub struct ShmLayouts {
    pub lwlock_sz: usize,
    pub dhash_ctrl_sz: usize,
    pub dhash_shard_off: usize,
    pub dhash_shard_sz: usize,
}
