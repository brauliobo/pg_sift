//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftSipStats` in `src/agg/planning.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSipStats {
    pub granules_probed: u64,
    pub granules_pruned: u64,
    pub rows_in: u64,
    pub rows_out: u64,
}

/// C-ABI mirror of `SiftAdaptOp` in `src/core/runtime.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAdaptOp {
    pub op_idx: u16,
    pub col: i16,
    pub stage: u32,
    pub barrier_group: u8,
    pub disabled: bool,
    pub seen: bool,
    pub ewma_pass: f64,
    pub ewma_cpu_ns: f64,
    pub ewma_io_bytes: f64,
    pub rank: f64,
    pub rows_in: u64,
    pub rows_out: u64,
    pub early_exits: u64,
}
