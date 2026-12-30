//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftDateBin` in `src/agg/engine.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDateBin {
    pub stride_us: i64,
    pub origin: i64,
    pub date_source: bool,
    pub out_date: bool,
    pub stride_status: u32,
}

/// C-ABI mirror of `SiftU256` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftU256 {
    pub w: [u64; 4],
}

/// C-ABI mirror of `SiftWinVarF64` (`src/agg/engine.h`, size 24, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVarF64 {
    pub n: u64,
    pub sx: f64,
    pub sxx: f64,
}
