//! Pure-Rust data records and constants extracted from `sift-pg-bm25` (`#![forbid(unsafe_code)]`).

use crate::{SIFT_BLKS_PER_SB, SIFT_PAGEMASK_WORDS};
use core::cmp::Ordering;
use core::ffi::c_int;

pub const SIFT_ATTR_TABLE: usize = 16384;

pub const RANK_SEED: usize = 32;

pub const SIFT_RM_BATCH_BMW: c_int = 0;

pub const SIFT_RM_MAXSCORE_SB: c_int = 1;

pub const SIFT_RM_CONJUNCTIVE: c_int = 2;

/// A hit that the participants of a parallel search hand each other.
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftParHit {
    pub key: u64,
    pub root: u64,
    pub score: f32,
}

impl CSiftParHit {
    /// The order of the result: the better score first, then the earlier row.
    pub fn rank_cmp(&self, other: &Self) -> Ordering {
        other.score.partial_cmp(&self.score).unwrap_or(Ordering::Equal).then_with(|| self.key.cmp(&other.key))
    }
}

/// A superblock of a segment and the most any document of it can score.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUnit {
    pub seg: c_int,
    pub gid: u32,
    pub maxub: f32,
    pub nblk: c_int,
    pub ub: [f32; SIFT_BLKS_PER_SB],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftFilterSB {
    pub sb: u32,
    pub row: u32,
    pub pages: [u64; SIFT_PAGEMASK_WORDS],
    pub lossy: [u64; SIFT_PAGEMASK_WORDS],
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
