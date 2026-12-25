//! ClickHouse-style geometric size-ratio tiered L2 compaction selector,
//! L0 pressure diagnostics, and due-work scoring matching
//! `src/col/f2/compact/{tiered.c,plan_due.c}`.

use sift_f2_manifest::{
    SIFT_PART_EXT_REMOTE, SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_HOT_ACTIVE, SiftPartDesc,
    SiftPartitionEntry,
};
use sift_f2_part::packed::SIFT_COMPACT_FLOOR_BYTES;
use sift_f2_tier::{PartMeta as TierPartMeta, TierClass, TierPolicy, classify_tier};
use sift_f2_wire::tags::SIFT_PART_FLAG_TIME_COLD;

use crate::epoch::CompactCut;

pub const SIFT_COMPACT_FANOUT: u32 = 4;
pub const SIFT_COMPACT_SMALL_MIN: usize = 2;
pub const SIFT_COMPACT_STRAY_BYTES: u64 = SIFT_COMPACT_FLOOR_BYTES / 16;
pub const SIFT_HYBRID_PART_TARGET_BYTES: u64 = 128 << 20;
pub const SIFT_HYBRID_PART_MAX_BYTES: u64 = 512 << 20;
pub const SIFT_L2_TARGET_PARTS: usize = 2;
pub const SIFT_TIERED_SIZE_RATIO: u64 = 4;
pub const SIFT_TIERED_MIN_PARTS: usize = 6;
pub const SIFT_TIERED_MAX_PARTS: usize = 8;

pub const SIFT_COMPACT_L0_FANOUT: u32 = 6;
pub const SIFT_COMPACT_L0_BYTES: u64 = 4 << 20;
pub const SIFT_COMPACT_L0_SHARE: u64 = 4;
pub const SIFT_COMPACT_L0_MAX: u32 = 4 * SIFT_COMPACT_L0_FANOUT;
pub const SIFT_MAX_PART_LEVEL: u8 = 2;
pub const SIFT_COMPACT_L2_SHARE: u64 = 8;
pub const SIFT_COMPACT_L2_BG_SHARE: u64 = 4;
pub const SIFT_COMPACT_L2_DEAD_BYTES: u64 = 4 << 20;
pub const SIFT_COMPACT_L1_MAX: u32 = 3;
pub const SIFT_L0_TO_L1_DIRECT_ROWS: u64 = 1024;
pub const SIFT_HOT_WINDOW_DAYS: i64 = 30;
pub const DEFAULT_DEAD_REWRITE_PCT: u64 = 10;

/// Per-partition vs aggregate L0 pressure diagnostics (`SiftCompactL0Pressure`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct L0Pressure {
    pub total_l0: u64,
    pub npartitions: u32,
    pub max_part_l0: u32,
    pub partitions_with_pair: u32,
    pub target_part_id: u64,
    pub aggregate_crowded: bool,
    pub partition_pressured: bool,
}

#[inline]
pub const fn part_is_cold(part: &SiftPartDesc) -> bool {
    (part.flags & (SIFT_PART_FLAG_TIME_COLD as u16)) != 0
}

#[inline]
pub const fn part_plannable(part: &SiftPartDesc, level: u8, cold: bool) -> bool {
    part.level == level
        && (part.ext_flags & SIFT_PART_EXT_REMOTE) == 0
        && part_is_cold(part) == cold
}

/// Evaluates whether a local part is cold/tier-eligible under a [`TierPolicy`]
/// (`sift-f2-tier` cold-part awareness so compaction avoids rewriting parts headed to object storage).
pub fn classify_part_tier(
    part: &SiftPartDesc,
    part_id: u32,
    policy: &TierPolicy,
    slot: usize,
    now_us: i64,
    time_unit: i64,
) -> TierClass {
    let has_t = sift_f2_manifest::part_has_time(part, slot);
    let meta = TierPartMeta {
        part_gen: part.part_gen,
        part_id,
        level: part.level,
        flags: u32::from(part.flags),
        ext_flags: part.ext_flags,
        has_dv: part.dv_blk != u32::MAX,
        has_local_header: part.header_blk != u32::MAX,
        has_time: has_t,
        time_min: if has_t { part.time_min[slot] } else { i64::MAX },
        time_max: if has_t { part.time_max[slot] } else { i64::MIN },
        max_xid: part.max_xid,
        byte_len: part.nbytes,
        recent_hits: 0,
    };
    classify_tier(&meta, policy, now_us, time_unit)
}

