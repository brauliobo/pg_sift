//! Time-series fast path (`TSeriesFastEngine`) combining `date_bin` / `BinSpan`
//! vectorized timestamp bucketing with sorted-stream aggregation (`src/agg/tseries_fast.c`).

use sift_agg_group::AggCallSpec;
use sift_host::{Host, SiftError};

use crate::explain::ExplainReport;
use crate::stats::ScanStats;
use crate::step::{ChildId, PollEngine, StepAction, TupleBatch};
use crate::stream::{SiftStreamEngine, SiftStreamSpec, StreamKeyBin};
pub use crate::win::datebin::{
    DATEBIN_MONTH_STRIDE, DateBin, DateBinStatus, NumAvgExact, datebin_row, numavg_exact,
    ts_is_finite,
};

/// Control-flow-inverted time-series aggregation fast path (`Sift Time-Series Fast`).
#[derive(Debug)]
pub struct TSeriesFastEngine {
    inner: SiftStreamEngine,
    date_bin: DateBin,
}

impl TSeriesFastEngine {
    pub fn new(
        child_id: ChildId,
        ts_col: usize,
        extra_key_cols: &[usize],
        date_bin: DateBin,
        aggs: Vec<AggCallSpec>,
    ) -> Self {
        let mut key_cols = Vec::with_capacity(1 + extra_key_cols.len());
        key_cols.push(ts_col);
        key_cols.extend_from_slice(extra_key_cols);
        let spec = SiftStreamSpec::new(child_id, key_cols, aggs).with_bins(vec![StreamKeyBin {
            key_pos: 0,
            date_bin,
        }]);
        Self {
            inner: SiftStreamEngine::new(spec),
            date_bin,
        }
    }

    #[inline]
    pub const fn date_bin(&self) -> DateBin {
        self.date_bin
    }

    #[inline]
    pub const fn stats(&self) -> &ScanStats {
        self.inner.stats()
    }

    pub fn explain(&self, analyze: bool) -> ExplainReport {
        let mut r = ExplainReport::new("Sift Time-Series Fast");
        r.prop("Stride (us)", self.date_bin.stride_us.to_string());
        r.add_scan_stats(self.inner.stats(), analyze);
        r
    }
}

impl PollEngine for TSeriesFastEngine {
    fn step<H: Host>(&mut self, host: &H) -> Result<StepAction, SiftError> {
        self.inner.step(host)
    }

    fn push_child_batch(&mut self, child_id: ChildId, batch: TupleBatch) -> Result<(), SiftError> {
        self.inner.push_child_batch(child_id, batch)
    }
}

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

/// Packs a batch when one or more participating columns contain NULLs.
#[allow(clippy::too_many_arguments)]
pub fn tseries_pack_null_aware(
    active: &[u64],
    count_nulls: &[&[bool]],
    sum_vals: &[&[i64]],
    sum_nulls: &[&[bool]],
    key_vals: &[&[i64]],
    key_nulls: &[&[bool]],
    sum_out: &mut [&mut [u64]],
    key_out: &mut [&mut [u64]],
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
