//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

/// C-ABI mirror of `SiftPreaggCellCountsHdr` in `src/col/f2/preagg/ffi.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggCellCountsHdr {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub ngranules: u32,
    pub flags: u32,
}

const _: () = assert!(size_of::<SiftPreaggCellCountsHdr>() == 16);

/// C-ABI mirror of `SiftPreaggGranCount` in `src/col/f2/preagg/ffi.h` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggGranCount {
    pub ncells: u32,
    pub min_block_cells: u16,
    pub prunable_dim_mask: u16,
}

const _: () = assert!(size_of::<SiftPreaggGranCount>() == 8);

/// C-ABI mirror of `SiftPreaggFamilyMetaHdr` in `src/col/f2/preagg/ffi.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggFamilyMetaHdr {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub grain: u8,
    pub pad0: u8,
    pub ncond_preds: u16,
    pub flags: u32,
    pub predicate_hash: u64,
    pub total_stream_bytes: u64,
}

const _: () = assert!(size_of::<SiftPreaggFamilyMetaHdr>() == 32);

/// C-ABI mirror of `SiftPreaggCubeMeta` in `src/col/f2/preagg/ffi.h` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggCubeMeta {
    pub cube_idx: u8,
    pub ndims: u8,
    pub nmeasures: u8,
    pub ndistinct: u8,
    pub nsketches: u8,
    pub cube_flags: u8,
    pub cal_transforms: u16,
    pub dict_domains: u16,
    pub ncond_streams: u16,
    pub state_caps: u32,
    pub dims_hash: u64,
    pub predicate_hash: u64,
    pub cell_count: u64,
    pub stream_bytes: u64,
    pub block_count: u32,
    pub avg_cells_per_gran: u32,
    pub elem_count: u64,
    pub member_row_count: u64,
}

const _: () = assert!(size_of::<SiftPreaggCubeMeta>() == 72);

/// C-ABI mirror of `SiftPreaggRouteInput` in `src/col/f2/preagg/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggRouteInput {
    pub selectivity: f64,
    pub groups: f64,
    pub uncovered_rows: f64,
    pub granule_grain: bool,
    pub has_scope: bool,
    pub has_lookup: bool,
    pub uncovered_preds: i32,
}
