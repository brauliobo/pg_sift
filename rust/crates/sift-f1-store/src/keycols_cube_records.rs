//! Pure-Rust data records and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const CUBE_STRETCHES: usize = 8;

pub const CUBE_STRETCH_BLOCKS: u32 = 256;

pub const ARR_AUTO_ROWS: f64 = 10_000.0;

pub const ARR_AUTO_GROWTH_PCT: f64 = 25.0;

pub const ARR_DISTINCT_PCT: u64 = 50;

pub const ARR_MAX_CANDS: usize = 16;

pub const ARR_INT_BYTES: f64 = 0.1;

pub const ARR_TEXT_BYTES: f64 = 1.0;

pub const ARR_IMAGE_ROW_INSTR: f64 = 150.0;

pub const ARR_ELEM_ROW_INSTR: f64 = 5.0;

pub const ROWS_AGREE_PCT: u32 = 90;

pub const SIFT_COL_ARRLEN_AUTO: c_int = 0;

#[derive(Copy, Clone, Default, Debug)]
pub struct CubeCandC {
    pub leaf: c_int,
    pub hatt: i16,
    pub rank: c_int,
    pub fit: u32,
    pub groups: u64,
}

#[derive(Copy, Clone, Default, Debug)]
pub struct RowsPairC {
    pub ok: u32,
    pub cells: u64,
}
