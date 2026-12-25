//! FILTER-gated folding state and RAII [`GroupFilterProofGuard`].
//!
//! Mirrors `src/agg/group/filter.c` and eliminates stale `filter_all_true` leaks
//! across early exits (`d0c3b6e4a4`) by restoring the proof mask in `Drop`.

use sift_host::SiftError;
use sift_vec::{BatchSel, ColVec, FilterClause, FilterPivot, FilterProofMask};

/// Manages shared evaluation of up to 64 distinct `FILTER (WHERE ...)` clauses
/// across aggregates in an [`crate::group::AggGroup`].
#[derive(Clone, Debug)]
pub struct GroupFilterState {
    clauses: Vec<FilterClause>,
    pivot: Option<FilterPivot>,
    filter_all_true: FilterProofMask,
    active: bool,
}

impl GroupFilterState {
    pub fn new(clauses: Vec<FilterClause>) -> Result<Self, SiftError> {
        let pivot = if clauses.is_empty() {
            None
        } else {
            Some(FilterPivot::new(clauses.len())?)
        };
        Ok(Self {
            clauses,
            pivot,
            filter_all_true: FilterProofMask::NONE,
            active: false,
        })
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.clauses.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.clauses.is_empty()
    }

    #[inline]
    pub fn clauses(&self) -> &[FilterClause] {
        &self.clauses
    }

    #[inline]
    pub const fn filter_all_true(&self) -> FilterProofMask {
        self.filter_all_true
    }

    /// Enters a scoped granule `FILTER` all-true proof region.
    ///
    /// The returned [`GroupFilterProofGuard`] unconditionally restores the prior
    /// proof mask (typically `NONE`) on drop, whether exiting normally or via `?`.
    pub fn enter_filter_proof(&mut self, proof: FilterProofMask) -> GroupFilterProofGuard<'_> {
        let prev = self.filter_all_true;
        self.filter_all_true = proof;
        GroupFilterProofGuard { state: self, prev }
    }

    /// Evaluates all distinct `FILTER` clauses once for the current batch,
    /// honoring `filter_all_true` proofs by skipping proven clauses.
    pub fn eval_batch(
        &mut self,
        cols: &[ColVec<'_>],
        bs: &BatchSel,
        batch_proof: FilterProofMask,
    ) -> Result<(), SiftError> {
        let Some(pivot) = self.pivot.as_mut() else {
            self.active = false;
            return Ok(());
        };
        let combined = FilterProofMask(self.filter_all_true.0 | batch_proof.0);
        pivot.eval_clauses(&self.clauses, cols, bs, combined)?;
        self.active = true;
        Ok(())
    }

    /// Returns `true` if `row` passed `FILTER` clause `filter_idx` in the current batch.
    #[inline]
    pub fn row_passes(&self, filter_idx: Option<usize>, row: usize) -> bool {
        let Some(f) = filter_idx else {
            return true;
        };
        if !self.active {
            return true;
        }
        self.pivot.as_ref().is_none_or(|p| p.bits(f).get(row))
    }

    /// Unions passing rows of all clauses in `clauses_mask` intersected with `bs`.
    pub fn union_rows(&self, clauses_mask: u64, bs: &BatchSel) -> BatchSel {
        if clauses_mask == 0 {
            return bs.clone();
        }
        match &self.pivot {
            Some(p) if self.active => p.union_rows(clauses_mask, bs),
            _ => bs.clone(),
        }
    }
}

/// RAII guard restoring `GroupFilterState.filter_all_true` on drop.
#[derive(Debug)]
pub struct GroupFilterProofGuard<'g> {
    state: &'g mut GroupFilterState,
    prev: FilterProofMask,
}

impl GroupFilterProofGuard<'_> {
    #[inline]
    pub const fn active_proof(&self) -> FilterProofMask {
        self.state.filter_all_true
    }
}

