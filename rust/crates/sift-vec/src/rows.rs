//! Operations on row masks of any length: one bit per row, 64 rows per word.

use core::ops::Range;

/// Rows a scan may still take from a granule in key order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RowWindow {
    pub lo: u16,
    pub hi: u16,
    /// Rows wanted from the leading side; 0 keeps all.
    pub keep: u16,
    pub forward: bool,
}

/// Rows a window left, and the row where the next window resumes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowCut {
    pub rows: u32,
    pub end: u16,
}

impl RowWindow {
    pub fn narrow(self, rows: &mut [u64]) -> WindowCut {
        let total = retain_range(rows, self.lo.into()..self.hi.into());
        let keep = u32::from(self.keep);
        let whole = WindowCut { rows: total, end: if self.forward { self.hi } else { self.lo } };
        if keep == 0 || total <= keep {
            return whole;
        }
        let rank = if self.forward { keep - 1 } else { total - keep };
        let Some(cut) = nth_row(rows, rank) else {
            return whole;
        };
        let (kept, end) = if self.forward { (0..cut + 1, cut + 1) } else { (cut..rows.len() * 64, cut) };
        WindowCut { rows: retain_range(rows, kept), end: end as u16 }
    }
}

/// Clears the rows outside `range`; returns how many remain.
pub fn retain_range(rows: &mut [u64], range: Range<usize>) -> u32 {
    let mut kept = 0;
    for (w, word) in rows.iter_mut().enumerate() {
        let base = w * 64;
        *word &= low_bits(range.end.saturating_sub(base)) & !low_bits(range.start.saturating_sub(base));
        kept += word.count_ones();
    }
    kept
}

/// Clears each marked row that `keep` refuses.
#[inline]
pub fn retain_rows(rows: &mut [u64], mut keep: impl FnMut(usize) -> bool) {
    for (w, word) in rows.iter_mut().enumerate() {
        let mut left = *word;
        while left != 0 {
            let bit = left & left.wrapping_neg();
            if !keep(w * 64 + left.trailing_zeros() as usize) {
                *word &= !bit;
            }
            left ^= bit;
        }
    }
}

pub fn count_rows(rows: &[u64]) -> u32 {
    rows.iter().map(|w| w.count_ones()).sum()
}

/// One past the last marked row.
pub fn rows_end(rows: &[u64]) -> usize {
    rows.iter().rposition(|&w| w != 0).map_or(0, |w| (w + 1) * 64 - rows[w].leading_zeros() as usize)
}

const fn low_bits(n: usize) -> u64 {
    if n >= 64 { u64::MAX } else { (1 << n) - 1 }
}

fn nth_row(rows: &[u64], mut rank: u32) -> Option<usize> {
    for (w, &word) in rows.iter().enumerate() {
        let ones = word.count_ones();
        if rank < ones {
            let rest = (0..rank).fold(word, |bits, _| bits & (bits - 1));
            return Some(w * 64 + rest.trailing_zeros() as usize);
        }
        rank -= ones;
    }
    None
}
