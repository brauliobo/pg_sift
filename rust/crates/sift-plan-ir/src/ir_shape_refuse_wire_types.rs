//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftJoinShape`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftJoinShape {
    pub join_type: c_int,
    pub nequi: c_int,
    pub nother: c_int,
    pub nunhashable: c_int,
    pub build_rows: f64,
    pub build_width: f64,
    pub hash_mem_bytes: u64,
}

/// C-ABI mirror of `SiftAsofSpec` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftAsofSpec {
    pub dir: c_int,
    pub strict: bool,
}

/// C-ABI mirror of `SiftWinShapeFunc`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftWinShapeFunc {
    pub kind: c_int,
    pub arg_type: c_int,
    pub has_filter: bool,
    pub known: bool,
}
