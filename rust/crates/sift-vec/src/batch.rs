//! Batch selection vectors, `BatchCol::ElidedByZoneProof` safety, and RAII filter-proof guards.
//!
//! Mirrors `src/agg/planning.h` and `SiftBatchSel` in `src/agg/vec.h`, plus the
//! structural safety upgrades eliminating `arms_sink()` NULL derefs on zone-elided
//! `FILTER` columns (`d0c3b6e4a4`).

use crate::vec::{BitMask2048, ColVec, SEL_SLACK, VEC_LEN, VecTag, vec_word_count};

/// Active row set of a batch (`n_raw <= VEC_LEN`).
///
/// Always maintains the 2048-bit `mask` bitmap; materializes the dense/sparse
/// `u16` selection array `sel` on demand via `ensure_sel()`.
#[repr(C, align(64))]
#[derive(Clone, Debug)]
pub struct BatchSel {
    pub mask: BitMask2048,
    pub sel: [u16; VEC_LEN + SEL_SLACK],
    pub n_raw: u16,
    pub n_active: u16,
    pub all_active: bool,
    pub has_sel: bool,
}

impl BatchSel {
    /// Creates an all-active batch selection over `0..n_raw`.
    pub fn all(n_raw: u16) -> Self {
        let n = n_raw.min(VEC_LEN as u16);
        Self {
            mask: BitMask2048::all_set(n),
            sel: [0u16; VEC_LEN + SEL_SLACK],
            n_raw: n,
            n_active: n,
            all_active: true,
            has_sel: false,
        }
    }

    /// Creates an empty batch selection with `n_raw` raw rows and 0 active rows.
    pub fn empty(n_raw: u16) -> Self {
        let n = n_raw.min(VEC_LEN as u16);
        Self {
            mask: BitMask2048::ZERO,
            sel: [0u16; VEC_LEN + SEL_SLACK],
            n_raw: n,
            n_active: 0,
            all_active: n == 0,
            has_sel: false,
        }
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.n_active == 0
    }

    /// Copies the active row mask with bits `>= n_raw` cleared and returns `(mask, n_words)`.
    /// Mirrors `sift_batch_mask_copy` in `src/agg/filter/pivot.c`.
    pub(crate) fn copy_mask(&self) -> (BitMask2048, usize) {
        let mut dst = self.mask;
        dst.mask_tail(self.n_raw);
        (dst, vec_word_count(self.n_raw))
    }

    /// Iterates active row indices in strictly increasing order (`SiftBatchIter`).
    pub fn iter(&self) -> BatchIter<'_> {
        let nw = vec_word_count(self.n_raw);
        let bits = if self.has_sel || self.all_active || nw == 0 {
            0
        } else {
            self.mask.words[0]
        };
        BatchIter {
            bs: self,
            idx: 0,
            word: 0,
            nw,
            bits,
        }
    }
}

/// Ascending iterator over active rows of a `BatchSel` (`SiftBatchIter`).
#[derive(Clone, Debug)]
pub struct BatchIter<'a> {
    bs: &'a BatchSel,
    idx: usize,
    word: usize,
    nw: usize,
    bits: u64,
}

impl Iterator for BatchIter<'_> {
    type Item = u16;

    #[inline]
    fn next(&mut self) -> Option<u16> {
        if self.bs.has_sel {
            if self.idx >= usize::from(self.bs.n_active) {
                return None;
            }
            let r = self.bs.sel[self.idx];
            self.idx += 1;
            return Some(r);
        }
        if self.bs.all_active {
            if self.idx >= usize::from(self.bs.n_raw) {
                return None;
            }
            let r = self.idx as u16;
            self.idx += 1;
            return Some(r);
        }
        while self.bits == 0 {
            self.word += 1;
            if self.word >= self.nw {
                return None;
            }
            self.bits = self.bs.mask.words[self.word];
        }
        let tz = self.bits.trailing_zeros() as u16;
        self.bits &= self.bits - 1;
        Some((self.word as u16) * 64 + tz)
    }
}

/// Bitmask of `FILTER` clause indices (`0..64`) proven all-true on the current granule.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct FilterProofMask(pub u64);

impl FilterProofMask {
    pub const NONE: Self = Self(0);

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// Column slot inside a scan batch.
///
/// Statically separates materialized `Ready` vectors from columns skipped due to
/// a granule-level `FILTER` zone proof (`ElidedByZoneProof`). Frozen-group row
/// spill MUST call `ensure_ready()` before serializing any column, making NULL
/// dereferences on zone-elided columns (`d0c3b6e4a4`) unrepresentable.
#[derive(Clone, Copy, Debug)]
pub enum BatchCol<'a> {
    Ready(ColVec<'a>),
    ElidedByZoneProof {
        proof: FilterProofMask,
        col_id: u16,
        tag: VecTag,
    },
}

impl<'a> BatchCol<'a> {
    #[inline]
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    #[inline]
    pub const fn tag(&self) -> VecTag {
        match self {
            Self::Ready(v) => v.tag(),
            Self::ElidedByZoneProof { tag, .. } => *tag,
        }
    }
}

/// Complete batch passed to execution operators, pairing `BatchSel`, typed
/// `BatchCol` slots, and the active granule `FILTER` all-true proof mask.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct ScanBatch<'a> {
    pub sel: BatchSel,
    pub cols: Vec<BatchCol<'a>>,
    filter_all_true: FilterProofMask,
}

impl<'a> ScanBatch<'a> {
    pub fn new(sel: BatchSel, cols: Vec<BatchCol<'a>>) -> Self {
        Self {
            sel,
            cols,
            filter_all_true: FilterProofMask::NONE,
        }
    }
}
