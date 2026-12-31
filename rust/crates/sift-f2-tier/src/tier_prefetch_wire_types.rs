//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

/// C-ABI mirror of `SiftTierRawRange` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierRawRange {
    pub off: u64,
    pub len: u64,
}

const _: () = assert!(size_of::<CTierRawRange>() == 16);
