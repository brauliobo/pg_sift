//! Batch selection vectors, `BatchCol::ElidedByZoneProof` safety, and RAII filter-proof guards.
//!
//! Mirrors `src/agg/planning.h` and `SiftBatchSel` in `src/agg/vec.h`, plus the
//! structural safety upgrades eliminating `arms_sink()` NULL derefs on zone-elided
//! `FILTER` columns (`d0c3b6e4a4`).

use sift_host::SiftError;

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

    /// Creates a batch selection from an existing bitmap, masking bits `>= n_raw`.
    pub fn from_mask(mut mask: BitMask2048, n_raw: u16) -> Self {
        let n = n_raw.min(VEC_LEN as u16);
        mask.mask_tail(n);
        let n_active = mask.popcount_prefix(n);
        Self {
            mask,
            sel: [0u16; VEC_LEN + SEL_SLACK],
            n_raw: n,
            n_active,
            all_active: n_active == n,
            has_sel: false,
        }
    }

    /// Creates a batch selection from strictly increasing sparse row indices `< n_raw`.
    pub fn from_sel(indices: &[u16], n_raw: u16) -> Result<Self, SiftError> {
        let n = n_raw.min(VEC_LEN as u16);
        if indices.len() > usize::from(n) {
            return Err(SiftError::InvalidParam {
                msg: format!("selection length {} exceeds batch size {n}", indices.len()),
            });
        }
        let mut mask = BitMask2048::ZERO;
        let mut sel = [0u16; VEC_LEN + SEL_SLACK];
        let mut prev: Option<u16> = None;
        for (i, &r) in indices.iter().enumerate() {
            if r >= n {
                return Err(SiftError::InvalidParam {
                    msg: format!("selection row {r} out of range 0..{n}"),
                });
            }
            if let Some(p) = prev
                && r <= p
            {
                return Err(SiftError::InvalidParam {
                    msg: format!("selection rows must be strictly increasing ({p} then {r})"),
                });
            }
            prev = Some(r);
            mask.set(usize::from(r));
            sel[i] = r;
        }
        let n_active = indices.len() as u16;
        Ok(Self {
            mask,
            sel,
            n_raw: n,
            n_active,
            all_active: n_active == n,
            has_sel: true,
        })
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.n_active == 0
    }

    /// Materializes `sel[0..n_active]` via SIMD `mask_to_sel16` if not already built.
    pub fn ensure_sel(&mut self) -> &[u16] {
        if !self.has_sel {
            let count = if self.all_active {
                for r in 0..usize::from(self.n_raw) {
                    self.sel[r] = r as u16;
                }
                self.n_raw
            } else {
                self.mask.to_sel16(self.n_raw, &mut self.sel)
            };
            self.n_active = count;
            self.has_sel = true;
        }
        &self.sel[..usize::from(self.n_active)]
    }

    /// Returns the sparse selection slice if already materialized.
    #[inline]
    pub fn sel_slice(&self) -> Option<&[u16]> {
        if self.has_sel {
            Some(&self.sel[..usize::from(self.n_active)])
        } else {
            None
        }
    }

    /// Intersects active rows with `rhs`, updating `n_active`/`all_active` and invalidating `sel`.
    pub fn and_mask(&mut self, rhs: &BitMask2048) -> u16 {
        self.n_active = self.mask.bitand_assign(rhs, self.n_raw);
        self.all_active = self.n_active == self.n_raw;
        self.has_sel = false;
        self.n_active
    }

    /// Subtracts `del` from active rows (`mask &= !del`), updating `n_active` and invalidating `sel`.
    pub fn andnot_mask(&mut self, del: &BitMask2048) -> u16 {
        self.n_active = self.mask.andnot_assign(del, self.n_raw);
        self.all_active = self.n_active == self.n_raw;
        self.has_sel = false;
        self.n_active
    }

    /// Copies the active row mask with bits `>= n_raw` cleared and returns `(mask, n_words)`.
    /// Mirrors `sift_batch_mask_copy` in `src/agg/filter/pivot.c`.
    pub fn copy_mask(&self) -> (BitMask2048, usize) {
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

    #[inline]
    pub const fn contains_clause(self, clause_idx: usize) -> bool {
        clause_idx < 64 && ((self.0 >> clause_idx) & 1) != 0
    }

    #[inline]
    pub const fn with_clause(self, clause_idx: usize) -> Self {
        if clause_idx < 64 {
            Self(self.0 | (1u64 << clause_idx))
        } else {
            self
        }
    }

    #[inline]
    pub const fn intersects(self, gates: u64) -> bool {
        (self.0 & gates) != 0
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
    pub const fn ready(vec: ColVec<'a>) -> Self {
        Self::Ready(vec)
    }

    #[inline]
    pub const fn elided(proof: FilterProofMask, col_id: u16, tag: VecTag) -> Self {
        Self::ElidedByZoneProof { proof, col_id, tag }
    }

    #[inline]
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    #[inline]
    pub const fn is_elided(&self) -> bool {
        matches!(self, Self::ElidedByZoneProof { .. })
    }

    #[inline]
    pub const fn tag(&self) -> VecTag {
        match self {
            Self::Ready(v) => v.tag(),
            Self::ElidedByZoneProof { tag, .. } => *tag,
        }
    }

    #[inline]
    pub const fn proof_mask(&self) -> Option<FilterProofMask> {
        match self {
            Self::Ready(_) => None,
            Self::ElidedByZoneProof { proof, .. } => Some(*proof),
        }
    }

    /// Returns a reference to the underlying `ColVec` if materialized.
    #[inline]
    pub fn as_ready(&self) -> Option<&ColVec<'a>> {
        match self {
            Self::Ready(v) => Some(v),
            Self::ElidedByZoneProof { .. } => None,
        }
    }

    /// Returns the underlying `ColVec`, or an invariant error if still elided.
    pub fn require_ready(&self) -> Result<&ColVec<'a>, SiftError> {
        match self {
            Self::Ready(v) => Ok(v),
            Self::ElidedByZoneProof { col_id, tag, proof } => Err(SiftError::Invariant {
                msg: format!(
                    "attempted to read zone-elided column {col_id} ({tag:?}, proof=0x{:x}) without materializing",
                    proof.0
                ),
            }),
        }
    }

    /// Guarantees the column is `Ready`, invoking `loader(col_id, tag)` if it was
    /// elided by a granule zone proof. Validates that the loaded vector's tag matches.
    pub fn ensure_ready<F>(&mut self, loader: F) -> Result<&ColVec<'a>, SiftError>
    where
        F: FnOnce(u16, VecTag) -> Result<ColVec<'a>, SiftError>,
    {
        if let Self::ElidedByZoneProof { col_id, tag, .. } = *self {
            let loaded = loader(col_id, tag)?;
            if loaded.tag() != tag {
                return Err(SiftError::Invariant {
                    msg: format!(
                        "lazy loader for column {col_id} returned {:?}, expected {tag:?}",
                        loaded.tag()
                    ),
                });
            }
            *self = Self::Ready(loaded);
        }
        match self {
            Self::Ready(v) => Ok(v),
            Self::ElidedByZoneProof { .. } => Err(SiftError::Invariant {
                msg: "column remained elided after lazy materialization".to_owned(),
            }),
        }
    }
}

