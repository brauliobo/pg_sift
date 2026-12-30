//! Pure-Rust C-ABI value structs for Sift shared catalog and maintenance options (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftChunkRef` (`src/col/granule/granule.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftChunkRef {
    pub off: u32,
    pub len: u32,
    pub enc: u16,
    pub flags: u16,
    pub nnonnull: u32,
}

/// C-ABI mirror of `SiftCatalog` (`src/core/runtime.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCatalog {
    pub am: u32,
    pub col_am: u32,
    pub proj_am: u32,
    pub preagg_am: u32,
    pub scope_am: u32,
    pub tbl_am: u32,
    pub match_op: u32,
    pub match_func: u32,
    pub match_idx_func: u32,
    pub score_func: u32,
    pub max_score_func: u32,
    pub json_build_object_func: u32,
}

/// C-ABI mirror of `SiftMaintOptions` (`src/core/maint/ffi.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftMaintOptions {
    pub vl_len: i32,
    pub enabled: bool,
    pub delay: c_int,
    pub wal_rate: c_int,
}

/// C-ABI mirror of `SiftColVerSum` (`src/col/f1/portable.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColVerSum {
    pub any: bool,
    pub frozen_rows: bool,
    pub _pad: [u8; 2],
    pub xmin_lo: u32,
    pub xmin_hi: u32,
    pub cmin_hi: u32,
}

/// C-ABI mirror of `SiftTimeStride` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTimeStride {
    pub time_min: i64,
    pub time_max: i64,
}
