//! Safe slice-based bit-scatter, bit-gather, and bit-compaction helpers with
//! exact semantic parity with `src/core/f2/bitscatter.h` and `src/core/f2/bitscatter.c`.
//!
//! Given a validity bitmap `valid_bits` over `nrows` rows and a dense result bitmap
//! `dense_bits` computed over only the valid rows, [`scatter_valid`] places bit
//! `rank(r)` of `dense_bits` at bit `r` of `row_bits` when row `r` is valid (and `0`
//! otherwise), clearing all bits `>= nrows`. [`gather_valid`] is its exact inverse.

use sift_abi::bits::words_for;
use sift_host::SiftError;

fn invalid_param(msg: &'static str) -> SiftError {
    SiftError::InvalidParam {
        msg: msg.to_owned(),
    }
}

/// Bitmask for the final 64-bit word of an `nrows`-bit bitmap
/// (exact parity with `last_mask` in `src/core/f2/bitscatter.c`).
#[inline]
pub const fn last_word_mask(nrows: usize) -> u64 {
    let rem = nrows & 63;
    if rem != 0 {
        (1u64 << rem) - 1
    } else {
        u64::MAX
    }
}

/// Reads 64 consecutive bits from `dense` starting at bit offset `k`, zero-filling
/// past the end of `dense` safely (no trailing guard word required).
#[inline]
fn bits_from(dense: &[u64], k: usize) -> u64 {
    let word = k >> 6;
    let shift = k & 63;
    let lo = dense.get(word).copied().unwrap_or(0) >> shift;
    if shift != 0 {
        let hi = dense.get(word + 1).copied().unwrap_or(0) << (64 - shift);
        lo | hi
    } else {
        lo
    }
}

/// Counts set bits in `valid_bits[0..nrows)`, ignoring bits `>= nrows`.
pub fn count_valid(valid_bits: &[u64], nrows: usize) -> Result<usize, SiftError> {
    let nwords = words_for(nrows);
    if valid_bits.len() < nwords {
        return Err(invalid_param("valid_bits slice too short for nrows"));
    }
    if nwords == 0 {
        return Ok(0);
    }
    let last = last_word_mask(nrows);
    let mut total = 0usize;
    for (w, &word) in valid_bits.iter().take(nwords).enumerate() {
        let v = if w + 1 == nwords { word & last } else { word };
        total += v.count_ones() as usize;
    }
    Ok(total)
}

/// Zeroes all bits at indices `>= nrows` in the final word of `bits`.
pub fn mask_tail_bits(bits: &mut [u64], nrows: usize) -> Result<(), SiftError> {
    let nwords = words_for(nrows);
    if bits.len() < nwords {
        return Err(invalid_param("bitmap slice too short for nrows"));
    }
    if nwords > 0 {
        bits[nwords - 1] &= last_word_mask(nrows);
    }
    Ok(())
}

/// Spreads `dense_bits` (indexed by valid-row rank) into `row_bits` (indexed by row
/// `0..nrows`), matching `sift_bits_scatter_valid` bit-for-bit.
///
/// - Bits `>= nrows` in `valid_bits` are ignored.
/// - Bits `>= nrows` in the last written word of `row_bits` are cleared to `0`.
/// - Returns the total number of valid rows scattered.
pub fn scatter_valid(
    row_bits: &mut [u64],
    dense_bits: &[u64],
    valid_bits: &[u64],
    nrows: usize,
) -> Result<usize, SiftError> {
    let nwords = words_for(nrows);
    if row_bits.len() < nwords || valid_bits.len() < nwords {
        return Err(invalid_param(
            "row_bits or valid_bits slice too short for nrows",
        ));
    }
    let total_valid = count_valid(valid_bits, nrows)?;
    if dense_bits.len() < words_for(total_valid) {
        return Err(invalid_param(
            "dense_bits slice too short for valid row count",
        ));
    }
    if nwords == 0 {
        return Ok(0);
    }

    let last = last_word_mask(nrows);
    let mut k = 0usize;
    for w in 0..nwords {
        let mut v = valid_bits[w];
        if w + 1 == nwords {
            v &= last;
        }
        let row = if v == 0 {
            0
        } else if v == u64::MAX {
            let out = bits_from(dense_bits, k);
            k += 64;
            out
        } else {
            let mut acc = 0u64;
            while v != 0 {
                let bit = (dense_bits[k >> 6] >> (k & 63)) & 1;
                acc |= bit << v.trailing_zeros();
                k += 1;
                v &= v - 1;
            }
            acc
        };
        row_bits[w] = row;
    }
    debug_assert_eq!(k, total_valid);
    Ok(k)
}

