//! Safe Rust bitmask, parent-mapping, chunking, and retry-loop engine for
//! unnest element filters and row tests (`src/agg/unnest/test.c`,
//! `src/agg/unnest/test_dim_exec.c`).

use sift_vec::{VEC_LEN, VEC_WORDS};

/// Reusable scratch buffers for `SiftAggRowTests` (`src/agg/unnest/test.c`).
#[derive(Debug)]
pub struct RowTestsScratch {
    pub keep: Vec<u64>,
    pub any: Vec<u64>,
    pub arm: Vec<u64>,
    pub par: Vec<u32>,
    pub prior: [u64; VEC_WORDS],
    pub scratch: [u64; VEC_WORDS],
    pub zero: [u32; VEC_LEN],
    pub row_idx: [u32; VEC_LEN],
    pub gdata: [i64; VEC_LEN + 8],
    pub gvalid: [u64; VEC_WORDS],
}

impl Default for RowTestsScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl RowTestsScratch {
    pub fn new() -> Self {
        Self {
            keep: Vec::new(),
            any: Vec::new(),
            arm: Vec::new(),
            par: Vec::new(),
            prior: [0; VEC_WORDS],
            scratch: [0; VEC_WORDS],
            zero: [0; VEC_LEN],
            row_idx: [0; VEC_LEN],
            gdata: [0; VEC_LEN + 8],
            gvalid: [0; VEC_WORDS],
        }
    }

    /// Ensures buffers cover at least `n` elements.
    pub fn reserve(&mut self, n: usize) {
        if n <= self.par.len() {
            return;
        }
        let cap = n.max(self.par.len() * 2);
        let words = cap / 64 + 2;
        if self.keep.len() < words {
            self.keep.resize(words, 0);
            self.any.resize(words, 0);
            self.arm.resize(words, 0);
        }
        self.par.resize(cap, 0);
    }

    /// Populates `self.par[e] = p` for each parent `p` in `0..n_parents`.
    pub fn fill_parents(&mut self, offsets: &[u32]) {
        if offsets.len() < 2 {
            return;
        }
        let start = offsets[0] as usize;
        if start > 0 && start <= self.par.len() {
            self.par[..start].fill(0);
        }
        let n_parents = offsets.len() - 1;
        for p in 0..n_parents {
            let lo = offsets[p] as usize;
            let hi = (offsets[p + 1] as usize).min(self.par.len());
            if lo < hi {
                self.par[lo..hi].fill(p as u32);
            }
        }
    }
}

/// Initializes a 1024-element chunk mask for `[lo, hi)` starting at 64-aligned `at`.
#[inline]
pub fn init_chunk_mask(
    lo: u32,
    hi: u32,
    at: u32,
    active: Option<&[u64]>,
    chunk: &mut [u64; VEC_WORDS],
) -> (u32, u32) {
    let cnt = (VEC_LEN as u32).min(hi.saturating_sub(at));
    let words = cnt.div_ceil(64);
    let base_w = (at / 64) as usize;
    for w in 0..(words as usize) {
        chunk[w] = match active {
            Some(act) => act[base_w + w],
            None => u64::MAX,
        };
    }
    if at < lo {
        chunk[0] &= u64::MAX << (lo - at);
    }
    if (cnt & 63) != 0 {
        chunk[(words - 1) as usize] &= (1u64 << (cnt & 63)) - 1;
    }
    (cnt, words)
}

/// Bitwise AND of `dst[lo/64 .. ceil(hi/64)]` with `src`.
#[inline]
pub fn bitset_and_range(dst: &mut [u64], src: &[u64], lo: u32, hi: u32) {
    let w0 = (lo / 64) as usize;
    let w1 = (hi.div_ceil(64) as usize).min(dst.len()).min(src.len());
    for w in w0..w1 {
        dst[w] &= src[w];
    }
}

/// Bitwise OR of `dst[lo/64 .. ceil(hi/64)]` with `src`.
#[inline]
pub fn bitset_or_range(dst: &mut [u64], src: &[u64], lo: u32, hi: u32) {
    let w0 = (lo / 64) as usize;
    let w1 = (hi.div_ceil(64) as usize).min(dst.len()).min(src.len());
    for w in w0..w1 {
        dst[w] |= src[w];
    }
}

/// Sets all bits in `dst[lo/64 .. ceil(hi/64)]` to `val` (`0` or `u64::MAX`).
#[inline]
pub fn bitset_fill_range(dst: &mut [u64], lo: u32, hi: u32, val: u64) {
    let w0 = (lo / 64) as usize;
    let w1 = (hi.div_ceil(64) as usize).min(dst.len());
    if w0 < w1 {
        dst[w0..w1].fill(val);
    }
}