impl Drop for GroupFilterProofGuard<'_> {
    fn drop(&mut self) {
        self.state.filter_all_true = self.prev;
    }
}

/// Outcome of checking whether a batch mask `bs_mask` is a subset of cached `filter_mask`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CachedMaskMatch {
    /// Not a subset — caller must re-evaluate filter clauses.
    Miss,
    /// Exact match — caller does not need to slice cached filter bitmaps.
    Exact { remaining_any: bool },
    /// Strict subset — caller must slice cached filter bitmaps.
    Subset { remaining_any: bool },
}

/// Checks if `bs_mask[..words]` (masked by `tail` on the final word) is a subset of
/// `filter_mask[..words]`, and if so consumes those bits from `filter_mask`.
pub fn filter_mask_subset_consume(
    n_raw: u16,
    bs_mask: &[u64],
    filter_mask: &mut [u64],
) -> CachedMaskMatch {
    let words = usize::from(n_raw).div_ceil(64);
    let tail = if (n_raw & 63) != 0 {
        (1u64 << (n_raw & 63)) - 1
    } else {
        u64::MAX
    };
    let mut exact = true;
    for w in 0..words {
        let mut m = bs_mask[w];
        if w + 1 == words {
            m &= tail;
        }
        let fm = filter_mask[w];
        if (m & !fm) != 0 {
            return CachedMaskMatch::Miss;
        }
        if m != fm {
            exact = false;
        }
    }
    let mut rem = 0u64;
    for w in 0..words {
        let mut m = bs_mask[w];
        if w + 1 == words {
            m &= tail;
        }
        filter_mask[w] &= !m;
        rem |= filter_mask[w];
    }
    if exact {
        CachedMaskMatch::Exact {
            remaining_any: rem != 0,
        }
    } else {
        CachedMaskMatch::Subset {
            remaining_any: rem != 0,
        }
    }
}

/// Counts total set bits across `words` bitmap words (`group_filter_take`).
#[inline]
#[must_use]
pub fn bitmap_popcount(bits: &[u64]) -> u16 {
    let mut count = 0u32;
    for &w in bits {
        count += w.count_ones();
    }
    count as u16
}

/// Finds the next occupied slot (`ctrl[pos] & 0x80 != 0`) at or after `start` in `ctrl`.
#[inline]
#[must_use]
pub fn next_occupied_ctrl(ctrl: &[u8], start: usize) -> Option<usize> {
    ctrl.get(start..)?
        .iter()
        .position(|&b| (b & 0x80) != 0)
        .map(|off| start + off)
}

/// Finds the index of the grouping set whose bitmask covers every other set, or `None`.
#[must_use]
pub fn find_covering_fold_set(masks: &[u32]) -> Option<usize> {
    for (s, &ms) in masks.iter().enumerate() {
        if masks.iter().all(|&mc| (mc & !ms) == 0) {
            return Some(s);
        }
    }
    None
}

/// Finds the smallest already-settled parent set covering `target_mask`.
#[must_use]
pub fn find_smallest_parent_set(
    target_mask: u32,
    set_masks: &[u32],
    set_groups: &[u32],
    done: &[bool],
) -> Option<usize> {
    let mut best: Option<(usize, u32)> = None;
    for p in 0..set_masks.len() {
        if !done[p] || (target_mask & !set_masks[p]) != 0 {
            continue;
        }
        let g = set_groups[p];
        if best.is_none_or(|(_, bg)| g < bg) {
            best = Some((p, g));
        }
    }
    best.map(|(idx, _)| idx)
}

/// Maps each key index in `to_kidx` to its position in `from_kidx`.
pub fn map_set_key_positions(from_kidx: &[i32], to_kidx: &[i32], pos_out: &mut [i32]) {
    for (i, &tk) in to_kidx.iter().enumerate() {
        if let Some(p) = from_kidx.iter().position(|&fk| fk == tk) {
            pos_out[i] = p as i32;
        }
    }
}
