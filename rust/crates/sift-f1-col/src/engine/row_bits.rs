//! Row selections of a batch, as bits of its rows.
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};

#[must_use]
pub const fn bit(words: &[u64], row: usize) -> bool {
    (words[row >> 6] >> (row & 63)) & 1 != 0
}
/// Takes the rows out of `mask` whose tag `keeps` refuses. False when no row is left.
pub fn keep_tags(mask: &mut [u64], tags: &[u64], mut keeps: impl FnMut(u64) -> bool) -> bool {
    for (row, &tag) in tags.iter().enumerate() {
        if bit(mask, row) && !keeps(tag) {
            mask[row >> 6] &= !(1 << (row & 63));
        }
    }
    mask.iter().any(|&word| word != 0)
}
/// The rows of `given` that a stored key test has not let through and cannot refuse for sure.
#[must_use]
pub fn undecided_rows(
    nrow: usize,
    given: &[u64],
    passed: &[u64],
    overflow: &[u64],
    known: bool,
    rootless: bool,
) -> Vec<u32> {
    let undecided = |row: &usize| {
        bit(given, *row) && !bit(passed, *row) && (!known || rootless || (!overflow.is_empty() && bit(overflow, *row)))
    };
    (0..nrow).filter(undecided).map(|row| row as u32).collect()
}
/// The codes that pass: those in `lut`, or the others.
pub fn codes_from_bits(lut: &[u64], negate: bool, pass: &mut [bool]) {
    for (code, slot) in pass.iter_mut().enumerate() {
        *slot = bit(lut, code) != negate;
    }
}
/// Takes the rows out of `rows` whose text does not pass. A row of `overflow` stays, its text is not known here. False when no row is left.
pub fn keep_codes(rows: &mut [u64], overflow: &[u64], isnull: &[u8], codes: &[u32], pass: &[bool]) -> bool {
    let mut left = false;
    for (row, &code) in codes.iter().enumerate() {
        if !bit(rows, row) {
            continue;
        }
        let unknown = !overflow.is_empty() && bit(overflow, row);
        if unknown || (isnull.get(row).is_none_or(|&null| null == 0) && pass[code as usize]) {
            left = true;
        } else {
            rows[row >> 6] &= !(1 << (row & 63));
        }
    }
    left
}
pub fn nulls_from_valid(valid: &[u64], isnull: &mut [bool]) {
    for (row, slot) in isnull.iter_mut().enumerate() {
        *slot = !bit(valid, row);
    }
}
pub fn valid_from_nulls(isnull: &[bool], valid: &mut [u64]) {
    valid.fill(0);
    for (row, _) in isnull.iter().enumerate().filter(|&(_, &null)| !null) {
        valid[row >> 6] |= 1 << (row & 63);
    }
}
/// The first `n` bits.
#[must_use]
pub fn first_rows(n: usize) -> [u64; SIFT_VEC_WORDS] {
    core::array::from_fn(|word| match n.saturating_sub(word * 64) {
        0 => 0,
        rows @ 1..64 => (1 << rows) - 1,
        _ => u64::MAX,
    })
}
/// The rows `off..off + n` of a hybrid batch that a fold takes: the live ones, and those of `maybe` that `recheck` accepts.
#[must_use]
pub fn fold_mask(
    off: usize,
    n: usize,
    live: &[u64],
    maybe: Option<(&[u64], &[u64], &mut dyn FnMut(u64) -> bool)>,
) -> [u64; SIFT_VEC_WORDS] {
    debug_assert!(off % SIFT_VEC_LEN == 0 && n <= SIFT_VEC_LEN);
    let mut mask = first_rows(n);
    for (word, &live) in mask.iter_mut().zip(&live[off / 64..]) {
        *word &= live;
    }
    if let Some((maybe, tags, recheck)) = maybe {
        for row in 0..n {
            if bit(maybe, off + row) && recheck(tags[off + row]) {
                mask[row >> 6] |= 1 << (row & 63);
            }
        }
    }
    mask
}
/// The pages of sorted row addresses, each with a bit for every offset.
#[must_use]
pub fn page_masks(rows: &[(u32, u16)], words: usize) -> impl Iterator<Item = (u32, Vec<u64>)> + '_ {
    rows.chunk_by(|a, b| a.0 == b.0).map(move |page| {
        let mut mask = vec![0u64; words];
        for &(_, offset) in page {
            let at = usize::from(offset.saturating_sub(1));
            if let Some(word) = mask.get_mut(at >> 6) {
                *word |= 1 << (at & 63);
            }
        }
        (page[0].0, mask)
    })
}
