//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SPO_IS_NOT_NULL: u8 = 8;

pub const SRV_TAKE: u32 = 0;

pub const SRV_SKIP: u32 = 1;

pub const SRV_END: u32 = 2;

pub const SPS_BASE: u8 = 0;

pub const SPW_COUNT: usize = 6;

/// C-ABI mirror of `SiftAggProjPred` (`src/col/f2/agg/proj/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggProjPred {
    pub leaf: i16,
    pub op: u8,
    pub nvals: c_int,
    pub sel: f64,
}

/// C-ABI mirror of `SiftAggProjCost` (`src/col/f2/agg/proj/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggProjCost {
    pub seq_page: f64,
    pub random_page: f64,
    pub cpu_tuple: f64,
    pub cpu_operator: f64,
    pub cpu_index_tuple: f64,
}

/// C-ABI mirror of `SiftProjLink` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjLink {
    pub src_gen: u64,
    pub proj_gen: u64,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftProjPartServe` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjPartServe {
    pub serve: u8,
    pub why: u8,
    pub proj_gen: u64,
}

/// C-ABI mirror of `SiftAggProjChoice` (`src/col/f2/agg/proj/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggProjChoice {
    pub cand: c_int,
    pub cost: f64,
    pub base_cost: f64,
    pub served: c_int,
    pub fallback: [c_int; SPW_COUNT],
}

/// C-ABI mirror of `SiftAggSortUse` (`src/col/f2/agg/proj/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggSortUse {
    pub prefix: c_int,
    pub prefix_sel: f64,
    pub order: bool,
    pub backward: bool,
    pub in_merge: bool,
    pub in_key_idx: c_int,
}

/// C-ABI mirror of `SiftKeyCol` (`src/col/f2/key/marks.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftKeyCol {
    pub kind: u8,
    pub flags: u8,
}
