//! Pure tiered merge-policy and build-run grouping logic (`src/bm25/merge/merge.c`,
//! `src/bm25/build/runs.c`, `src/bm25/merge/ranges.c`).

/// Maximum segments before fallback pressure merge kicks in.
pub const SIFT_MERGE_MAX_SEGMENTS: i32 = 32;

/// Tier index of a segment of `bytes` size under `floor_bytes` and `fanin`.
#[inline]
#[must_use]
pub fn merge_tier(bytes: u64, floor_bytes: u64, fanin: i32) -> i32 {
    let mut r = bytes / floor_bytes.max(1);
    let f = fanin.max(2) as u64;
    let mut t: i32 = 0;
    while r >= f {
        r /= f;
        t += 1;
    }
    t
}

/// Returns true iff all segment byte sizes in `sizes` fall in the same merge tier.
#[must_use]
pub fn merge_same_tier(sizes: &[u64], tier_base: u64, fanin: i32) -> bool {
    if sizes.len() <= 1 {
        return true;
    }
    let t0 = merge_tier(sizes[0], tier_base, fanin);
    sizes[1..]
        .iter()
        .all(|&b| merge_tier(b, tier_base, fanin) == t0)
}

/// Counts immutable segment sizes that cannot pair with any other within `max_merge_bytes`.
#[must_use]
pub fn merge_irreducible_count(sizes: &mut [u64], max_merge_bytes: u64) -> usize {
    if max_merge_bytes == 0 || sizes.len() < 2 {
        return 0;
    }
    sizes.sort_unstable();
    let (min0, min1) = (sizes[0], sizes[1]);
    if min0 > max_merge_bytes || min1 > max_merge_bytes - min0 {
        return sizes.len();
    }
    let thresh = max_merge_bytes - min0;
    sizes.iter().filter(|&&b| b > thresh).count()
}

/// Computes `(eligible, irreducible)` counts for ascending `sorted_bytes` under `cap`.
#[must_use]
pub fn merge_reducible_counts(sorted_bytes: &[u64], cap: u64) -> (usize, usize) {
    let n = sorted_bytes.len();
    if n < 2 {
        return (0, 0);
    }
    let (b0, b1) = (sorted_bytes[0], sorted_bytes[1]);
    if b0 > cap || b1 > cap - b0 {
        return (0, n);
    }
    if cap == u64::MAX {
        return (n, 0);
    }
    let limit = cap - b0;
    let mut lo = 2usize;
    let mut hi = n;
    while lo < hi {
        let m = lo + (hi - lo) / 2;
        if sorted_bytes[m] <= limit {
            lo = m + 1;
        } else {
            hi = m;
        }
    }
    (lo, n - lo)
}

/// Maximum prefix length starting at `start` (up to `max_n`) whose byte sum stays `<= cap`.
#[must_use]
pub fn merge_window_fit(sorted_bytes: &[u64], start: usize, max_n: usize, cap: u64) -> usize {
    let mut sum = 0u64;
    let mut k = 0usize;
    while k < max_n && start + k < sorted_bytes.len() {
        let b = sorted_bytes[start + k];
        if b > cap - sum {
            break;
        }
        sum += b;
        k += 1;
    }
    k
}

/// Lightweight per-segment metadata for merge planning.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MergePlanSeg {
    pub bytes: u64,
    pub ndocs: u64,
    pub dirty: bool,
}

#[inline]
fn same_subtier(hi: MergePlanSeg, lo: MergePlanSeg, fanin: i32) -> bool {
    merge_tier(hi.bytes, lo.bytes, fanin) == 0 && merge_tier(hi.ndocs, lo.ndocs, fanin) == 0
}

