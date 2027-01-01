#![forbid(unsafe_code)]

//! Format 1 pre-aggregates (`COLP` versions `1..=8`), exact 128-bit leaf sums,
//! mini-cubes, element & row rollups (`PAGG_MEASLEN`), and auxiliary summaries
//! (`COLT`, `COLR`, `COLH` via `sift-sketches`, `KTAB`).
//!
//! Mirrors `src/col/f1/preagg/{preagg.h,preagg.c,cube.c,rollup.c,int.h}` and
//! `src/col/f1/portable.h`.

use sift_abi::align::align8;

use crate::enc::{
    SIFT_COL_FORMAT_EXCEPT, SIFT_COL_FORMAT_HLL, SIFT_COL_FORMAT_KTAB, SIFT_COL_FORMAT_RUNS, SIFT_COL_FORMAT_SETS,
    SIFT_COL_FORMAT_SUPER, SIFT_COL_FORMAT_TAGS,
};

#[derive(Copy, Clone, Debug, Default)]
pub struct PaggColumn<'a> {
    pub keys: &'a [i64],
    pub nulls: Option<&'a [u64]>,
    pub ovf: Option<&'a [u64]>,
    pub n: u32,
    pub ready: bool,
    pub ranged: bool,
    pub lo: i64,
    pub hi: i64,
}
impl PaggColumn<'_> {
    pub fn is_null(&self, i: usize) -> bool {
        self.nulls.is_some_and(|w| sift_abi::bits::bit_test(w, i))
    }
    pub fn is_ovf(&self, i: usize) -> bool {
        self.ovf.is_some_and(|w| sift_abi::bits::bit_test(w, i))
    }
    fn any(&self, words: Option<&[u64]>) -> bool {
        let Some(words) = words else { return false };
        let (full, rem) = (self.n as usize / 64, self.n % 64);
        words[..full].iter().any(|&w| w != 0) || rem != 0 && words[full] & ((1 << rem) - 1) != 0
    }
    pub fn has_nulls(&self) -> bool {
        self.any(self.nulls)
    }
    pub fn has_ovf(&self) -> bool {
        self.any(self.ovf)
    }
}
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
