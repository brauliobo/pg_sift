//! The rows of a slice that are still wanted.

use sift_simd::bits;

use crate::sel_iter::SelActiveIter;
use crate::types::{BitMask2048, SEL_SLACK, VEC_LEN};

/// A bitmap of the wanted rows and, when it was asked for, the same rows as a sorted list.
#[derive(Clone, Debug)]
pub struct Selection {
    mask: BitMask2048,
    list: [u16; VEC_LEN + SEL_SLACK],
    rows: u16,
    active: u16,
    listed: bool,
}

impl Selection {
    /// Every one of the first `rows` rows, at most [`VEC_LEN`].
    pub fn all(rows: usize) -> Self {
        let rows = rows.min(VEC_LEN) as u16;
        Self { mask: BitMask2048::all_set(rows), list: [0; VEC_LEN + SEL_SLACK], rows, active: rows, listed: false }
    }

    /// Starts a slice of `rows` rows with all of them wanted.
    pub fn reset(&mut self, rows: usize) {
        self.rows = rows.min(VEC_LEN) as u16;
        self.active = self.rows;
        self.mask = BitMask2048::all_set(self.rows);
        self.listed = false;
    }

    /// Changes the bitmap. Rows past the slice stay out, whatever `edit` sets.
    pub fn edit(&mut self, edit: impl FnOnce(&mut [u64])) {
        edit(&mut self.mask.words[..usize::from(self.rows).div_ceil(64)]);
        self.mask.mask_tail(self.rows);
        self.active = self.mask.popcount();
        self.listed = false;
    }

    /// Drops the rows whose bit in `keep` is clear; rows past the end of `keep` are dropped too.
    pub fn intersect(&mut self, keep: &[u64]) {
        self.edit(|words| {
            for (at, word) in words.iter_mut().enumerate() {
                *word &= keep.get(at).copied().unwrap_or(0);
            }
        });
    }

    #[inline]
    pub const fn rows(&self) -> usize {
        self.rows as usize
    }

    #[inline]
    pub const fn active(&self) -> usize {
        self.active as usize
    }

    #[inline]
    pub const fn is_all(&self) -> bool {
        self.active == self.rows
    }

    /// One bit per row of the slice; the bits past its end are clear.
    #[inline]
    pub fn mask(&self) -> &[u64] {
        &self.mask.words[..self.rows().div_ceil(64)]
    }

    /// The wanted rows in ascending order.
    pub fn list(&mut self) -> &[u16] {
        if !self.listed {
            bits::mask_to_sel16(&mut self.list, &self.mask.words, self.rows);
            self.listed = true;
        }
        &self.list[..self.active()]
    }

    #[inline]
    pub fn iter(&self) -> SelActiveIter<'_> {
        SelActiveIter::from_parts(self.listed, self.is_all(), self.rows(), self.active(), &self.list, &self.mask.words)
    }
}

impl<'a> IntoIterator for &'a Selection {
    type Item = usize;
    type IntoIter = SelActiveIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
