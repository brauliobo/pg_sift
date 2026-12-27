#![forbid(unsafe_code)]

//! Format 1 pre-aggregates (`COLP` versions `1..=8`), exact 128-bit leaf sums,
//! mini-cubes, element & row rollups (`PAGG_MEASLEN`), and auxiliary summaries
//! (`COLT`, `COLR`, `COLH` via `sift-sketches`, `KTAB`).
//!
//! Mirrors `src/col/f1/preagg/{preagg.h,preagg.c,cube.c,rollup.c,int.h}` and
//! `src/col/f1/portable.h`.

use sift_abi::align::align8;

use crate::enc::{
    SIFT_COL_FORMAT_EXCEPT, SIFT_COL_FORMAT_HLL, SIFT_COL_FORMAT_KTAB, SIFT_COL_FORMAT_RUNS,
    SIFT_COL_FORMAT_SETS, SIFT_COL_FORMAT_SUPER, SIFT_COL_FORMAT_TAGS,
};

pub const SIFT_PAGG_MAX_MEAS: usize = 8;

/// Maps a Format 1 column minor to its `COLP` header directory version (`1..=8`).
#[inline]
pub const fn pagg_version_for_minor(minor: u8) -> u32 {
    if minor >= SIFT_COL_FORMAT_KTAB {
        8
    } else if minor >= SIFT_COL_FORMAT_HLL {
        7
    } else if minor >= SIFT_COL_FORMAT_EXCEPT {
        6
    } else if minor >= SIFT_COL_FORMAT_RUNS {
        5
    } else if minor >= SIFT_COL_FORMAT_SUPER {
        4
    } else if minor >= SIFT_COL_FORMAT_SETS {
        3
    } else if minor >= SIFT_COL_FORMAT_TAGS {
        2
    } else {
        1
    }
}

/// Number of extra `u64` tail slots after `lagg_off[ncols]` for `COLP` version `ver`.
#[inline]
pub(crate) const fn pagg_extra_u64s(ver: u32) -> usize {
    let mut n = 0usize;
    if ver > 1 {
        n += 2;
    }
    if ver > 2 {
        n += 2;
    }
    if ver > 3 {
        n += 2;
    }
    if ver > 4 {
        n += 2;
    }
    if ver > 5 {
        n += 4;
    }
    if ver > 6 {
        n += 2;
    }
    if ver > 7 {
        n += 2;
    }
    n
}

/// Exact byte length of `PaggHeader` (`PAGG_HDR_SIZE(ver, ncols)`).
#[inline]
pub const fn pagg_hdr_size(ver: u32, ncols: usize) -> usize {
    align8(32 + (ncols + pagg_extra_u64s(ver)) * 8)
}

// ============================================================================
// Mini-cube & Rollup Wire Codecs (`src/col/f1/preagg/preagg.c`)
// ============================================================================
