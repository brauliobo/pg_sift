//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const OFF_REC_SRC_GEN: usize = 0;

pub const OFF_REC_DERIVED_GEN: usize = 8;

pub const OFF_REC_PART: usize = 32;

pub const OFF_SPART_PART_ID: usize = 312;

pub const OFF_SPART_PATCHED: usize = 316;

pub const OFF_PP_HAS_OLD: usize = 322;

pub const OFF_PP_NGRANULES: usize = 328;

pub const OFF_PP_DIRTY_BITS: usize = 352;

pub const OFF_LIN_NSOURCES: usize = 12;

pub const OFF_LIN_NGRANULES: usize = 16;

pub const OFF_LIN_SOURCES: usize = 56;

pub const OFF_LIN_GRANS: usize = 64;

pub const OFF_LIN_GRAN_ATT_BLOOM: usize = 88;

pub const SIZEOF_LIN_VIEW: usize = 120;

pub const OFF_LSRC_SRC_GEN: usize = 0;

pub const OFF_LSRC_DV_GEN: usize = 8;

pub const OFF_LSRC_NDEAD: usize = 24;

pub const SIZEOF_LSRC: usize = 40;

pub const OFF_LGRAN_SRC_IDX: usize = 0;

pub const OFF_LGRAN_SRC_GRANULE: usize = 4;

pub const OFF_LGRAN_FLAGS: usize = 8;

pub const SIZEOF_LGRAN: usize = 16;

pub const OFF_RITER_RECORD: usize = 24;

pub const OFF_RITER_RANGE: usize = 408;

pub const SIZEOF_RITER: usize = 440;

/// C-ABI mirror of `SiftPreaggDirtyRange` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggDirtyRange {
    pub part_idx: c_int,
    pub first: u32,
    pub end: u32,
    pub prior_idx: c_int,
}
