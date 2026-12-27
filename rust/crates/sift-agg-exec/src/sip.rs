//! Sideways Information Passing (`SipFilter`, `SipProbeState`, `SipExecEngine`).
//!
//! Mirrors `src/agg/planning.h`, `src/agg/sip.c`, and `src/agg/sip_exec.c`:
//! - Exact sorted key set up to `SIP_EXACT_MAX = 64` (0% false positives, bisected on zones)
//! - Min/max integer key range pruning on granules (`probe_granule`)
//! - Runtime Split-Block Bloom Filter (`sift_sketches::Sbbf`) with FPR cap (`0.30`)
//! - Adaptive EWMA hit-rate probe state (`SipProbeState`): disables batch probing when hit
//!   rate exceeds `0.70` after warmup (`8` batches), periodically reprobes every `64`
//!   granules and re-enables when hit rate drops below `0.55`.
//! - Control-flow-inverted [`SipExecEngine`] that builds a [`SipFilter`] from a build child
//!   (`child_id = 0`) and streams pruned probe batches from a probe child (`child_id = 1`).

use sift_ht::hash_bytes;
use sift_sketches::Sbbf;

pub const SIP_EXACT_MAX: usize = 64;
pub(crate) const SIP_MIN_BLOCKS: usize = 32;
pub(crate) const SIP_MAX_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const SIP_MAX_FPR: f64 = 0.30;

pub const SIP_ADAPT_WARMUP_BATCHES: u32 = 8;
pub const SIP_DISABLE_HIT_RATE: f64 = 0.70;
pub const SIP_REENABLE_HIT_RATE: f64 = 0.55;
pub const SIP_REPROBE_GRANULES: u32 = 64;

pub(crate) const SIP_FLAG_READY: u32 = 1 << 0;
pub(crate) const SIP_FLAG_EMPTY: u32 = 1 << 1;
pub(crate) const SIP_FLAG_HAS_RANGE: u32 = 1 << 2;
pub(crate) const SIP_FLAG_HAS_EXACT: u32 = 1 << 3;
pub(crate) const SIP_FLAG_HAS_BLOOM: u32 = 1 << 4;
pub(crate) const SIP_FLAG_BLOOM_OFF: u32 = 1 << 5;

/// Runtime Sideways Information Passing Bloom + exact + range filter (`SiftSipFilter`).
#[derive(Clone, Debug)]
pub struct SipFilter {
    state_flags: u32,
    exact_open: bool,
    hash_only: bool,
    min_key: i64,
    max_key: i64,
    exact_keys: Vec<i64>,
    sbbf: Sbbf,
    n_inserted: u64,
}

impl SipFilter {
    /// Creates an empty filter sized for approximately `est_ndv` distinct keys within `max_bytes`.
    pub fn new(est_ndv: u64, max_bytes: usize) -> Self {
        let clamped_bytes = max_bytes.clamp(SIP_MIN_BLOCKS * 32, SIP_MAX_BYTES);
        let max_blocks = (clamped_bytes / 32).max(SIP_MIN_BLOCKS);
        let target_blocks = ((est_ndv as usize).saturating_mul(12) / 256)
            .next_power_of_two()
            .clamp(SIP_MIN_BLOCKS, max_blocks);
        let sbbf = Sbbf::new(target_blocks as u32)
            .unwrap_or_else(|_| Sbbf::with_capacity(est_ndv.max(1), 12));
        Self {
            state_flags: 0,
            exact_open: true,
            hash_only: false,
            min_key: i64::MAX,
            max_key: i64::MIN,
            exact_keys: Vec::with_capacity(SIP_EXACT_MAX),
            sbbf,
            n_inserted: 0,
        }
    }

    #[inline]
    pub const fn flags(&self) -> u32 {
        self.state_flags
    }

    #[inline]
    pub(crate) const fn is_ready(&self) -> bool {
        (self.state_flags & SIP_FLAG_READY) != 0
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.is_ready() && (self.state_flags & SIP_FLAG_EMPTY) != 0
    }

    /// Inserts one non-NULL integer/date/timestamp key.
    pub fn insert_i64(&mut self, key: i64) {
        self.n_inserted = self.n_inserted.saturating_add(1);
        if key < self.min_key {
            self.min_key = key;
        }
        if key > self.max_key {
            self.max_key = key;
        }
        if self.exact_open && !self.exact_keys.contains(&key) {
            if self.exact_keys.len() < SIP_EXACT_MAX {
                self.exact_keys.push(key);
            } else {
                self.exact_open = false;
                self.exact_keys.clear();
            }
        }
        let h = hash_i64_sip(key);
        self.sbbf.insert_hash(h);
    }

    /// Finalizes the filter, computing `READY`/`EMPTY`/`HAS_RANGE`/`HAS_EXACT`/`HAS_BLOOM`.
    pub fn finalize(&mut self) {
        let mut flags = SIP_FLAG_READY;
        if self.n_inserted == 0 {
            flags |= SIP_FLAG_EMPTY;
            self.state_flags = flags;
            return;
        }
        if !self.hash_only {
            flags |= SIP_FLAG_HAS_RANGE;
            if self.exact_open && !self.exact_keys.is_empty() {
                self.exact_keys.sort_unstable();
                self.exact_keys.dedup();
                flags |= SIP_FLAG_HAS_EXACT;
            }
        }
        let fpr = self.estimated_fpr();
        if (flags & SIP_FLAG_HAS_EXACT) == 0 {
            if fpr <= SIP_MAX_FPR {
                flags |= SIP_FLAG_HAS_BLOOM;
            } else {
                flags |= SIP_FLAG_BLOOM_OFF;
            }
        }
        self.state_flags = flags;
    }

    /// Estimates false positive rate from bit density inside the SBBF blocks.
    pub(crate) fn estimated_fpr(&self) -> f64 {
        if (self.state_flags & SIP_FLAG_HAS_EXACT) != 0 {
            return 0.0;
        }
        let total_bits = (u64::from(self.sbbf.nblocks()) * 256) as f64;
        if total_bits == 0.0 {
            return 1.0;
        }
        let encoded = self.sbbf.encode();
        let ones: u64 = encoded.iter().map(|&b| u64::from(b.count_ones())).sum();
        let fill = (ones as f64) / total_bits;
        fill.powi(8)
    }

    /// Tests a single integer key against the finalized filter.
    #[inline]
    pub fn probe_i64(&self, key: i64) -> bool {
        if !self.is_ready() {
            return true;
        }
        if (self.state_flags & SIP_FLAG_EMPTY) != 0 {
            return false;
        }
        if (self.state_flags & SIP_FLAG_HAS_RANGE) != 0
            && (key < self.min_key || key > self.max_key)
        {
            return false;
        }
        if (self.state_flags & SIP_FLAG_HAS_EXACT) != 0 {
            return self.exact_keys.binary_search(&key).is_ok();
        }
        if (self.state_flags & SIP_FLAG_HAS_BLOOM) != 0 {
            return self.sbbf.contains_hash(hash_i64_sip(key));
        }
        true
    }
}

#[inline]
fn hash_i64_sip(key: i64) -> u64 {
    hash_bytes(&key.to_le_bytes())
}
