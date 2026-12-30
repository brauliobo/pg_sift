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

/// One summarized granule range of a source part, as participants of a parallel build share it.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct PreaggRange {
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

const _: () = assert!(size_of::<PreaggRange>() == 48);
