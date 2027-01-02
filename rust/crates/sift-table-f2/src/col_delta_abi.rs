//! Pure-Rust C-ABI value structs for Format 2 column-delta coverage and watch
//! state (`#![forbid(unsafe_code)]`).

use core::mem::{offset_of, size_of};

/// C-ABI `SiftCdCoverage` matching `src/table/f2/col_delta/ffi.h` (24 bytes).
pub use crate::col_delta::dir_cov::CdCoverage as CSiftCdCoverage;
const _: () = assert!(size_of::<CSiftCdCoverage>() == 24);
const _: () = assert!(offset_of!(CSiftCdCoverage, part_gen) == 0);
const _: () = assert!(offset_of!(CSiftCdCoverage, word_no) == 8);
const _: () = assert!(offset_of!(CSiftCdCoverage, page_ordinal) == 12);
const _: () = assert!(offset_of!(CSiftCdCoverage, flags) == 14);
const _: () = assert!(offset_of!(CSiftCdCoverage, granules) == 16);

/// C-ABI `SiftColDeltaHeadSeen` matching `src/table/f2/col_delta/ffi.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftColDeltaHeadSeen {
    pub generation: u64,
    pub used: u32,
    pub sum: u32,
    pub chain_pages: u16,
    pub _pad: u16,
    pub prev_blk: u32,
}
const _: () = assert!(size_of::<CSiftColDeltaHeadSeen>() == 24);
const _: () = assert!(offset_of!(CSiftColDeltaHeadSeen, chain_pages) == 16);
const _: () = assert!(offset_of!(CSiftColDeltaHeadSeen, prev_blk) == 20);

/// C-ABI `SiftColDeltaWatch` matching `src/table/f2/col_delta/ffi.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftColDeltaWatch {
    pub manifest_blk: u32,
    pub _pad: u32,
    pub manifest_gen: u64,
    pub tail_blk: u32,
    pub delta_head_blkno: u32,
    pub npages: i32,
    pub blk: u32,
    pub head: CSiftColDeltaHeadSeen,
}
const _: () = assert!(size_of::<CSiftColDeltaWatch>() == 56);
const _: () = assert!(offset_of!(CSiftColDeltaWatch, manifest_gen) == 8);
const _: () = assert!(offset_of!(CSiftColDeltaWatch, npages) == 24);
const _: () = assert!(offset_of!(CSiftColDeltaWatch, head) == 32);

/// C-ABI layout matching `SiftParCdViewHdr` (`src/table/f2/col_delta/ffi.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftParCdViewHdr {
    pub magic: u32,
    pub nentries: u32,
    pub ncov: u32,
    pub flags: u32,
}
const _: () = assert!(size_of::<CSiftParCdViewHdr>() == 16);
