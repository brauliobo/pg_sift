//! Safe Rust algorithms for `src/col/f2/order.c` (`key_order = 'auto'`) and
//! `src/col/f2/choices.c` (`sift.index_choices`).

use std::collections::HashSet;

pub const F2_AUTO_SAMPLE: u32 = 4096;
pub const F2_AUTO_MIN_SAMPLE: u32 = 64;
pub const F2_AUTO_ROWS_PER_ENTITY: f64 = 4.0;

pub const ENC_SLOTS: usize = 27;
pub const SIFT_ENC_MASK: u16 = 0x00FF;

pub const SIFT_TIER_HOT_L0: u32 = 1;
pub const SIFT_TIER_WARM_L1: u32 = 2;
pub const SIFT_TIER_COLD_L2: u32 = 3;

/// Metadata for one candidate `key_order = 'auto'` column.
#[derive(Clone, Debug, Default)]
pub struct AutoOrderCand {
    pub hatt: i16,
    pub is_time: bool,
    pub is_entity: bool,
    pub is_fk: bool,
    pub is_unique: bool,
    pub nn: u32,
    pub seen: HashSet<i64>,
}

impl AutoOrderCand {
    /// Notes one non-null integer/date/timestamp sample value.
    #[inline]
    pub fn note(&mut self, v: i64) {
        self.nn = self.nn.saturating_add(1);
        self.seen.insert(v);
    }

    /// Number of distinct non-null values observed.
    #[inline]
    pub fn ndv(&self) -> u32 {
        self.seen.len() as u32
    }
}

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

impl AutoOrderCand {
    /// Converts this sampled candidate into a summary record for [`pick_auto_order_summary`].
    #[inline]
    pub fn to_summary(&self) -> AutoCandSummary {
        AutoCandSummary {
            is_time: self.is_time,
            is_entity: self.is_entity,
            is_fk: self.is_fk,
            is_unique: self.is_unique,
            nn: self.nn,
            ndv: self.ndv(),
        }
    }
}

/// Picks `(entity_idx, time_idx)` from sampled candidates.
pub fn pick_auto_order(cands: &[AutoOrderCand], rows: u32, catalog_only: bool) -> (i32, i32) {
    let summaries: Vec<AutoCandSummary> = cands.iter().map(AutoOrderCand::to_summary).collect();
    pick_auto_order_summary(&summaries, rows, catalog_only)
}

/// Picks the best entity column index from `cands`, or `-1` if none qualifies.
#[inline]
pub fn pick_auto_entity(cands: &[AutoOrderCand], rows: u32, catalog_only: bool) -> i32 {
    pick_auto_order(cands, rows, catalog_only).0
}

/// Picks the first qualifying time column index from `cands`, or `-1` if none qualifies.
#[inline]
pub fn pick_auto_time(cands: &[AutoOrderCand], rows: u32, catalog_only: bool) -> i32 {
    pick_auto_order(cands, rows, catalog_only).1
}

/// Maps a chunk encoding code (`enc & SIFT_ENC_MASK`) to its human-readable label.
pub const fn encoding_label_str(enc: u16) -> &'static str {
    const NAMES: [&str; ENC_SLOTS] = [
        "unknown",
        "tid_delta",
        "frame_of_reference",
        "delta",
        "constant",
        "dictionary",
        "string_inline",
        "float_raw",
        "list_lengths",
        "all_null",
        "bool_bits",
        "numeric64",
        "numeric128",
        "uuid16",
        "interval16",
        "run_length",
        "alp",
        "scale",
        "string_view",
        "tid_block",
        "float_byte_split",
        "fsst",
        "string_block",
        "fixed16",
        "key_present",
        "alp_rd",
        "string_promoted",
    ];
    let e = (enc & SIFT_ENC_MASK) as usize;
    if e < NAMES.len() { NAMES[e] } else { "unknown" }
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
    out_enc: &mut [u16],
    out_cnt: &mut [u64],
) -> usize {
    let limit = k.min(out_enc.len()).min(out_cnt.len());
    let mut used = [false; ENC_SLOTS];
    let n = counts.len().min(ENC_SLOTS);
    let mut shown = 0usize;
    while shown < limit {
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
        out_enc[shown] = b as u16;
        out_cnt[shown] = counts[b];
        shown += 1;
    }
    shown
}
