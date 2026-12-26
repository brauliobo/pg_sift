use super::*;
pub use sift_pg_col::host::types::{
    SiftCValsC, SiftCZoneC, SiftColBatchC, SiftColImageC, SiftColPredC,
};

/// C-ABI mirror of `SiftCStrSet` in `src/col/f1/ctest.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCStrSetC {
    pub n: c_int,
    pub v: *mut *const SiftColValueC,
}

/// C-ABI mirror of `SiftCTest` in `src/col/api/predicate.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCTestC {
    pub kind: u32,
    pub lo: i64,
    pub hi: i64,
    pub set: *const i64,
    pub nset: u32,
    pub chain: bool,
    pub chain_c: u64,
    pub chain_flip: u64,
    pub chain_bmin: u64,
    pub chain_bmax: u64,
    pub lut: *const u64,
    pub lutbits: u32,
    pub fold: [u64; 4],
    pub fold_valid: bool,
    pub pred: *const SiftColPredC,
    pub strset: *const SiftCStrSetC,
}

/// C-ABI mirror of `OrderCtx` in `src/col/f1/order/bound.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct OrderCtxC {
    pub schema: *const SiftColSchema,
    pub leaf: *const c_int,
    pub nleaf: c_int,
}

/// Row reference compatible with `SiftColRowRef` prefix (`b`, `r`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct RowRefC {
    pub b: *const SiftColBatchC,
    pub r: u32,
    pub chunk: u32,
}
