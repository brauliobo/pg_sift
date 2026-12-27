//! Safe Rust vector/bitmap filling helpers for `src/col/f2/agg/scan_fill.c`.

use crate::scan::sink_pull::{SIFT_COLTAG_NUMBER, SIFT_COLTAG_UNSURE};

/// Returns `true` if any bool in `isnull` is `true` (`scan_fill.c:any_null`).
#[inline]
pub fn any_null_slice(isnull: &[bool]) -> bool {
    isnull.contains(&true)
}

/// Packs validity bits (`!isnull[i]`) into `valid_out` and, when `is_numeric` is true,
/// packs NaN bits (`isnull[i] && tag[i] == SIFT_COLTAG_UNSURE`) into `nan_out`.
///
/// Returns `(has_valid_bits, has_nans, invalid_number_tag_seen)`.
pub fn pack_valid_and_nan_bits(
    isnull: &[bool],
    tags: Option<&[u8]>,
    is_numeric: bool,
    valid_out: &mut [u64],
    nan_out: &mut [u64],
) -> (bool, bool, bool) {
    let valid_bits = any_null_slice(isnull);
    if !valid_bits {
        return (false, false, false);
    }
    valid_out.fill(0);
    for (i, &nl) in isnull.iter().enumerate() {
        if !nl {
            valid_out[i >> 6] |= 1u64 << (i & 63);
        }
    }
    let mut nans = false;
    let mut bad_num = false;
    if is_numeric && let Some(ts) = tags {
        nan_out.fill(0);
        for (i, (&nl, &tag)) in isnull.iter().zip(ts.iter()).enumerate() {
            if nl && tag == SIFT_COLTAG_NUMBER {
                bad_num = true;
            }
            if nl && tag == SIFT_COLTAG_UNSURE {
                nan_out[i >> 6] |= 1u64 << (i & 63);
                nans = true;
            }
        }
    }
    (true, nans, bad_num)
}

/// Computes key-presence `0`/`1` values (`scan_fill.c:fill_presence`).
pub fn fill_key_presence_i64(
    keyp: Option<&[bool]>,
    isnull: &[bool],
    tags: Option<&[u8]>,
    tag_none: u8,
    out: &mut [i64],
) {
    if let Some(kp) = keyp {
        for (dst, &k) in out.iter_mut().zip(kp.iter()) {
            *dst = i64::from(k);
        }
        return;
    }
    for (i, dst) in out.iter_mut().enumerate().take(isnull.len()) {
        let nl = isnull[i];
        let tag = tags.and_then(|t| t.get(i).copied()).unwrap_or(0);
        let present = !nl || (tag != 0 && tag != tag_none);
        *dst = i64::from(present);
    }
}

/// Widens `f32` BM25 scores into `f64` output slice (`scan_fill.c:sift_f2_agg_fill_score`).
#[inline]
pub fn widen_scores_f32_to_f64(scores: &[f32], out: &mut [f64]) {
    for (dst, &src) in out.iter_mut().zip(scores.iter()) {
        *dst = f64::from(src);
    }
}

/// Counts total set bits across `n` rows in `mask` (`scan_fill.c:mask_count`, `count_rereads`).
#[inline]
pub fn popcount_mask_rows(mask: &[u64], n: usize) -> u64 {
    let words = n.div_ceil(64).min(mask.len());
    mask[..words]
        .iter()
        .map(|&w| u64::from(w.count_ones()))
        .sum()
}

/// Clears `gone` bits from `mask` across `n` rows and returns the remaining active row count
/// (`scan_fill.c:sift_f2_agg_pipe_raises`).
#[inline]
pub fn mask_andnot_popcount(mask: &mut [u64], gone: &[u64], n: usize) -> u32 {
    let words = n.div_ceil(64).min(mask.len()).min(gone.len());
    let mut left = 0u32;
    for w in 0..words {
        mask[w] &= !gone[w];
        left += mask[w].count_ones();
    }
    left
}