/// Rebase layout offsets relative to 64-aligned `base = offsets[0] & !63`.
#[inline]
pub fn rebase_offsets(src: &[u32], dst: &mut [u32]) -> (u32, u32, u32) {
    if src.is_empty() {
        return (0, 0, 0);
    }
    let base = src[0] & !63u32;
    let n = src.len().min(dst.len());
    for i in 0..n {
        dst[i] = src[i].wrapping_sub(base);
    }
    let lo = dst[0];
    let hi = dst[n - 1];
    (base, lo, hi)
}

/// Scans `keep[0..nel]` for the first passing element or first late error (`sift_agg_row_test_one`).
///
/// Returns `Ok(true)` if an element passed, `Ok(false)` if none passed and no late error occurred,
/// or `Err(elem_idx)` if element `elem_idx` had a late error before any element passed.
#[inline]
pub fn find_first_pass_or_late_err(
    keep: &[u64],
    nel: u32,
    late_has_err: Option<&[bool]>,
) -> Result<bool, u32> {
    for e in 0..nel {
        let w = (e / 64) as usize;
        let bit = ((keep[w] >> (e & 63)) & 1) != 0;
        if bit {
            return Ok(true);
        }
        if let Some(late) = late_has_err
            && late[e as usize]
        {
            return Err(e);
        }
    }
    Ok(false)
}

/// Builds the initial `obs_mask` of matched active rows for `filter_lookup_on`.
#[inline]
pub fn build_matched_mask(
    bs_mask: &[u64],
    words: usize,
    matches: &[u32],
    obs_mask: &mut [u64],
) -> u64 {
    let mut pending = 0u64;
    for w in 0..words {
        let mut m = 0u64;
        let mut bits = bs_mask[w];
        while bits != 0 {
            let bit = bits.trailing_zeros();
            bits &= bits - 1;
            if matches[w * 64 + (bit as usize)] != 0 {
                m |= 1u64 << bit;
            }
        }
        obs_mask[w] = m;
        pending |= m;
    }
    pending
}

/// Advances one retry iteration of `filter_lookup_on` after evaluating `on_pred`.
///
/// For each row in `obs_mask` where `passed[r]` is false, follows `next[match - 1]` (or sets 0
/// when `dense` is true) and schedules it into the next retry mask.
#[inline]
pub fn advance_lookup_on_retry(
    obs_mask: &mut [u64],
    words: usize,
    isnull: &[bool],
    vals_truthy: &[bool],
    matches: &mut [u32],
    dense: bool,
    next_chain: &[u32],
) -> u64 {
    let mut next_pending = 0u64;
    for (w, slot) in obs_mask.iter_mut().enumerate().take(words) {
        let mut retry = 0u64;
        let mut bits = *slot;
        while bits != 0 {
            let bit = bits.trailing_zeros();
            bits &= bits - 1;
            let r = w * 64 + (bit as usize);
            if !isnull[r] && vals_truthy[r] {
                continue;
            }
            let cur = matches[r];
            let nxt = if dense || cur == 0 {
                0
            } else {
                next_chain[(cur - 1) as usize]
            };
            matches[r] = nxt;
            if nxt != 0 {
                retry |= 1u64 << bit;
            }
        }
        *slot = retry;
        next_pending |= retry;
    }
    next_pending
}

/// Applies evaluated PG predicate boolean results to `keep` over `bs_mask`.
#[inline]
pub fn apply_res_pred_to_keep(
    keep: &mut [u64],
    at_word: usize,
    bs_mask: &[u64],
    words: usize,
    isnull: &[bool],
    vals_truthy: &[bool],
) {
    for w in 0..words {
        let mut pass = 0u64;
        let mut bits = bs_mask[w];
        while bits != 0 {
            let bit = bits.trailing_zeros();
            bits &= bits - 1;
            let r = w * 64 + (bit as usize);
            if !isnull[r] && vals_truthy[r] {
                pass |= 1u64 << bit;
            }
        }
        keep[at_word + w] &= !bs_mask[w] | pass;
    }
}

/// Maps `(is_native, agg_class)` to `SiftVecType` for `dim_pay_vec_type`.
#[inline]
pub const fn dim_pay_vec_type_code(is_native: bool, agg_class: u32) -> u32 {
    // SVEC_I64=2, SVEC_F64=3, SVEC_STRVIEW=7, SVEC_DATUM=10
    // SAGG_C_F64=3, SAGG_C_TEXT=5
    if !is_native {
        10
    } else if agg_class == 3 {
        3
    } else if agg_class == 5 {
        7
    } else {
        2
    }
}
