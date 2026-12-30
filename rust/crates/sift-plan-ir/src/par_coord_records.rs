//! Pure-Rust data records and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_PAR_LOCAL_BYTES: u64 = 32 << 20;

pub const SIFT_PAR_POOL_BIG_GROUPS: f64 = 400_000.0;

pub const SIFT_PAR_POOL_BIG: f64 = 1.5;

pub const SIFT_PAR_POOL_SAFETY: f64 = 1.25;

pub const SIFT_PAR_DIST_FLAT_SHARE: f64 = 0.3;

#[derive(Debug)]
pub struct SiftRsParChunkBudgetArgs {
    pub rows: f64,
    pub groups_est: f64,
    pub nparticipants: c_int,
    pub radix_nparts: u32,
    pub naggs: c_int,
    pub nkeys: c_int,
    pub ndist: u32,
    pub lean_dist: bool,
    pub rec_hdr_size: usize,
    pub dist_rec_size: usize,
    pub agg_acc_size: usize,
    pub hash_mem_limit: u64,
}