/// Bounded O(N log N) geometric size-ratio tiered selector for L2 parts (`sift_compact_pick_tiered`).
///
/// Sorts candidates under `SIFT_HYBRID_PART_MAX_BYTES` by byte size and sweeps a window of
/// `[SIFT_TIERED_MIN_PARTS..=SIFT_TIERED_MAX_PARTS]` comparable-sized parts fitting
/// `min(budget, 512 MiB)`, maximizing read-amp reduction per byte written `(k - 1) / sum`.
pub fn pick_tiered(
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
    items.sort_by_key(|&(_, nb)| nb);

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
        while e < n && e - s < SIFT_TIERED_MAX_PARTS {
            let nb = items[e].1;
            if e > s
                && (sum.saturating_add(nb) > cap
                    || nb > min_b.saturating_mul(SIFT_TIERED_SIZE_RATIO))
            {
                break;
            }
            sum = sum.saturating_add(nb);
            e += 1;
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

/// Evaluates whether total L0 count across `npartitions` is crowded (`sift_compact_l0_crowded_count`).
#[inline]
pub const fn l0_crowded_count(l0: u64, npartitions: u32) -> bool {
    let double_parts = 2u64.saturating_mul(npartitions as u64);
    let floor = SIFT_COMPACT_L0_MAX as u64;
    let limit = if double_parts > floor {
        double_parts
    } else {
        floor
    };
    l0 >= limit
}

/// Evaluates relation-wide L0 crowding across partition directory entries (`sift_compact_l0_crowded`).
pub fn l0_crowded(entries: &[SiftPartitionEntry]) -> bool {
    let total: u64 = entries.iter().map(|e| u64::from(e.l0_count)).sum();
    l0_crowded_count(total, entries.len() as u32)
}

/// Computes per-partition vs aggregate L0 pressure and picks the highest-priority target
/// partition under crowding (`sift_compact_l0_pressure`).
pub fn l0_pressure(entries: &[SiftPartitionEntry]) -> L0Pressure {
    let mut p = L0Pressure {
        npartitions: entries.len() as u32,
        ..L0Pressure::default()
    };
    let mut best: Option<&SiftPartitionEntry> = None;
    for e in entries {
        p.total_l0 = p.total_l0.saturating_add(u64::from(e.l0_count));
        if u32::from(e.l0_count) > p.max_part_l0 {
            p.max_part_l0 = u32::from(e.l0_count);
        }
        if e.l0_count < 2 {
            continue;
        }
        p.partitions_with_pair += 1;
        let is_better = match best {
            None => true,
            Some(b) => {
                e.l0_count > b.l0_count
                    || (e.l0_count == b.l0_count
                        && (e.total_bytes < b.total_bytes
                            || (e.total_bytes == b.total_bytes && e.nparts > b.nparts)))
            }
        };
        if is_better {
            best = Some(e);
        }
    }
    p.partition_pressured = p.max_part_l0 >= SIFT_COMPACT_L0_FANOUT;
    p.aggregate_crowded = l0_crowded_count(p.total_l0, p.npartitions);
    if p.aggregate_crowded
        && let Some(b) = best
    {
        p.target_part_id = b.part_id;
    }
    p
}

/// Target partition ID selected to relieve L0 pressure (`sift_compact_pressure_target`).
#[inline]
pub fn pressure_target(entries: &[SiftPartitionEntry]) -> u64 {
    l0_pressure(entries).target_part_id
}

/// Effective L1 merge threshold (`sift_compact_l1_threshold`).
#[inline]
pub const fn l1_threshold() -> u32 {
    if SIFT_COMPACT_FANOUT < SIFT_COMPACT_L1_MAX {
        SIFT_COMPACT_FANOUT
    } else {
        SIFT_COMPACT_L1_MAX
    }
}

/// Returns `true` when L1 part count reaches threshold (`sift_compact_l1_due`).
#[inline]
pub const fn l1_due(count: u32) -> bool {
    count >= l1_threshold()
}

/// Returns `true` when dead ratio `dead / rows` meets or exceeds `scale` (`sift_compact_dead_due`).
#[inline]
pub fn dead_due(dead: u64, rows: u64, scale: f64) -> bool {
    dead > 0 && rows > 0 && (dead as f64) / (rows as f64) >= scale
}

/// Returns `true` when an L0 part is due for dead-row rewrite (`sift_compact_dead_l0`).
#[inline]
pub fn dead_l0(part: &SiftPartDesc, scale: f64) -> bool {
    part_plannable(part, 0, part_is_cold(part)) && dead_due(part.ndead, part.nrows, scale)
}

/// Returns `true` when L0 parts are due for compaction (`sift_compact_l0_due`).
pub fn l0_due(count: u32, bytes: u64, settled: u64, crowded: bool, threshold: u32) -> bool {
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

/// Returns `true` if every part in `gens` is an L0 part (and optionally dead) and not a join group.
pub fn group_is_l0(
    parts: &[SiftPartDesc],
    gens: &[u64],
    is_join: bool,
    dead_only: bool,
    scale: f64,
) -> bool {
    if is_join {
        return false;
    }
    for &g in gens {
        if let Some(p) = parts.iter().find(|p| p.part_gen == g)
            && (p.level != 0 || (dead_only && !dead_l0(p, scale)))
        {
            return false;
        }
    }
    true
}

/// Returns `true` when a planned group drains the partition's L0 pressure (`sift_compact_drains_l0`).
pub fn group_drains_l0(
    parts: &[SiftPartDesc],
    gens: &[u64],
    is_join: bool,
    l0_count: u32,
    keep_dead: bool,
    scale: f64,
) -> bool {
    let dead_only = l0_count < SIFT_COMPACT_L0_FANOUT;
    if dead_only && (l0_count != 1 || keep_dead) {
        return false;
    }
    group_is_l0(parts, gens, is_join, dead_only, scale)
}

/// Fast directory-only filter checking whether a LIGHT compaction may have work
/// (`sift_compact_light_maybe`).
pub fn light_maybe(e: &SiftPartitionEntry, cut: &CompactCut, keep_dead: bool) -> bool {
    let l1 = if e.has_l1_count() {
        e.l1_count()
    } else {
        e.nparts.saturating_sub(u32::from(e.l0_count))
    };
    let small = if e.has_l1_count() {
        e.small_l1_count()
    } else {
        l1
    };
    if e.l0_count == 0 && l1 == 0 {
        return false;
    }
    (e.l0_count > 0 && l0_due(u32::from(e.l0_count), e.total_bytes, 0, true, 0))
        || l1_due(l1)
        || (small as usize) >= SIFT_COMPACT_SMALL_MIN
        || (!keep_dead && e.total_dead > 0)
        || (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0
        || (cut.tier && cut.at != i64::MIN && (e.flags & SIFT_PARTENTRY_HOT_ACTIVE) != 0)
        || (l1 > 0 && cut.has_epochs())
}

/// Scores a partition's compaction urgency for maintenance scheduling (higher = more urgent).
pub fn due_score(e: &SiftPartitionEntry, crowded: bool) -> u64 {
    let mut score = 0u64;
    let l0 = u32::from(e.l0_count);
    if l0 >= SIFT_COMPACT_L0_MAX {
        score = score.saturating_add(10_000 + u64::from(l0) * 100);
    } else if l0 >= SIFT_COMPACT_L0_FANOUT || (crowded && l0 >= 2) {
        score = score.saturating_add(1_000 + u64::from(l0) * 50);
    }
    let l1 = if e.has_l1_count() {
        e.l1_count()
    } else {
        e.nparts.saturating_sub(l0)
    };
    if l1_due(l1) {
        score = score.saturating_add(500 + u64::from(l1) * 40);
    }
    if e.total_rows > 0 && e.total_dead > 0 {
        let dead_pct = e.total_dead.saturating_mul(100) / e.total_rows;
        if dead_pct >= DEFAULT_DEAD_REWRITE_PCT {
            score = score.saturating_add(200 + dead_pct * 5);
        }
    }
    if (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
        score = score.saturating_add(150);
    }
    score
}
