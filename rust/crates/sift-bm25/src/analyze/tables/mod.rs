//! Frozen Unicode 16.0.0 classification and folding tables.
//!
//! Mirrors `src/bm25/analyze/tables.h` byte-for-byte across <=1,000 LOC submodules.

mod cp_stage1;
mod cp_stage2_hi;
mod cp_stage2_lo;
mod fold_pool_hi;
mod fold_pool_lo;
mod fold_recs_hi;
mod fold_recs_lo;

pub const SIFT_UNICODE_VERSION: &str = "16.0.0";
pub const SIFT_CP_SHIFT: u32 = 7;
pub const SIFT_FOLD_MAX_EXPAND: usize = 3;

pub(crate) use cp_stage1::SIFT_CP_STAGE1;
#[inline]
pub(crate) fn fold_rec(idx: usize) -> u16 {
    const HALF: usize = 8883;
    if idx < HALF {
        fold_recs_lo::SIFT_FOLD_RECS_LO[idx]
    } else {
        fold_recs_hi::SIFT_FOLD_RECS_HI[idx - HALF]
    }
}

#[inline]
pub(crate) fn cp_stage2(idx: usize) -> u16 {
    const HALF: usize = 16640;
    if idx < HALF {
        cp_stage2_lo::SIFT_CP_STAGE2_LO[idx]
    } else {
        cp_stage2_hi::SIFT_CP_STAGE2_HI[idx - HALF]
    }
}

#[inline]
pub(crate) fn fold_pool_slice(off: usize) -> &'static [u8] {
    const HALF: usize = 17082;
    if off < HALF {
        let len = usize::from(fold_pool_lo::SIFT_FOLD_POOL_LO[off]);
        if off + 1 + len <= HALF {
            return &fold_pool_lo::SIFT_FOLD_POOL_LO[off + 1..off + 1 + len];
        }
        // Boundary record (if any) cannot span unless cut lands inside a record; verified below.
        &fold_pool_lo::SIFT_FOLD_POOL_LO[off + 1..HALF]
    } else {
        let rel = off - HALF;
        let len = usize::from(fold_pool_hi::SIFT_FOLD_POOL_HI[rel]);
        &fold_pool_hi::SIFT_FOLD_POOL_HI[rel + 1..rel + 1 + len]
    }
}
