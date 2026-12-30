//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_AGG_XPARTS: usize = 8;

/// C-ABI mirror of `SiftUnColumn` (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUnColumn {
    pub r#type: u32,
    pub month: bool,
    pub nan_refused: bool,
}

/// C-ABI mirror of `SiftUnArith` (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftUnArith {
    pub nin: c_int,
    pub r#in: [c_int; 5],
    pub f64: [bool; 5],
}

/// C-ABI mirror of `SiftTwoKeyPlan` (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTwoKeyPlan {
    pub kind: u8,
    pub idx: c_int,
    pub dim: c_int,
    pub pay: c_int,
    pub attno: i16,
}

/// C-ABI mirror of `SiftAggPathBound` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPathBound {
    pub stream: c_int,
    pub slot: c_int,
    pub value: f64,
}