/// Selects non-dead merge inputs from sorted `ordered` segments, returning `(first_idx, picked)`
/// where `picked == -1` instructs the caller to fall back to `pick_dead`.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn pick_merge_plan(
    ordered: &[MergePlanSeg],
    eligible: usize,
    total_count: i32,
    tier_base: u64,
    fanin: i32,
    max_merge_bytes: u64,
    cap: u64,
    subtier_ratio: bool,
    force: bool,
) -> (usize, i32) {
    let n = ordered.len();
    let fanin_u = fanin.max(1) as usize;
    let mut first = 0usize;
    let mut picked: i32 = -1;

    if force && n > 0 {
        if eligible >= 2 {
            picked = eligible as i32;
        } else if n == 1 {
            picked = if ordered[0].dirty {
                1
            } else if max_merge_bytes != 0 {
                -1
            } else {
                0
            };
        } else {
            picked = if max_merge_bytes != 0 { -1 } else { 0 };
        }
    }

    let bytes_only = |start: usize, max_n: usize| -> usize {
        let mut sum = 0u64;
        let mut k = 0usize;
        while k < max_n && start + k < n {
            let b = ordered[start + k].bytes;
            if b > cap - sum {
                break;
            }
            sum += b;
            k += 1;
        }
        k
    };

    let mut i = 0usize;
    while picked < 0 && i + fanin_u <= eligible {
        let ei = ordered[i];
        let ei1 = ordered[i + 1];
        let eend = ordered[i + fanin_u - 1];
        let t = merge_tier(ei.bytes, tier_base, fanin);
        let sub_base = subtier_ratio && t == 0 && eend.bytes < tier_base;
        if merge_tier(eend.bytes, tier_base, fanin) == t
            && (!sub_base || same_subtier(eend, ei, fanin))
            && ei.bytes <= cap
            && ei1.bytes <= cap - ei.bytes
        {
            let mut same = fanin_u;
            while same < 2 * fanin_u && i + same < eligible {
                let es = ordered[i + same];
                if merge_tier(es.bytes, tier_base, fanin) != t {
                    break;
                }
                if sub_base {
                    let ok = if es.bytes < tier_base {
                        same_subtier(es, ei, fanin)
                    } else {
                        merge_tier(es.bytes, ei.bytes, fanin) <= 1
                    };
                    if !ok {
                        break;
                    }
                }
                same += 1;
            }
            first = i;
            picked = if max_merge_bytes != 0 {
                bytes_only(i, same) as i32
            } else {
                same as i32
            };
        }
        i += 1;
    }

    let entries_limit = SIFT_MERGE_MAX_SEGMENTS.max(2 * fanin);
    if picked < 0 && total_count > entries_limit && eligible >= 2 {
        let max_n = eligible.min(fanin_u);
        first = 0;
        picked = if max_merge_bytes != 0 {
            bytes_only(0, max_n) as i32
        } else {
            max_n as i32
        };
    }

    (first, picked)
}

/// Limits of a BM25 segment written from runs (`SegLimits` in `src/bm25/build/runs.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RunLimits {
    pub docs: u64,
    pub df: u64,
    pub blob: u64,
    pub dict: u64,
}

/// Per-run upper-bound metrics for block-merge grouping (`src/bm25/build/runs.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RunMetric {
    pub ndocs: u64,
    pub maxdf: u64,
    pub maxblob: u64,
    pub dict: u64,
    pub level: i32,
}

/// Counts how many newest runs share the top level (returns `0` if top run is sealed).
#[must_use]
pub fn build_block_runs(runs: &[RunMetric], sealed_level: i32) -> usize {
    let Some(last) = runs.last() else {
        return 0;
    };
    if last.level == sealed_level {
        return 0;
    }
    let lvl = last.level;
    let mut m = 1usize;
    while m < runs.len() && runs[runs.len() - 1 - m].level == lvl {
        m += 1;
    }
    m
}

/// Returns the exclusive end index of the next run group starting at `first` that fits `lim`
/// and has at most `fanin` runs (always advances by at least 1).
#[must_use]
pub fn build_group_runs(runs: &[RunMetric], first: usize, fanin: usize, lim: RunLimits) -> usize {
    let mut docs = 0u64;
    let mut df = 0u64;
    let mut blob = 0u64;
    let mut dict = 0u64;
    let mut last = first;
    while last < runs.len() && last - first < fanin {
        let r = runs[last];
        let nd = docs.saturating_add(r.ndocs);
        let nf = df.saturating_add(r.maxdf);
        let nb = blob.saturating_add(r.maxblob);
        let nk = dict.saturating_add(r.dict);
        if nd > lim.docs || nf > lim.df || nb > lim.blob || nk > lim.dict {
            break;
        }
        docs = nd;
        df = nf;
        blob = nb;
        dict = nk;
        last += 1;
    }
    last.max(first + 1)
}

/// Returns the exclusive end index of runs starting at `first` that fit `lim` together (no fanin cap).
#[must_use]
pub fn build_group_end(runs: &[RunMetric], first: usize, lim: RunLimits) -> usize {
    build_group_runs(runs, first, usize::MAX, lim)
}

/// Counts how many segment groups `runs` partition into under `lim`.
#[must_use]
pub fn build_count_groups(runs: &[RunMetric], lim: RunLimits) -> usize {
    let mut n = 0usize;
    let mut first = 0usize;
    while first < runs.len() {
        first = build_group_end(runs, first, lim);
        n += 1;
    }
    n
}

/// Sums `maxdf` across `runs`: a `lim.df` at or above this no longer divides them.
#[must_use]
pub fn build_runs_df(runs: &[RunMetric]) -> u64 {
    runs.iter().fold(0u64, |acc, r| acc.saturating_add(r.maxdf))
}

/// Relaxes `lim.df` by doubling until `runs` fit within `room` segments, or returns `None`
/// if even unsplit `lim.df` would exceed `wide_room`.
#[must_use]
pub fn build_relax_df_limit(
    runs: &[RunMetric],
    mut lim: RunLimits,
    room: usize,
    wide_room: usize,
) -> Option<RunLimits> {
    let total_df = build_runs_df(runs);
    while build_count_groups(runs, lim) > room {
        if lim.df >= total_df {
            if build_count_groups(runs, lim) <= wide_room {
                break;
            }
            return None;
        }
        lim.df = lim.df.saturating_mul(2);
    }
    Some(lim)
}
