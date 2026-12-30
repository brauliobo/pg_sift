//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftInterval16` (`src/agg/vec.h`, 16-byte aligned).
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftInterval16 {
    pub time: i64,
    pub day: i32,
    pub month: i32,
}

/// C-ABI mirror of `SiftDateBinShape` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftDateBinShape {
    pub stride_const: bool,
    pub stride_null: bool,
    pub origin_const: bool,
    pub origin_null: bool,
    pub source_ok: bool,
    pub stride: SiftInterval16,
    pub origin: i64,
}

/// C-ABI mirror of `SiftDateBin` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftDateBin {
    pub stride_us: i64,
    pub origin: i64,
    pub date_source: bool,
    pub out_date: bool,
    pub stride_status: c_int,
}
