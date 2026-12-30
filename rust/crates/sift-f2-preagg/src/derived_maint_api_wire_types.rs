//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTailCoarse {
    pub reusable: u64,
    pub quarantine: u64,
    pub meta_free: u64,
    pub struct_pending: u64,
    pub beyond_hw: u64,
    pub total: u64,
}

const _: () = assert!(size_of::<CTailCoarse>() == 48);
