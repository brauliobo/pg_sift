//! Survivor-driven ranged prefetch planner (`PrefetchPlan`) and sliding
//! prefetch window (`PrefetchWindow`) matching `src/col/f2/tier/prefetch.{h,c}`.

/// Default lookahead window in granules (`SIFT_TIER_PF_WINDOW_GRANULES`).
pub const SIFT_TIER_PF_WINDOW_GRANULES: usize = 32;
/// Default maximum concurrent range GETs (`SIFT_TIER_PF_MAX_CONCURRENT`).
pub const SIFT_TIER_PF_MAX_CONCURRENT: usize = 8;
/// Default maximum single range GET length (2 MiB, `SIFT_TIER_PF_MAX_GET_BYTES`).
pub(crate) const SIFT_TIER_PF_MAX_GET_BYTES: u64 = 2 << 20;
/// Default maximum outstanding prefetched bytes (16 MiB, `SIFT_TIER_PF_MAX_OUTSTANDING`).
pub const SIFT_TIER_PF_MAX_OUTSTANDING: u64 = 16 << 20;
/// Default maximum coalescing gap between ranges (64 KiB, `SIFT_TIER_PF_MAX_GAP_BYTES`).
pub(crate) const SIFT_TIER_PF_MAX_GAP_BYTES: u64 = 64 << 10;
/// Default overfetch denominator (`gap_bytes / useful_bytes <= 1/8`, 12.5%).
pub(crate) const SIFT_TIER_PF_OVERFETCH_DEN: u64 = 8;

/// Uncoalesced desired byte range (`SiftTierRawRange`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct RawRange {
    pub off: u64,
    pub len: u64,
}

impl RawRange {
    #[inline]
    pub const fn new(off: u64, len: u64) -> Self {
        Self { off, len }
    }

    #[inline]
    pub const fn end(&self) -> u64 {
        self.off.saturating_add(self.len)
    }
}

/// Coalesced byte-range GET planned by `PrefetchPlan` (`SiftTierPlanRange`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PlanRange {
    pub off: u64,
    pub len: u64,
    pub useful_bytes: u64,
    pub gap_bytes: u64,
}

impl PlanRange {
    #[inline]
    pub const fn end(&self) -> u64 {
        self.off.saturating_add(self.len)
    }
}

/// Tuning parameters for range coalescing and prefetch concurrency.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PrefetchConfig {
    pub window_granules: usize,
    pub max_concurrent: usize,
    pub max_get_bytes: u64,
    pub max_outstanding_bytes: u64,
    pub max_gap_bytes: u64,
    /// Maximum allowed overfetch ratio `1 / overfetch_den` (`gap_bytes <= useful_bytes / overfetch_den`).
    pub overfetch_den: u64,
}

impl Default for PrefetchConfig {
    fn default() -> Self {
        Self {
            window_granules: SIFT_TIER_PF_WINDOW_GRANULES,
            max_concurrent: SIFT_TIER_PF_MAX_CONCURRENT,
            max_get_bytes: SIFT_TIER_PF_MAX_GET_BYTES,
            max_outstanding_bytes: SIFT_TIER_PF_MAX_OUTSTANDING,
            max_gap_bytes: SIFT_TIER_PF_MAX_GAP_BYTES,
            overfetch_den: SIFT_TIER_PF_OVERFETCH_DEN,
        }
    }
}

/// Pure coalesced byte-range prefetch plan (`sift_tier_plan_ranges`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PrefetchPlan {
    pub ranges: Vec<PlanRange>,
}

impl PrefetchPlan {
    /// Sorts, deduplicates/merges overlapping and contiguous raw ranges, splits
    /// oversized runs at `cfg.max_get_bytes`, and coalesces adjacent runs within
    /// `cfg.max_gap_bytes`, `cfg.max_get_bytes`, and `cfg.overfetch_den`.
    pub fn plan(input: &[RawRange], cfg: &PrefetchConfig) -> Self {
        let mut sorted: Vec<RawRange> = input.iter().copied().filter(|r| r.len > 0).collect();
        if sorted.is_empty() {
            return Self::default();
        }
        sift_host::sort::sort_unstable(&mut sorted);

        // Step 1: merge overlapping or contiguous raw ranges.
        let mut merged: Vec<RawRange> = Vec::with_capacity(sorted.len());
        for r in sorted {
            if let Some(prev) = merged.last_mut()
                && r.off <= prev.end()
            {
                let end = prev.end().max(r.end());
                prev.len = end - prev.off;
            } else {
                merged.push(r);
            }
        }

        // Step 2: split at max_get_bytes and coalesce within gap + overfetch bounds.
        let max_get = cfg.max_get_bytes.max(1);
        let overfetch_den = cfg.overfetch_den.max(1);
        let mut plan: Vec<PlanRange> = Vec::new();

        for r in merged {
            let mut off = r.off;
            let mut rem = r.len;
            while rem > 0 {
                let piece = rem.min(max_get);
                if let Some(cur) = plan.last_mut() {
                    let gap = off.saturating_sub(cur.end());
                    let new_len = (off + piece) - cur.off;
                    let new_useful = cur.useful_bytes + piece;
                    let new_gap = cur.gap_bytes + gap;
                    if gap <= cfg.max_gap_bytes
                        && new_len <= max_get
                        && new_gap <= new_useful / overfetch_den
                    {
                        cur.len = new_len;
                        cur.useful_bytes = new_useful;
                        cur.gap_bytes = new_gap;
                        off += piece;
                        rem -= piece;
                        continue;
                    }
                }
                plan.push(PlanRange {
                    off,
                    len: piece,
                    useful_bytes: piece,
                    gap_bytes: 0,
                });
                off += piece;
                rem -= piece;
            }
        }

        Self { ranges: plan }
    }

    /// Plans ranges using the default `PrefetchConfig`.
    pub fn plan_default(input: &[RawRange]) -> Self {
        Self::plan(input, &PrefetchConfig::default())
    }

    pub fn total_bytes(&self) -> u64 {
        self.ranges.iter().map(|r| r.len).sum()
    }
}
