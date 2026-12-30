//! Pure-Rust data records and constants extracted from `sift-pg-bm25` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_ATTR_TABLE: usize = 16384;

pub const RANK_SEED: usize = 32;

pub const SIFT_RM_BATCH_BMW: c_int = 0;

pub const SIFT_RM_MAXSCORE_SB: c_int = 1;

pub const SIFT_RM_CONJUNCTIVE: c_int = 2;

/// C-ABI mirror of `SiftParHit` in `src/bm25/parallel.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftParHit {
    pub key: u64,
    pub root: u64,
    pub score: f32,
}

#[derive(Debug)]
pub struct LeafBoundCur {
    pub leaf: usize,
    pub lmax: f32,
    pub first_term: usize,
    pub nterms: usize,
    pub tpos: Vec<c_int>,
    pub cur_gid: u32,
}
