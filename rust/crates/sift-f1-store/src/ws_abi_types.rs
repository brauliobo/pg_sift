//! Pure-Rust C-ABI value structs for Format 1 workspace lanes and zones (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSrcRollupNeedMeasC {
    pub leaf: c_int,
    pub sums: bool,
    pub minmax: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftAggGranCountsC {
    pub read: u64,
    pub pruned_zone: u64,
    pub pruned_skip: u64,
    pub pruned_search: u64,
    pub bridge_rows: u64,
    pub rows: u64,
    pub vetted: u64,
    pub log_vetted: u64,
    pub reread: u64,
    pub point_rows: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1TypeTestC {
    pub leaf: c_int,
    pub types: u32,
    pub key: bool,
    pub rootless: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStoreAttC {
    pub attno: i16,
    pub typid: u32,
    pub typmod: i32,
    pub vec_type: c_int,
    pub scale: i16,
    pub prec: u8,
    pub is_jsonb: bool,
    pub is_wide: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStoreStatsC {
    pub live_rows: f64,
    pub stored_bytes: u64,
    pub allvis_frac: f64,
    pub row_frac: f64,
    pub pad_32: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStarRangeC {
    pub lo: i64,
    pub hi: i64,
}
