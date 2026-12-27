#![forbid(unsafe_code)]

//! Format 1 `live2` v2 liveness run, dead-posting table, and `BND2` dirty-block bounds.

use crate::live::SIFT_LIVE2_BOUNDS_MAX;

// ============================================================================
// Live v2 (`SiftLive2HeaderData` + dead-posting table + `BND2` sidecar)
// ============================================================================

/// Computes `BND2` capacity bounded by [`SIFT_LIVE2_BOUNDS_MAX`] (`live2_bounds_cap`).
#[inline]
pub const fn live2_bounds_cap(nsb: u32, nslots: u32) -> u32 {
    if nsb == 0 || nslots == 0 {
        return 0;
    }
    let max_pairs = (nsb as u64) * (nslots as u64);
    let want = {
        let a = (nsb as u64) * 16;
        if a > 256 { a } else { 256 }
    };
    let m = if max_pairs < want { max_pairs } else { want };
    if m < SIFT_LIVE2_BOUNDS_MAX as u64 {
        m as u32
    } else {
        SIFT_LIVE2_BOUNDS_MAX
    }
}
