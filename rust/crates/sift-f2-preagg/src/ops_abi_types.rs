//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

/// C-ABI mirror of `SiftCompactLineageGran` in `src/col/f2/f2.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCompactLineageGranC {
    pub src_idx: u32,
    pub src_granule: u32,
    pub flags: u32,
    pub reserved: u32,
}

const _: () = assert!(size_of::<SiftCompactLineageGranC>() == 16);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggRangeC {
    pub first: u32,
    pub ngranules: u32,
    pub granule_rows: u32,
    pub flags: u32,
    pub format_flags: u32,
    pub _pad0: u32,
    pub rows: u64,
    pub len: u64,
    pub buffer_offset: u64,
}

const _: () = assert!(size_of::<SiftPreaggRangeC>() == 48);

#[derive(Copy, Clone, Debug, Default)]
#[repr(C)]
pub struct SiftWriteRangesPlanC {
    pub whole_ngranules: u32,
    pub whole_flags: u32,
    pub complete: bool,
    pub part_partials: bool,
    pub should_merge: bool,
}
