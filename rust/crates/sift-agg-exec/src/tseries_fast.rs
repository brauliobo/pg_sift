//! Time-series fast path (`TSeriesFastEngine`) combining `date_bin` / `BinSpan`
//! vectorized timestamp bucketing with sorted-stream aggregation (`src/agg/tseries_fast.c`).

pub use crate::win::datebin::{DateBinStatus, datebin_row};

/// Sign-bit flip mask used by parallel time-series keys (`SIFT_TS_SIGN`).
pub const TSERIES_SIGN_BIT: u64 = 1u64 << 63;
/// Sentinel word denoting a NULL parallel time-series key (`SIFT_TS_NULL_WORD`).
pub const TSERIES_NULL_WORD: u64 = u64::MAX;

/// Error reasons requiring serial fallback during parallel time-series batch packing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TSeriesPackErr {
    NullInCountedCol,
    NullInSummedCol,
    KeyCollidesWithNullWord,
}

/// Copies a window of `active` bitmap words into `dst_mask` (masking tail bits) and returns active count.
pub fn tseries_window_mask(src_act: &[u64], cnt: usize, dst_mask: &mut [u64]) -> u16 {
    let words = cnt.div_ceil(64);
    dst_mask.fill(0);
    dst_mask[..words].copy_from_slice(&src_act[..words]);
    if (cnt & 63) != 0 {
        dst_mask[words - 1] &= (1u64 << (cnt & 63)) - 1;
    }
    let mut n_act = 0u16;
    for &w in &dst_mask[..words] {
        n_act += w.count_ones() as u16;
    }
    n_act
}

/// Builds a validity bitmap `valid` from a boolean `isnull` slice.
pub fn tseries_valid_from_isnull(isnull: &[bool], valid: &mut [u64]) {
    valid.fill(0);
    for (i, &is_n) in isnull.iter().enumerate() {
        if !is_n {
            valid[i >> 6] |= 1u64 << (i & 63);
        }
    }
}

/// Extracts active row indices from `active` bitmap into `sel`.
pub fn tseries_extract_sel(active: &[u64], sel: &mut [u32]) {
    let mut idx = 0usize;
    for (w, &word) in active.iter().enumerate() {
        let mut bits = word;
        while bits != 0 {
            sel[idx] = (w * 64 + bits.trailing_zeros() as usize) as u32;
            idx += 1;
            bits &= bits - 1;
        }
    }
}

/// Packs non-null sum column values using optional selection indices `sel`.
pub fn tseries_pack_sum_nonnull(src: &[i64], sel: Option<&[u32]>, dst: &mut [u64]) {
    if let Some(s) = sel {
        for (dst_slot, &r) in dst.iter_mut().zip(s.iter()) {
            *dst_slot = src[r as usize] as u64;
        }
    } else {
        for (dst_slot, &v) in dst.iter_mut().zip(src.iter()) {
            *dst_slot = v as u64;
        }
    }
}

/// Packs non-null key column values (XORed with `TSERIES_SIGN_BIT`), returning `false`
/// if any value collides with `TSERIES_NULL_WORD`.
pub fn tseries_pack_key_nonnull(src: &[i64], sel: Option<&[u32]>, dst: &mut [u64]) -> bool {
    let mut bad = false;
    if let Some(s) = sel {
        for (dst_slot, &r) in dst.iter_mut().zip(s.iter()) {
            let word = (src[r as usize] as u64) ^ TSERIES_SIGN_BIT;
            *dst_slot = word;
            bad |= word == TSERIES_NULL_WORD;
        }
    } else {
        for (dst_slot, &v) in dst.iter_mut().zip(src.iter()) {
            let word = (v as u64) ^ TSERIES_SIGN_BIT;
            *dst_slot = word;
            bad |= word == TSERIES_NULL_WORD;
        }
    }
    !bad
}

#[derive(Debug)]
pub struct TseriesPackNullAwareArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    'a6,
    'a7,
    'a8,
    'a9,
    'a10,
    'a11,
    'a12,
    'a13,
    'a14,
> {
    pub active: &'a0 [u64],
    pub count_nulls: &'a1 [&'a2 [bool]],
    pub sum_vals: &'a3 [&'a4 [i64]],
    pub sum_nulls: &'a5 [&'a6 [bool]],
    pub key_vals: &'a7 [&'a8 [i64]],
    pub key_nulls: &'a9 [&'a10 [bool]],
    pub sum_out: &'a11 mut [&'a12 mut [u64]],
    pub key_out: &'a13 mut [&'a14 mut [u64]],
}
/// Packs a batch when one or more participating columns contain NULLs.
pub fn tseries_pack_null_aware(
    TseriesPackNullAwareArgs {
        active,
        count_nulls,
        sum_vals,
        sum_nulls,
        key_vals,
        key_nulls,
        sum_out,
        key_out,
    }: TseriesPackNullAwareArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), TSeriesPackErr> {
    let mut i = 0usize;
    for (w, &word) in active.iter().enumerate() {
        let mut bits = word;
        while bits != 0 {
            let r = w * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            for cn in count_nulls {
                if cn[r] {
                    return Err(TSeriesPackErr::NullInCountedCol);
                }
            }
            for m in 0..sum_vals.len() {
                if sum_nulls[m][r] {
                    return Err(TSeriesPackErr::NullInSummedCol);
                }
                sum_out[m][i] = sum_vals[m][r] as u64;
            }
            for j in 0..key_vals.len() {
                if key_nulls[j][r] {
                    key_out[j][i] = TSERIES_NULL_WORD;
                } else {
                    let word = (key_vals[j][r] as u64) ^ TSERIES_SIGN_BIT;
                    if word == TSERIES_NULL_WORD {
                        return Err(TSeriesPackErr::KeyCollidesWithNullWord);
                    }
                    key_out[j][i] = word;
                }
            }
            i += 1;
        }
    }
    Ok(())
}
