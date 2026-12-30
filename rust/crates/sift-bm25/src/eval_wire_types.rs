//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-bm25` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPlanStats {
    pub ndocs: f64,
    pub avgdl: f64,
    pub nsegments: c_int,
    pub nwbuf: c_int,
    pub sb_scanned: i64,
    pub blocks_scored: i64,
    pub blocks_skipped: i64,
    pub candidates: i64,
    pub verified: i64,
    pub searches: i64,
    pub theta: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSharedHit {
    pub key: u64,
    pub score: f32,
    pub needs_heap: bool,
}
