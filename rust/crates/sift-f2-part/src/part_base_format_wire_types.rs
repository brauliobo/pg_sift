//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

pub const SIFT_PART_DESC_UNIQUE_FILTER: u32 = 0x4000;

pub const SIFT_WIDE_DEFAULT_GRANULE_BYTES: u32 = 10 << 20;

pub const SIFT_WIDE_MEM_SPOOL_BYTES: usize = 16 << 20;

pub const SEC_PREAGG_CONTRIB: u16 = 0x0220;

/// C-ABI mirror of `SiftPartWriteOut` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPartWriteOut {
    pub total_extents: u32,
    pub extlist_pages: u32,
    pub data_pages: u64,
}

/// C-ABI mirror of `SiftWideAdaptiveMark` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CWideAdaptiveMark {
    pub row_start: u64,
    pub cum_bytes: u64,
    pub first_granule: u32,
    pub ngranules: u32,
}

const _: () = assert!(core::mem::size_of::<CPartWriteOut>() == 16);

const _: () = assert!(core::mem::size_of::<CWideAdaptiveMark>() == 24);

pub const SIZEOF_SIFT_PART: usize = 264;
