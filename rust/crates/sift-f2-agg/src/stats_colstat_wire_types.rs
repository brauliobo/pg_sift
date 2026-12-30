//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-agg` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[derive(Copy, Clone, Debug, Default)]
pub struct CColstatSpecInfo {
    pub plain: bool,
    pub naggs: c_int,
    pub count_only: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CColstatAggInfo {
    pub kind: u32,
    pub fclause: u32,
    pub nxcols: c_int,
    pub derive: c_int,
    pub jleaf: c_int,
    pub scale: c_int,
    pub typid: u32,
    pub attno: i16,
    pub agg_class: u32,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct ColstatPartInfo {
    pub part_gen: u64,
    pub nrows: u64,
    pub header_blk: u32,
    pub tid_min: u64,
    pub tid_max: u64,
}
