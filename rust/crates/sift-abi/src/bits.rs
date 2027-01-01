//! Bitmaps of `u64` words, bit `i` at `words[i / 64] >> (i % 64)`.

/// Words needed for `nbits` bits.
#[inline]
pub const fn words_for(nbits: usize) -> usize {
    nbits.div_ceil(64)
}

/// Words of a row mask of `rows` rows: the readers fill whole blocks of 512 rows.
#[inline]
pub const fn mask_words(rows: usize) -> usize {
    rows.div_ceil(512) * 8
}

/// A mask of rows that a reader may fill: always `mask_words(rows)` words.
#[derive(Debug)]
pub struct RowMask<'a>(&'a mut [u64]);

impl<'a> RowMask<'a> {
    /// The mask of `rows` rows at the front of `words`, or `None` when `words` is shorter than a reader writes.
    pub fn new(words: &'a mut [u64], rows: usize) -> Option<Self> {
        words.get_mut(..mask_words(rows)).map(Self)
    }
}

impl core::ops::Deref for RowMask<'_> {
    type Target = [u64];
    fn deref(&self) -> &[u64] {
        self.0
    }
}

impl core::ops::DerefMut for RowMask<'_> {
    fn deref_mut(&mut self) -> &mut [u64] {
        self.0
    }
}

#[inline]
pub fn bit_test(words: &[u64], i: usize) -> bool {
    (words[i >> 6] >> (i & 63)) & 1 != 0
}

#[inline]
pub fn bit_set(words: &mut [u64], i: usize) {
    words[i >> 6] |= 1u64 << (i & 63);
}

#[inline]
pub fn bit_clear(words: &mut [u64], i: usize) {
    words[i >> 6] &= !(1u64 << (i & 63));
}

#[inline]
pub fn popcount(words: &[u64]) -> u64 {
    words.iter().map(|w| u64::from(w.count_ones())).sum()
}
