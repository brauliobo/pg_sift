//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

use core::mem::{size_of, offset_of};

/// C-ABI mirror of `SiftPreaggStreamCaps` (`src/col/f2/journal.h`, 80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPreaggStreamCaps {
    pub summary_flags: u32,
    pub meas_flags: [u32; 16],
    pub bins_flags: u32,
    pub distinct_flags: u32,
    pub sketch_flags: u32,
}

const _: () = assert!(size_of::<CPreaggStreamCaps>() == 80);

/// C-ABI mirror of `SiftGranuleStateSec` (`src/col/f2/journal.h`, 16-byte header + flexible array).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleStateSec {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub count: u32,
    pub pad: u32,
}

const _: () = assert!(size_of::<CGranuleStateSec>() == 16);

/// C-ABI mirror of `SiftColDeltaGranMap` (`src/col/granule/filter.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColDeltaGranMap {
    pub _head: [u8; 8],
    pub attnum_bloom: u64,
    pub delta_cut: u64,
    pub _tail: [u8; 16],
}

const _: () = assert!(size_of::<CColDeltaGranMap>() == 40);

const _: () = assert!(offset_of!(CColDeltaGranMap, attnum_bloom) == 8);

const _: () = assert!(offset_of!(CColDeltaGranMap, delta_cut) == 16);
