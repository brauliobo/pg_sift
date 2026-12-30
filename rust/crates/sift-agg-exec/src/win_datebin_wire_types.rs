//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

pub const SWX_ROW_NUMBER: u32 = 0;

pub const SWX_RANK: u32 = 1;

/// C-ABI mirror of `SiftNumAvg` (`src/agg/engine.h`, size 32, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftNumAvg {
    pub ok: bool,
    pub neg: bool,
    pub _pad0: [u8; 6],
    pub mag: [u64; 2],
    pub scale: i32,
    pub _pad1: u32,
}

/// C-ABI mirror of `SiftWinxStats` (`src/agg/engine.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinxStats {
    pub rows: u64,
    pub rows_in: u64,
    pub max_pending: u64,
    pub partitions: u64,
}