/// Complete batch passed to execution operators, pairing `BatchSel`, typed
/// `BatchCol` slots, and the active granule `FILTER` all-true proof mask.
#[derive(Clone, Debug)]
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

    #[inline]
    pub const fn filter_all_true(&self) -> FilterProofMask {
        self.filter_all_true
    }

    /// Enters a scoped granule `FILTER` proof region (`arms_sink()`).
    /// The returned RAII guard unconditionally resets `filter_all_true` to `NONE`
    /// on drop (normal return or early `?` exit), preventing stale proof leaks.
    pub fn enter_filter_proof(&mut self, proof: FilterProofMask) -> FilterAllTrueGuard<'_, 'a> {
        let prev = self.filter_all_true;
        self.filter_all_true = proof;
        FilterAllTrueGuard { batch: self, prev }
    }

    /// Materializes every `ElidedByZoneProof` column before frozen-group row spill
    /// diversion, returning guaranteed `ColVec` views for all columns.
    pub fn materialize_all<F>(&mut self, mut loader: F) -> Result<Vec<ColVec<'a>>, SiftError>
    where
        F: FnMut(u16, VecTag) -> Result<ColVec<'a>, SiftError>,
    {
        let mut out = Vec::with_capacity(self.cols.len());
        for col in &mut self.cols {
            let v = col.ensure_ready(&mut loader)?;
            out.push(*v);
        }
        Ok(out)
    }
}

/// RAII guard restoring `ScanBatch.filter_all_true` on scope exit.
#[derive(Debug)]
pub struct FilterAllTrueGuard<'b, 'a> {
    batch: &'b mut ScanBatch<'a>,
    prev: FilterProofMask,
}

impl<'a> FilterAllTrueGuard<'_, 'a> {
    #[inline]
    pub fn batch(&self) -> &ScanBatch<'a> {
        self.batch
    }

    #[inline]
    pub fn batch_mut(&mut self) -> &mut ScanBatch<'a> {
        self.batch
    }
}

impl Drop for FilterAllTrueGuard<'_, '_> {
    fn drop(&mut self) {
        self.batch.filter_all_true = self.prev;
    }
}
