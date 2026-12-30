//! Pure-Rust active-row selection bitmask iterator and mask copier (`#![forbid(unsafe_code)]`).

use crate::VEC_LEN;

#[inline]
pub fn copy_active_mask(mask: &[u64], n_raw: usize, out: &mut [u64]) -> usize {
    let n_raw = n_raw.min(VEC_LEN);
    let words = n_raw.div_ceil(64).min(out.len());
    if words > 0 {
        out[..words].copy_from_slice(&mask[..words]);
        let rem = n_raw & 63;
        if rem != 0 {
            out[words - 1] &= (1u64 << rem) - 1;
        }
    }
    if words < out.len() {
        out[words..].fill(0);
    }
    words
}

/// Iterator over active row indices in a selection batch.
#[derive(Clone, Debug)]
pub enum SelActiveIter<'a> {
    Sel {
        rows: &'a [u16],
        idx: usize,
    },
    Range {
        cur: usize,
        end: usize,
    },
    Mask {
        mask: &'a [u64],
        n_raw: usize,
        word_idx: usize,
        word: u64,
    },
}

impl<'a> SelActiveIter<'a> {
    #[inline]
    pub fn from_parts(
        has_sel: bool,
        all_active: bool,
        n_raw: usize,
        n_active: usize,
        sel: &'a [u16],
        mask: &'a [u64],
    ) -> Self {
        let n_raw = n_raw.min(VEC_LEN);
        let n_active = n_active.min(VEC_LEN);
        if has_sel {
            Self::Sel {
                rows: &sel[..n_active],
                idx: 0,
            }
        } else if all_active {
            Self::Range { cur: 0, end: n_raw }
        } else {
            let words = n_raw.div_ceil(64);
            let first = if words > 0 {
                let mut w = mask[0];
                if words == 1 {
                    let rem = n_raw & 63;
                    if rem != 0 {
                        w &= (1u64 << rem) - 1;
                    }
                }
                w
            } else {
                0
            };
            Self::Mask {
                mask: &mask[..words],
                n_raw,
                word_idx: 0,
                word: first,
            }
        }
    }
}

impl Iterator for SelActiveIter<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        match self {
            Self::Sel { rows, idx } => {
                let r = *rows.get(*idx)?;
                *idx += 1;
                Some(usize::from(r))
            }
            Self::Range { cur, end } => {
                if *cur >= *end {
                    return None;
                }
                let r = *cur;
                *cur += 1;
                Some(r)
            }
            Self::Mask {
                mask,
                n_raw,
                word_idx,
                word,
            } => loop {
                if *word != 0 {
                    let bit = word.trailing_zeros() as usize;
                    *word &= *word - 1;
                    return Some((*word_idx << 6) | bit);
                }
                *word_idx += 1;
                if *word_idx >= mask.len() {
                    return None;
                }
                let mut next = mask[*word_idx];
                if *word_idx + 1 == mask.len() {
                    let rem = *n_raw & 63;
                    if rem != 0 {
                        next &= (1u64 << rem) - 1;
                    }
                }
                *word = next;
            },
        }
    }
}
