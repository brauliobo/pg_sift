//! Pure-Rust C-ABI value structs for tournament top-N and window aggregates (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftColCardStats` (`src/agg/ext.h`, size 512).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftColCardStats {
    pub _head: [u8; 8],
    pub total_rows: u64,
    pub null_rows: u64,
    pub _mid: [u8; 8],
    pub unheld_rows: u64,
    pub _tail: [u8; 472],
}

/// C-ABI mirror of `SiftScopeMemberWeight` (`src/agg/star/ffi.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeMemberWeight {
    pub member: u64,
    pub count: u32,
    pub _pad: u32,
}

/// C-ABI mirror of `SiftTournKey` (`src/agg/two/ffi.h`, size 2).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTournKey {
    pub desc: bool,
    pub nulls_first: bool,
}

/// C-ABI mirror of `SiftTournStats` (`src/agg/two/ffi.h`, size 144).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTournStats {
    pub frontier_pushes: u64,
    pub frontier_pops: u64,
    pub frontier_comparisons: u64,
    pub frontier_tokens: u32,
    pub frontier_capacity: u32,
    pub frontier_bytes: usize,
    pub source_bytes: usize,
    pub source_live: usize,
    pub tie_bytes: usize,
    pub unsorted_granules: u64,
    pub key_rows: u64,
    pub simd_pruned_rows: u64,
    pub secondary_rows_decoded: u64,
    pub partitions_pruned: u64,
    pub parts_pruned: u64,
    pub granules_pruned: u64,
    pub granules_scanned: u64,
    pub strides_skipped: u64,
    pub early_terminated: bool,
    pub _pad: [u8; 7],
}

/// C-ABI mirror of `SiftAggSkipStats` (`src/agg/two/ffi.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggSkipStats {
    pub partitions: u64,
    pub parts: u64,
    pub granules: u64,
}

/// C-ABI mirror of `SiftAggPinCol` (`src/agg/par/ffi.h`, size 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggPinCol {
    pub leaf: c_int,
    pub plain_int: bool,
    pub _pad: [u8; 3],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinFrameSpec {
    pub range: bool,
    pub rows_frame: bool,
    pub _pad: [u8; 2],
    pub frame_start: i32,
    pub frame_end: i32,
}

/// C-ABI mirror of `SiftWinShapeFunc` (`src/agg/expr/pg.h`, size 12).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinShapeFunc {
    pub kind: u32,
    pub arg_type: u32,
    pub has_filter: bool,
    pub known: bool,
    pub _pad: [u8; 2],
}

/// C-ABI mirror of `SiftTextSlot` (`src/agg/gen/gen.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTextSlot {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
    pub pad: u64,
}

/// C-ABI mirror of `SiftParCfg` (`src/core/scan_types.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParCfg {
    pub mode: u32,
    pub nthreads: u32,
    pub items: u32,
    pub ring_slots: u32,
}
