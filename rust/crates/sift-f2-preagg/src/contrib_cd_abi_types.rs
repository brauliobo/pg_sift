//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;
use core::mem::size_of;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftContribBucketC {
    pub start: c_int,
    pub len: c_int,
    pub prev_idx: c_int,
}

/// C-ABI mirror of `SiftPreaggCdDigest` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggCdDigestC {
    pub delta_cut: u64,
    pub h0: u64,
    pub h1: u64,
}

const _: () = assert!(size_of::<SiftPreaggCdDigestC>() == 24);

/// C-ABI mirror of `SiftGranuleStateHeader` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftGranuleStateHeaderC {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub count: u32,
    pub col_count: u32,
}

const _: () = assert!(size_of::<SiftGranuleStateHeaderC>() == 16);

/// C-ABI mirror of `SiftGranuleState` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftGranuleStateC {
    pub slot: u32,
    pub flags: u32,
    pub dv_gen: u64,
    pub delta_cut: u64,
    pub hash_lo: u64,
    pub hash_hi: u64,
    pub ndead: u32,
    pub dv_slice: u32,
    pub col_off: u32,
    pub col_count: u32,
}

const _: () = assert!(size_of::<SiftGranuleStateC>() == 56);
