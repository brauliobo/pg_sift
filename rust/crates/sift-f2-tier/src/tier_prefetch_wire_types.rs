//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

/// C-ABI mirror of `SiftRemoteRange` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRemoteRange {
    pub col: u32,
    pub granule: u32,
    pub off: u64,
    pub len: u32,
    pub crc32c: u32,
}

const _: () = assert!(size_of::<CRemoteRange>() == 24);

/// C-ABI mirror of `SiftTierRawRange` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierRawRange {
    pub off: u64,
    pub len: u64,
}

const _: () = assert!(size_of::<CTierRawRange>() == 16);
