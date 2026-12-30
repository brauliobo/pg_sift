//! Safe Rust algorithms for `src/col/f2/order.c` (`key_order = 'auto'`) and
//! `src/col/f2/choices.c` (`sift.index_choices`).

pub(crate) const F2_AUTO_ROWS_PER_ENTITY: f64 = 4.0;

pub(crate) const ENC_SLOTS: usize = 27;

pub const SIFT_TIER_HOT_L0: u32 = 1;
pub const SIFT_TIER_WARM_L1: u32 = 2;
pub const SIFT_TIER_COLD_L2: u32 = 3;

/// Returns `true` if column name ends with `"_id"` and has a non-empty prefix (`len > 3`).
#[inline]
pub fn ends_in_id(name: &str) -> bool {
    name.len() > 3 && name.ends_with("_id")
}

/// Computes the block range `(start, len)` for sample slice `i` of `ranges` (`order.c:sift_col_sample_visit`).
#[inline]
pub fn sample_range_blocks(
    i: u32,
    ranges: u32,
    pages: u32,
    page_budget: u32,
    capacity: u32,
    tuples: f64,
) -> (u32, u32) {
    if ranges == 0 {
        return (0, 1);
    }
    let r = u64::from(ranges);
    let iu = u64::from(i);
    let start = (iu * u64::from(pages) / r) as u32;
    let end = ((iu + 1) * u64::from(pages) / r) as u32;
    let budget = (((iu + 1) * u64::from(page_budget) / r)
        .saturating_sub(iu * u64::from(page_budget) / r)) as u32;
    let est_pages = ((f64::from(capacity) * f64::from(pages))
        / (f64::from(ranges) * tuples.max(1.0)))
    .ceil()
    .max(1.0) as u32;
    let len = end.saturating_sub(start).min(budget).min(est_pages);
    (start, len)
}

/// Pre-aggregated candidate counts for `key_order = 'auto'` scoring.
#[derive(Copy, Clone, Debug, Default)]
pub struct AutoCandSummary {
    pub is_time: bool,
    pub is_entity: bool,
    pub is_fk: bool,
    pub is_unique: bool,
    pub nn: u32,
    pub ndv: u32,
}

/// Picks `(entity_idx, time_idx)` from pre-aggregated candidate summaries (`-1` if none).
pub fn pick_auto_order_summary(
    cands: &[AutoCandSummary],
    rows: u32,
    catalog_only: bool,
) -> (i32, i32) {
    let mut best_e: i32 = -1;
    let mut top_e = -1.0f64;
    let mut best_t: i32 = -1;
    for (i, c) in cands.iter().enumerate() {
        if c.is_time {
            if best_t < 0 && (catalog_only || (c.nn >= rows / 2 && c.ndv >= 2)) {
                best_t = i as i32;
            }
            continue;
        }
        if c.is_unique {
            continue;
        }
        let score = if catalog_only {
            if c.is_fk { 1.0 } else { -1.0 }
        } else if c.nn >= rows / 2
            && c.ndv >= 2
            && (f64::from(c.nn) / f64::from(c.ndv)) >= F2_AUTO_ROWS_PER_ENTITY
        {
            (if c.is_entity { 1_000_000.0 } else { 0.0 }) + f64::from(c.ndv)
        } else {
            -1.0
        };
        if score > top_e {
            top_e = score;
            best_e = i as i32;
        }
    }
    (if top_e >= 0.0 { best_e } else { -1 }, best_t)
}

/// Maps a part level (`0`, `1`, `>=2`) to its compression tier (`HOT_L0`, `WARM_L1`, `COLD_L2`).
#[inline]
pub const fn tier_of_level(level: u8) -> u32 {
    match level {
        0 => SIFT_TIER_HOT_L0,
        1 => SIFT_TIER_WARM_L1,
        _ => SIFT_TIER_COLD_L2,
    }
}

/// Selects up to `k` most frequent encodings from `counts` (breaking ties by lowest encoding code).
/// Writes encoding IDs to `out_enc` and counts to `out_cnt`, returning the number written.
pub fn top_k_encodings(
    counts: &[u64],
    k: usize,
    dst_enc: &mut [u16],
    dst_cnt: &mut [u64],
) -> usize {
    let limit = k.min(dst_enc.len()).min(dst_cnt.len());
    let mut used = [false; ENC_SLOTS];
    let n = counts.len().min(ENC_SLOTS);
    let mut shown = 0usize;
    for slot in 0..limit {
        let mut best: Option<usize> = None;
        for e in 0..n {
            if !used[e] && counts[e] > 0 && best.is_none_or(|b| counts[e] > counts[b]) {
                best = Some(e);
            }
        }
        let Some(b) = best else {
            break;
        };
        used[b] = true;
        dst_enc[slot] = b as u16;
        dst_cnt[slot] = counts[b];
        shown = slot + 1;
    }
    shown
}
