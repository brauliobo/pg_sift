//! Safe Rust algorithms for per-part column totals caching (`src/col/f2/agg/colstat.c`):
//! - Eligibility predicates (`is_totals_agg_eligible`, `is_minmax_only_agg`)
//! - 1024-slot hash indexing (`stat_slot_index`)
//! - Leaf deduplication (`dedup_agg_leaves`)
//! - Live-bitmask integer accumulation (`ColTotalsAcc::accumulate_slice`)
//! - Accumulator conversion (`ColTotalsAcc::to_acc_fields`).

pub const STAT_SLOTS: usize = 1024;

use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM};

use sift_abi::agg::{SAGG_C_BOOL, SAGG_C_F64, SAGG_C_TEXT};

use sift_abi::pg::{INT2OID, INT4OID, INT8OID, NUMERICOID};

/// Safe Rust value mirror of per-column integer totals (`ColTotals`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ColTotalsAcc {
    pub nn: u64,
    pub sum_lo: u64,
    pub sum_hi: i64,
    pub min: i64,
    pub max: i64,
}

impl ColTotalsAcc {
    /// Initial identity accumulator before scanning any rows.
    #[inline]
    pub const fn empty() -> Self {
        Self {
            nn: 0,
            sum_lo: 0,
            sum_hi: 0,
            min: i64::MAX,
            max: i64::MIN,
        }
    }

    /// Accumulates all non-null, live integer values in `x[off..off + n]` into `self`.
    pub fn accumulate_slice(
        &mut self,
        x: &[i64],
        isnull: &[bool],
        live: &[u64],
        off: usize,
        n: usize,
    ) {
        let mut sum = (i128::from(self.sum_hi) << 64) | i128::from(self.sum_lo);
        let mut mn = self.min;
        let mut mx = self.max;
        let mut nn = 0u64;
        let end = off.saturating_add(n).min(x.len()).min(isnull.len());
        for row in off..end {
            let w = row >> 6;
            if w >= live.len() {
                break;
            }
            let bit = (live[w] >> (row & 63)) & 1;
            if bit != 0 && !isnull[row] {
                let v = x[row];
                nn += 1;
                sum = sum.wrapping_add(i128::from(v));
                if v < mn {
                    mn = v;
                }
                if v > mx {
                    mx = v;
                }
            }
        }
        self.nn += nn;
        self.sum_lo = sum as u64;
        self.sum_hi = (sum >> 64) as i64;
        self.min = mn;
        self.max = mx;
    }

    /// Extracts `(n, v0, v1)` for combining into `CAggAcc` for aggregate `kind`.
    #[inline]
    pub const fn to_acc_fields(opt: Option<Self>, kind: u32, nrows: u64) -> (i64, u64, i64) {
        match opt {
            None => (nrows as i64, 0, 0),
            Some(t) => {
                let (v0, v1) = if kind == SAGG_SUM || kind == SAGG_AVG {
                    (t.sum_lo, t.sum_hi)
                } else if kind == SAGG_MIN {
                    (t.min as u64, 0)
                } else if kind == SAGG_MAX {
                    (t.max as u64, 0)
                } else {
                    (0, 0)
                };
                (t.nn as i64, v0, v1)
            }
        }
    }
}

/// Returns `true` when an aggregate call is an unscaled plain int2/int4/int8 argument.
#[inline]
pub(crate) const fn is_plain_int_arg(derive: i32, jleaf: i32, scale: i32, typid: u32) -> bool {
    derive == 0
        && jleaf == 0
        && scale == 0
        && (typid == INT2OID || typid == INT4OID || typid == INT8OID)
}

/// Returns `true` when an aggregate call is eligible for per-part column totals caching.
#[inline]
pub const fn is_totals_agg_eligible(
    kind: u32,
    fclause: u32,
    nxcols: i32,
    derive: i32,
    jleaf: i32,
    scale: i32,
    typid: u32,
) -> bool {
    if fclause != 0 || nxcols != 0 {
        return false;
    }
    if kind == SAGG_COUNT_STAR {
        return true;
    }
    (kind == SAGG_COUNT
        || kind == SAGG_SUM
        || kind == SAGG_AVG
        || kind == SAGG_MIN
        || kind == SAGG_MAX)
        && is_plain_int_arg(derive, jleaf, scale, typid)
}

/// Returns `true` when an aggregate call is a plain non-float/non-text/non-bool/non-numeric MIN/MAX.
#[inline]
pub const fn is_minmax_only_agg(
    kind: u32,
    fclause: u32,
    jleaf: i32,
    scale: i32,
    agg_class: u32,
    typid: u32,
) -> bool {
    (kind == SAGG_MIN || kind == SAGG_MAX)
        && fclause == 0
        && jleaf == 0
        && scale == 0
        && agg_class != SAGG_C_F64
        && agg_class != SAGG_C_TEXT
        && agg_class != SAGG_C_BOOL
        && typid != NUMERICOID
}

/// Direct-mapped cache slot index in `0..STAT_SLOTS` for `(rel_number, part_gen, leaf)`.
#[inline]
pub const fn stat_slot_index(rel_number: u32, part_gen: u64, leaf: i32) -> usize {
    let h = part_gen.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (leaf as i64 as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
        ^ (rel_number as u64);
    let h = h.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (h >> 54) as usize
}

/// Counts total set bits across `n_rows` in a bitmask slice.
#[inline]
pub fn count_live_words(live: &[u64], n_rows: usize) -> u64 {
    let words = n_rows.div_ceil(64).min(live.len());
    live[..words]
        .iter()
        .map(|&w| u64::from(w.count_ones()))
        .sum()
}

/// Deduplicates leaf indices for aggregate calls into `leaf_out` and records per-agg slot in `at_out`.
/// Returns the number of unique non-negative leaves.
pub fn dedup_agg_leaves(raw_leaves: &[i32], leaf_dst: &mut [i32], at_dst: &mut [i32]) -> usize {
    let mut nleaf = 0usize;
    for (j, &lf) in raw_leaves.iter().enumerate() {
        if lf < 0 {
            at_dst[j] = -1;
            continue;
        }
        let pos = leaf_dst[..nleaf].iter().position(|&x| x == lf);
        let idx = match pos {
            Some(k) => k,
            None => {
                let k = nleaf;
                leaf_dst[k] = lf;
                nleaf += 1;
                k
            }
        };
        at_dst[j] = idx as i32;
    }
    nleaf
}