/// Compacts bits of `row_bits` at positions where `valid_bits` is set into `dense_bits`
/// (the exact inverse of [`scatter_valid`]).
///
/// - Zeroes all `words_for(total_valid)` words of `dense_bits` before writing.
/// - Bits `>= nrows` in `row_bits` and `valid_bits` are ignored.
/// - Returns the total number of valid bits gathered.
pub fn gather_valid(
    dense_bits: &mut [u64],
    row_bits: &[u64],
    valid_bits: &[u64],
    nrows: usize,
) -> Result<usize, SiftError> {
    let nwords = words_for(nrows);
    if row_bits.len() < nwords || valid_bits.len() < nwords {
        return Err(invalid_param(
            "row_bits or valid_bits slice too short for nrows",
        ));
    }
    let total_valid = count_valid(valid_bits, nrows)?;
    let dense_words = words_for(total_valid);
    if dense_bits.len() < dense_words {
        return Err(invalid_param(
            "dense_bits slice too short for valid row count",
        ));
    }
    dense_bits[..dense_words].fill(0);
    if nwords == 0 || total_valid == 0 {
        return Ok(0);
    }

    let last = last_word_mask(nrows);
    let mut k = 0usize;
    for w in 0..nwords {
        let mut v = valid_bits[w];
        if w + 1 == nwords {
            v &= last;
        }
        let r = row_bits[w];
        if v == 0 {
            continue;
        }
        if v == u64::MAX {
            let dw = k >> 6;
            let shift = k & 63;
            dense_bits[dw] |= r << shift;
            if shift != 0 {
                dense_bits[dw + 1] |= r >> (64 - shift);
            }
            k += 64;
        } else {
            while v != 0 {
                let tz = v.trailing_zeros();
                let bit = (r >> tz) & 1;
                dense_bits[k >> 6] |= bit << (k & 63);
                k += 1;
                v &= v - 1;
            }
        }
    }
    debug_assert_eq!(k, total_valid);
    Ok(k)
}

#[inline]
fn for_each_set_bit(
    valid_bits: &[u64],
    nrows: usize,
    short_msg: &'static str,
    mut f: impl FnMut(usize),
) -> Result<(), SiftError> {
    let nwords = words_for(nrows);
    if valid_bits.len() < nwords {
        return Err(invalid_param(short_msg));
    }
    if nwords == 0 {
        return Ok(());
    }
    let last = last_word_mask(nrows);
    for (w, &word) in valid_bits.iter().take(nwords).enumerate() {
        let mut v = if w + 1 == nwords { word & last } else { word };
        let base = w * 64;
        while v != 0 {
            f(base + v.trailing_zeros() as usize);
            v &= v - 1;
        }
    }
    Ok(())
}

/// Appends the ascending row indices (`0..nrows`) of set bits in `valid_bits` to `out`.
/// Returns the number of indices appended.
pub fn compact_indices(
    valid_bits: &[u64],
    nrows: usize,
    out: &mut Vec<u32>,
) -> Result<usize, SiftError> {
    if nrows > u32::MAX as usize {
        return Err(invalid_param("nrows exceeds u32::MAX"));
    }
    let start_len = out.len();
    for_each_set_bit(
        valid_bits,
        nrows,
        "valid_bits slice too short for nrows",
        |idx| {
            out.push(idx as u32);
        },
    )?;
    Ok(out.len() - start_len)
}

/// Appends elements `src[r]` whose bit `r` is set in `valid_bits` to `out`.
/// Returns the number of elements appended.
pub fn compact_slice<T: Copy>(
    src: &[T],
    valid_bits: &[u64],
    out: &mut Vec<T>,
) -> Result<usize, SiftError> {
    let start_len = out.len();
    for_each_set_bit(
        valid_bits,
        src.len(),
        "valid_bits slice too short for src.len()",
        |idx| out.push(src[idx]),
    )?;
    Ok(out.len() - start_len)
}
