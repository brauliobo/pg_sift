//! Safe Rust stratified part sampling and leaf cardinality folding helpers
//! (`src/col/f2/agg/card.c`).

/// One stratum representative chosen by [`choose_stratified_parts`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct StratifiedPartPick {
    pub part_seq: u32,
    pub parts_in_stratum: u32,
    pub rows: u64,
    pub min_granules: u64,
}

#[inline]
const fn min_granules(rows: u64, granule_rows: u64) -> u64 {
    if granule_rows == 0 {
        return 0;
    }
    rows.div_ceil(granule_rows)
}

/// Divides `part_nrows` into `min(part_nrows.len(), max_samples)` contiguous strata,
/// picking the midpoint part of each stratum and summing stratum `rows` & `min_granules`.
pub fn choose_stratified_parts(
    part_nrows: &[u64],
    max_samples: usize,
    granule_rows: u64,
    out: &mut [StratifiedPartPick],
) -> usize {
    let total = part_nrows.len();
    let n = total.min(max_samples).min(out.len());
    if n == 0 {
        return 0;
    }
    for slot in out.iter_mut().take(n) {
        *slot = StratifiedPartPick::default();
    }
    let mut stratum = 0usize;
    for (seq, &nrows) in part_nrows.iter().enumerate() {
        let lo = (stratum * total) / n;
        let hi = ((stratum + 1) * total) / n;
        let p = &mut out[stratum];
        p.parts_in_stratum = (hi - lo) as u32;
        p.rows = p.rows.saturating_add(nrows);
        p.min_granules = p
            .min_granules
            .saturating_add(min_granules(nrows, granule_rows));
        if seq == lo + (hi - lo) / 2 {
            p.part_seq = seq as u32;
        }
        if seq + 1 == hi {
            stratum += 1;
        }
    }
    n
}

/// Scales sampled `null_rows` and `key_rows` to `total_rows`, clamping to `total_rows`
/// (`card.c:fill_leaf`).
#[inline]
pub fn scale_card_leaf_counts(
    all_parts: bool,
    total_rows: u64,
    sample_rows: f64,
    null_rows: f64,
    key_rows: f64,
) -> (u64, u64) {
    let scale = if all_parts {
        1.0
    } else {
        (total_rows as f64) / sample_rows.max(1.0)
    };
    let cap = total_rows as f64;
    let scaled_null = (null_rows * scale).min(cap) as u64;
    let scaled_key = (key_rows * scale).min(cap) as u64;
    (scaled_null, scaled_key)
}

#[inline]
const fn maxalign_usize(v: usize) -> usize {
    (v + 7) & !7
}

#[derive(Debug)]
pub struct CardViewAllocSizeArgs {
    pub ncols: u32,
    pub nparts: u32,
    pub nsample: u32,
    pub view_sz: usize,
    pub colstat_sz: usize,
    pub part_sz: usize,
    pub sample_sz: usize,
    pub ptr_sz: usize,
}
/// Computes aligned byte footprint of `F2CardView` (`card.c:sift_f2_card_view_size`).
#[inline]
pub const fn card_view_alloc_size(
    CardViewAllocSizeArgs {
        ncols,
        nparts,
        nsample,
        view_sz,
        colstat_sz,
        part_sz,
        sample_sz,
        ptr_sz,
    }: CardViewAllocSizeArgs,
) -> usize {
    maxalign_usize(view_sz)
        + maxalign_usize((ncols as usize) * colstat_sz)
        + maxalign_usize((nparts as usize) * part_sz)
        + maxalign_usize((nsample as usize) * sample_sz)
        + maxalign_usize(ncols as usize)
        + maxalign_usize((ncols as usize) * ptr_sz)
}
