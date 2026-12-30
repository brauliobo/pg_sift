//! ClickHouse-style geometric size-ratio tiered L2 compaction selector,
//! L0 pressure diagnostics, and due-work scoring matching
//! `src/col/f2/compact/{tiered.c,plan_due.c}`.

use sift_f2_manifest::{SIFT_PART_EXT_REMOTE, SiftPartDesc};
use sift_f2_part::packed::SIFT_COMPACT_FLOOR_BYTES;
use sift_f2_wire::tags::SIFT_PART_FLAG_TIME_COLD;

pub const SIFT_COMPACT_FANOUT: u32 = 4;
pub const SIFT_COMPACT_SMALL_MIN: usize = 2;
pub(crate) const SIFT_COMPACT_STRAY_BYTES: u64 = SIFT_COMPACT_FLOOR_BYTES / 16;
pub(crate) const SIFT_HYBRID_PART_TARGET_BYTES: u64 = 128 << 20;
pub(crate) const SIFT_HYBRID_PART_MAX_BYTES: u64 = 512 << 20;
pub(crate) const SIFT_L2_TARGET_PARTS: usize = 2;
pub(crate) const SIFT_TIERED_SIZE_RATIO: u64 = 4;
pub(crate) const SIFT_TIERED_MIN_PARTS: usize = 6;
pub(crate) const SIFT_TIERED_MAX_PARTS: usize = 8;

pub const SIFT_COMPACT_L0_FANOUT: u32 = 6;
pub const SIFT_COMPACT_L0_BYTES: u64 = 4 << 20;
pub const SIFT_COMPACT_L0_SHARE: u64 = 4;
pub const SIFT_COMPACT_L0_MAX: u32 = 4 * SIFT_COMPACT_L0_FANOUT;
pub(crate) const SIFT_MAX_PART_LEVEL: u8 = 2;
pub(crate) const SIFT_COMPACT_L2_SHARE: u64 = 8;
pub(crate) const SIFT_COMPACT_L2_BG_SHARE: u64 = 4;
pub(crate) const SIFT_COMPACT_L2_DEAD_BYTES: u64 = 4 << 20;
pub const SIFT_COMPACT_L1_MAX: u32 = 3;
pub(crate) const DEFAULT_DEAD_REWRITE_PCT: u64 = 10;

#[inline]
pub(crate) const fn part_is_cold(part: &SiftPartDesc) -> bool {
    (part.flags & (SIFT_PART_FLAG_TIME_COLD as u16)) != 0
}

#[inline]
pub(crate) const fn part_plannable(part: &SiftPartDesc, level: u8, cold: bool) -> bool {
    part.level == level
        && (part.ext_flags & SIFT_PART_EXT_REMOTE) == 0
        && part_is_cold(part) == cold
}

/// Bounded O(N log N) geometric size-ratio tiered selector for L2 parts (`sift_compact_pick_tiered`).
///
/// Sorts candidates under `SIFT_HYBRID_PART_MAX_BYTES` by byte size and sweeps a window of
/// `[SIFT_TIERED_MIN_PARTS..=SIFT_TIERED_MAX_PARTS]` comparable-sized parts fitting
/// `min(budget, 512 MiB)`, maximizing read-amp reduction per byte written `(k - 1) / sum`.
pub(crate) fn pick_tiered(
    parts: &[SiftPartDesc],
    cand_indices: &[usize],
    budget: u64,
    taken: &mut [bool],
) -> Vec<usize> {
    let cap = budget.min(SIFT_HYBRID_PART_MAX_BYTES);
    if cand_indices.len() < SIFT_TIERED_MIN_PARTS {
        return Vec::new();
    }
    let mut items: Vec<(usize, u64)> = cand_indices
        .iter()
        .copied()
        .filter(|&i| parts[i].nbytes < SIFT_HYBRID_PART_MAX_BYTES)
        .map(|i| (i, parts[i].nbytes))
        .collect();
    if items.len() < SIFT_TIERED_MIN_PARTS {
        return Vec::new();
    }
    sift_host::sort::sort_by_key(&mut items[..], |&(_, nb)| nb);

    let n = items.len();
    let mut best: Option<(usize, usize, u64, f64)> = None;
    let mut sum = 0u64;
    let mut e = 0usize;

    for s in 0..=n - SIFT_TIERED_MIN_PARTS {
        let min_b = items[s].1.max(1);
        if e < s {
            e = s;
            sum = 0;
        }
        let e_lim = n.min(s + SIFT_TIERED_MAX_PARTS);
        for cur in e..e_lim {
            let nb = items[cur].1;
            if cur > s
                && (sum.saturating_add(nb) > cap
                    || nb > min_b.saturating_mul(SIFT_TIERED_SIZE_RATIO))
            {
                break;
            }
            sum = sum.saturating_add(nb);
            e = cur + 1;
        }
        if e - s >= SIFT_TIERED_MIN_PARTS {
            let max_b = items[e - 1].1;
            let score = ((e - s - 1) as f64) / (sum.max(1) as f64);
            if sum >= max_b.saturating_mul(2) {
                let better = match best {
                    None => true,
                    Some((_, _, best_bytes, best_score)) => {
                        score > best_score || (score == best_score && sum < best_bytes)
                    }
                };
                if better {
                    best = Some((s, e, sum, score));
                }
            }
        }
        sum = sum.saturating_sub(items[s].1);
    }

    let Some((best_s, best_e, _, _)) = best else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(best_e - best_s);
    for &(idx, _) in &items[best_s..best_e] {
        taken[idx] = true;
        out.push(idx);
    }
    out
}

/// Effective L1 merge threshold (`sift_compact_l1_threshold`).
#[inline]
pub(crate) const fn l1_threshold() -> u32 {
    if SIFT_COMPACT_FANOUT < SIFT_COMPACT_L1_MAX {
        SIFT_COMPACT_FANOUT
    } else {
        SIFT_COMPACT_L1_MAX
    }
}

/// Returns `true` when L1 part count reaches threshold (`sift_compact_l1_due`).
#[inline]
pub(crate) const fn l1_due(count: u32) -> bool {
    count >= l1_threshold()
}

/// Returns `true` when dead ratio `dead / rows` meets or exceeds `scale` (`sift_compact_dead_due`).
#[inline]
pub fn dead_due(dead: u64, rows: u64, scale: f64) -> bool {
    dead > 0 && rows > 0 && (dead as f64) / (rows as f64) >= scale
}

/// Returns `true` when L0 parts are due for compaction (`sift_compact_l0_due`).
pub(crate) fn l0_due(count: u32, bytes: u64, settled: u64, crowded: bool, threshold: u32) -> bool {
    if threshold > 0 && count >= threshold {
        return true;
    }
    count >= SIFT_COMPACT_L0_MAX
        || bytes >= SIFT_COMPACT_L0_BYTES
        || (threshold == 0
            && count >= SIFT_COMPACT_L0_FANOUT
            && bytes.saturating_mul(SIFT_COMPACT_L0_SHARE) >= settled)
        || (crowded && count >= 2)
}
