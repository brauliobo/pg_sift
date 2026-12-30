//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

pub const F2T_PREAGG_MAX_CUBES: usize = 16;

pub const F2T_PREAGG_MAX_SKETCHES: usize = 16;

pub const F2T_PREAGG_V2_MAX_DIMS: usize = 4;

pub const F2T_PREAGG_V2_MAX_MEAS: usize = 8;

pub const F2T_PREAGG_V2_MAX_DIST: usize = 4;

pub const F2T_PAG_HAS_DIM_NULLS: u32 = 1 << 4;

pub const F2T_PAG_DIST_PACKED_MAX: usize = 1024;

pub const F2T_PAG_DIST_LIST_MAX: usize = 64;

pub const F2T_PDIST_EMPTY: u8 = 0;

pub const F2T_PDIST_OVERFLOW: u8 = 4;

pub const F2T_PDIST_I64_DELTA: u8 = 5;

pub const F2T_PDIST_MODE_MASK: u8 = 0x0F;

pub const F2T_PAG_NBINS: usize = 3;

pub const F2T_PCUBE_PER_FACT: u8 = 1 << 2;

pub const F2T_PCUBE_ELEM_ENUM: u8 = 1 << 4;

pub const F2T_BLCKSZ: u64 = 8192;

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct CPreaggGroupHdrV2 {
    pub row_count: u64,
    pub dim_null_mask: u8,
    pub flags: u8,
    pub pad: u16,
    pub pad2: u32,
    pub keys: [i64; F2T_PREAGG_V2_MAX_DIMS],
}
