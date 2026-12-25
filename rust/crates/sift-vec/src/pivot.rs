//! Shared up-to-64-clause `FilterPivot` with lazy 64×64 bit-matrix transposition.
//!
//! Exact port of `src/agg/filter/pivot.{h,c}`.

use sift_host::SiftError;

use crate::batch::{BatchSel, FilterProofMask};
use crate::filter::FilterClause;
use crate::vec::{BitMask2048, ColVec, VEC_LEN, tail_word_mask, vec_word_count};

/// Maximum distinct `FILTER` clauses evaluated together by `FilterPivot` (`SIFT_PIVOT_MAX_FILTERS`).
pub const PIVOT_MAX_FILTERS: usize = 64;

/// Shared evaluator for up to 64 distinct `FILTER (WHERE ...)` clauses (`SiftFilterMasks`).
///
/// Computes each distinct clause bitmap once per batch (skipping clauses proven
/// all-true by `FilterProofMask`), supports batch slicing via lazy `base_bits`,
/// and transposes clause bitmaps into per-row 64-bit masks (`bit f = row passes clause f`).
#[derive(Clone, Debug)]
pub struct FilterPivot {
    nfilters: usize,
    n_raw: u16,
    rows_valid: bool,
    sliced: bool,
    active: BitMask2048,
    bits: Vec<BitMask2048>,
    base_bits: Option<Vec<BitMask2048>>,
    rows: [u64; VEC_LEN],
}

impl FilterPivot {
    pub fn new(nfilters: usize) -> Result<Self, SiftError> {
        if nfilters > PIVOT_MAX_FILTERS {
            return Err(SiftError::limit(
                format!(
                    "filter pivot supports at most {PIVOT_MAX_FILTERS} clauses, got {nfilters}"
                ),
                "Reduce the number of distinct FILTER clauses.",
            ));
        }
        Ok(Self {
            nfilters,
            n_raw: 0,
            rows_valid: false,
            sliced: false,
            active: BitMask2048::ZERO,
            bits: vec![BitMask2048::ZERO; nfilters],
            base_bits: None,
            rows: [0u64; VEC_LEN],
        })
    }

    #[inline]
    pub const fn nfilters(&self) -> usize {
        self.nfilters
    }

    /// Evaluates every clause `0..nfilters` via `eval(f, &active)` once, honoring
    /// `all_true` proofs by copying `active` directly without invoking `eval`.
    pub fn eval_with<F>(&mut self, bs: &BatchSel, all_true: FilterProofMask, mut eval: F)
    where
        F: FnMut(usize, &BitMask2048) -> BitMask2048,
    {
        let (active, _nw) = bs.copy_mask();
        self.n_raw = bs.n_raw;
        self.active = active;
        for f in 0..self.nfilters {
            if all_true.contains_clause(f) {
                self.bits[f] = self.active;
            } else {
                let mut res = eval(f, &self.active);
                res.bitand_assign(&self.active, self.n_raw);
                self.bits[f] = res;
            }
        }
        self.sliced = false;
        self.rows_valid = false;
    }

    /// Convenience wrapper evaluating a slice of `FilterClause`s directly.
    pub fn eval_clauses(
        &mut self,
        clauses: &[FilterClause],
        cols: &[ColVec<'_>],
        bs: &BatchSel,
        all_true: FilterProofMask,
    ) -> Result<(), SiftError> {
        if clauses.len() != self.nfilters {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "expected {} clauses for FilterPivot, got {}",
                    self.nfilters,
                    clauses.len()
                ),
            });
        }
        self.eval_with(bs, all_true, |f, active| {
            clauses[f].eval(cols, bs.n_raw, Some(active))
        });
        Ok(())
    }

    /// Narrows previously evaluated clause bitmaps to a sub-selection `bs` (`sift_fmasks_slice`).
    pub fn slice(&mut self, bs: &BatchSel) {
        let (active, nw) = bs.copy_mask();
        self.n_raw = bs.n_raw;
        self.active = active;
        if !self.sliced {
            self.base_bits = Some(self.bits.clone());
            self.sliced = true;
        }
        if let Some(base) = &self.base_bits {
            for (dst_slot, src) in self.bits.iter_mut().zip(base.iter()).take(self.nfilters) {
                let mut dst = BitMask2048::ZERO;
                for w in 0..nw {
                    dst.words[w] = src.words[w] & self.active.words[w];
                }
                *dst_slot = dst;
            }
        }
        self.rows_valid = false;
    }

    /// Returns the passing-row bitmap for clause `f` (`sift_fmasks_bits`).
    #[inline]
    pub fn bits(&self, f: usize) -> &BitMask2048 {
        &self.bits[f]
    }

    /// Returns the transposed per-row 64-bit clause masks (`sift_fmasks_rows`):
    /// bit `f` of `rows[r]` is set iff row `r` passed clause `f`.
    pub fn rows(&mut self) -> &[u64] {
        if !self.rows_valid {
            let nw = vec_word_count(self.n_raw);
            for w in 0..nw {
                let mut blk = [0u64; 64];
                for (slot, bitmask) in blk.iter_mut().zip(self.bits.iter()).take(self.nfilters) {
                    *slot = bitmask.words[w];
                }
                pivot_transpose64(&mut blk);
                self.rows[w * 64..(w + 1) * 64].copy_from_slice(&blk);
            }
            self.rows_valid = true;
        }
        &self.rows[..usize::from(self.n_raw)]
    }

    /// Unions the passing rows of all clauses selected by bitmask `clauses_mask`,
    /// intersected with `bs` (`sift_fmasks_union_rows`).
    pub fn union_rows(&self, mut clauses_mask: u64, bs: &BatchSel) -> BatchSel {
        let nw = vec_word_count(bs.n_raw);
        let mut out = BitMask2048::ZERO;
        while clauses_mask != 0 {
            let f = clauses_mask.trailing_zeros() as usize;
            clauses_mask &= clauses_mask - 1;
            if f < self.nfilters {
                for w in 0..nw {
                    out.words[w] |= self.bits[f].words[w] & bs.mask.words[w];
                }
            }
        }
        if nw > 0 {
            out.words[nw - 1] &= tail_word_mask(bs.n_raw);
        }
        BatchSel::from_mask(out, bs.n_raw)
    }
}

/// In-place 64×64 bit-matrix transposition (`sift_pivot_transpose64` in `src/agg/filter/pivot.c`):
/// `out[r] bit f = in[f] bit r`.
pub fn pivot_transpose64(a: &mut [u64; 64]) {
    let mut m: u64 = 0x0000_0000_FFFF_FFFF;
    let mut j = 32usize;
    while j != 0 {
        let mut k = 0usize;
        while k < 64 {
            let t = ((a[k] >> j) ^ a[k + j]) & m;
            a[k] ^= t << j;
            a[k + j] ^= t;
            k = (k + j + 1) & !j;
        }
        j >>= 1;
        m ^= m << j;
    }
}
