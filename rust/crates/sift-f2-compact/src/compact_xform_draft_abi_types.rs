//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftLineageFoldedRow` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineageFoldedRow {
    pub old_gen: u64,
    pub tid: u64,
    pub old_granule: u32,
    pub old_row: u16,
    pub flags: u16,
}

/// C-ABI mirror of `SiftLineagePartRef` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineagePartRef {
    pub part_gen: u64,
    pub ngranules: u32,
    pub pad: u32,
    pub nrows: u64,
    pub ndead: u64,
}

/// C-ABI mirror of `SiftLineageGranMap` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineageGranMap {
    pub old_gen: u64,
    pub old_granule: u32,
    pub ngranules: u32,
    pub new_gen: u64,
    pub new_granule: u32,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<CSiftLineageFoldedRow>() == 24);

const _: () = assert!(core::mem::size_of::<CSiftLineagePartRef>() == 32);

const _: () = assert!(core::mem::size_of::<CSiftLineageGranMap>() == 32);
