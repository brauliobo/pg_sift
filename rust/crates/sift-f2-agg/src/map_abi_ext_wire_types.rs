//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-agg` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapCellCountsHdr {
    pub _pad0: [u8; 6],
    pub ncubes: u16,
    pub ngranules: u32,
    pub _pad1: [u8; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMapPreaggCubeStats {
    pub bytes: u64,
    pub est_cells: f64,
    pub cell_size: u32,
    pub ndims: u8,
    pub _pad0: [u8; 3],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapAggPgIn {
    pub typid: u32,
    pub scale: c_int,
}
