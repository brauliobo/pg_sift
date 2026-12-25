//! 4-tier adaptive `u64` distinct set (`TieredSet`).
//!
//! Tier progression:
//! - **Tier 0 (`Inline`)**: Small fixed inline array (`<= 8` values, zero heap allocations).
//! - **Tier 1 (`OpenHash`)**: Open-addressed `u64` hash table (with explicit `has_zero` flag,
//!   fast O(1) insert/lookup up to `open_hash_limit`).
//! - **Tier 2 (`CompressedRuns`)**: Sorted delta-varint (LEB128) compressed runs of distinct `u64`
//!   values merged with a small staging buffer, achieving ~1–2 bytes/value on dense/clustered keys.
//! - **Tier 3 (`Spillable`)**: Full multi-level spillable exact `DistinctSet<S>` over `H: Host`
//!   when compressed runs exceed `compressed_limit` or `budget_bytes`.

use core::mem::size_of;
use sift_abi::bytes::u64_at;

use sift_host::{Host, SiftError, check_interrupts};

use crate::distinct::DistinctSet;
use crate::distinct::fused::rehash_u64_table;
use crate::hash::du64_mix;
use crate::spill::{MemSpillStore, SpillStore};

/// Maximum number of distinct `u64` values held inline without heap allocation.
pub const TIER0_INLINE_CAP: usize = 8;

/// Active storage tier of a `TieredSet`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum DistinctTier {
    Inline = 0,
    OpenHash = 1,
    CompressedRuns = 2,
    Spillable = 3,
}

/// Tuning thresholds for `TieredSet` tier promotions.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TieredConfig {
    /// Maximum distinct values before promoting `OpenHash` -> `CompressedRuns`.
    pub open_hash_limit: usize,
    /// Maximum compressed run + staging bytes before promoting `CompressedRuns` -> `Spillable`.
    pub compressed_byte_limit: usize,
    /// Total memory budget passed to Tier 3 (`DistinctSet`) when spilling.
    pub budget_bytes: usize,
    /// Staging buffer threshold before compacting into the sorted delta-varint run.
    pub run_stage_cap: usize,
}

impl TieredConfig {
    pub const fn with_budget(budget_bytes: usize) -> Self {
        let compressed_byte_limit = if budget_bytes / 2 > 1024 {
            budget_bytes / 2
        } else {
            1024
        };
        Self {
            open_hash_limit: 4096,
            compressed_byte_limit,
            budget_bytes,
            run_stage_cap: 256,
        }
    }
}

impl Default for TieredConfig {
    fn default() -> Self {
        Self::with_budget(4 * 1024 * 1024)
    }
}

/// Delta-varint (unsigned LEB128) compressed sorted sequence of distinct `u64` values.
#[derive(Clone, Debug, Default)]
struct CompressedRun {
    count: usize,
    first: u64,
    deltas: Vec<u8>,
}

impl CompressedRun {
    fn from_sorted_unique(sorted: &[u64]) -> Self {
        if sorted.is_empty() {
            return Self::default();
        }
        let mut deltas = Vec::with_capacity(sorted.len().saturating_mul(2));
        let first = sorted[0];
        let mut prev = first;
        for &v in &sorted[1..] {
            let delta = v - prev;
            encode_varint_u64(delta, &mut deltas);
            prev = v;
        }
        Self {
            count: sorted.len(),
            first,
            deltas,
        }
    }

    #[inline]
    fn bytes(&self) -> usize {
        self.deltas.len()
    }

    fn iter(&self) -> CompressedRunIter<'_> {
        CompressedRunIter {
            remaining: self.count,
            cur: self.first,
            first_pending: self.count > 0,
            deltas: &self.deltas,
            pos: 0,
        }
    }
}

struct CompressedRunIter<'a> {
    remaining: usize,
    cur: u64,
    first_pending: bool,
    deltas: &'a [u8],
    pos: usize,
}

impl Iterator for CompressedRunIter<'_> {
    type Item = u64;

    #[inline]
    fn next(&mut self) -> Option<u64> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        if self.first_pending {
            self.first_pending = false;
            return Some(self.cur);
        }
        let delta = decode_varint_u64(self.deltas, &mut self.pos);
        self.cur = self.cur.wrapping_add(delta);
        Some(self.cur)
    }
}

#[inline]
fn encode_varint_u64(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push(((v as u8) & 0x7F) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[inline]
fn decode_varint_u64(src: &[u8], pos: &mut usize) -> u64 {
    let mut out = 0u64;
    let mut shift = 0u32;
    while *pos < src.len() {
        let b = src[*pos];
        *pos += 1;
        out |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            break;
        }
        shift += 7;
    }
    out
}

/// Merges `run` and unsorted `stage` into a single deduplicated `CompressedRun`.
fn merge_run_and_stage(run: &CompressedRun, stage: &mut Vec<u64>) -> CompressedRun {
    stage.sort_unstable();
    stage.dedup();
    if run.count == 0 {
        let res = CompressedRun::from_sorted_unique(stage);
        stage.clear();
        return res;
    }
    if stage.is_empty() {
        return run.clone();
    }

    let mut out = CompressedRun {
        count: 0,
        first: 0,
        deltas: Vec::with_capacity(run.deltas.len() + stage.len().saturating_mul(2)),
    };
    let mut prev = 0u64;
    let mut push_val = |v: u64| {
        if out.count == 0 {
            out.first = v;
            prev = v;
            out.count = 1;
        } else if v != prev {
            encode_varint_u64(v - prev, &mut out.deltas);
            prev = v;
            out.count += 1;
        }
    };

    let mut run_iter = run.iter().peekable();
    let mut si = 0usize;
    while let Some(&rv) = run_iter.peek() {
        if si < stage.len() {
            let sv = stage[si];
            if rv < sv {
                push_val(rv);
                let _ = run_iter.next();
            } else if sv < rv {
                push_val(sv);
                si += 1;
            } else {
                push_val(rv);
                let _ = run_iter.next();
                si += 1;
            }
        } else {
            push_val(rv);
            let _ = run_iter.next();
        }
    }
    while si < stage.len() {
        push_val(stage[si]);
        si += 1;
    }
    stage.clear();
    out
}

#[derive(Debug)]
struct OpenU64Hash {
    tab: Vec<u64>,
    count: usize,
    has_zero: bool,
}

impl OpenU64Hash {
    fn new(initial_cap: usize) -> Self {
        let cap = initial_cap.next_power_of_two().max(32);
        Self {
            tab: vec![0; cap],
            count: 0,
            has_zero: false,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.count + usize::from(self.has_zero)
    }

    #[inline]
    fn bytes(&self) -> usize {
        self.tab.len().saturating_mul(size_of::<u64>())
    }

    fn grow(&mut self) {
        let new_cap = self.tab.len().saturating_mul(2);
        self.tab = rehash_u64_table(&self.tab, new_cap);
    }

    fn insert(&mut self, v: u64) -> bool {
        if v == 0 {
            if self.has_zero {
                return false;
            }
            self.has_zero = true;
            return true;
        }
        let mask = self.tab.len() - 1;
        let mut pos = (du64_mix(v) as usize) & mask;
        while self.tab[pos] != 0 {
            if self.tab[pos] == v {
                return false;
            }
            pos = (pos + 1) & mask;
        }
        if (self.count + 1) * 10 > self.tab.len() * 7 {
            self.grow();
            let mask2 = self.tab.len() - 1;
            pos = (du64_mix(v) as usize) & mask2;
            while self.tab[pos] != 0 {
                pos = (pos + 1) & mask2;
            }
        }
        self.tab[pos] = v;
        self.count += 1;
        true
    }

    fn collect_sorted(&self) -> Vec<u64> {
        let mut out = Vec::with_capacity(self.len());
        if self.has_zero {
            out.push(0);
        }
        for &v in &self.tab {
            if v != 0 {
                out.push(v);
            }
        }
        out.sort_unstable();
        out
    }
}

#[derive(Debug)]
enum TierState<S: SpillStore> {
    Inline {
        vals: [u64; TIER0_INLINE_CAP],
        len: usize,
    },
    OpenHash(OpenU64Hash),
    CompressedRuns {
        run: CompressedRun,
        stage: Vec<u64>,
    },
    Spillable(DistinctSet<S>),
}

/// 4-tier adaptive `u64` distinct set with automatic tier escalation and spill support.
#[derive(Debug)]
pub struct TieredSet<S: SpillStore = MemSpillStore> {
    config: TieredConfig,
    store: Option<S>,
    state: TierState<S>,
    has_nan: bool,
    finished_count: Option<u64>,
}

impl TieredSet<MemSpillStore> {
    /// Creates a `TieredSet` with default tier thresholds and an in-memory `MemSpillStore`.
    pub fn new(budget_bytes: usize) -> Self {
        Self::with_config(
            MemSpillStore::new(),
            TieredConfig::with_budget(budget_bytes),
        )
    }
}

impl<S: SpillStore> TieredSet<S> {
    /// Creates a `TieredSet` with explicit store and tier promotion configuration.
    pub fn with_config(store: S, config: TieredConfig) -> Self {
        Self {
            config,
            store: Some(store),
            state: TierState::Inline {
                vals: [0; TIER0_INLINE_CAP],
                len: 0,
            },
            has_nan: false,
            finished_count: None,
        }
    }

    /// Returns the currently active storage tier.
    #[inline]
    pub fn tier(&self) -> DistinctTier {
        match &self.state {
            TierState::Inline { .. } => DistinctTier::Inline,
            TierState::OpenHash(_) => DistinctTier::OpenHash,
            TierState::CompressedRuns { .. } => DistinctTier::CompressedRuns,
            TierState::Spillable(_) => DistinctTier::Spillable,
        }
    }

    /// Marks that a `NaN` value was observed (matching C `SIFT_TIER_NAN_BIT`).
    #[inline]
    pub fn add_nan(&mut self) {
        self.has_nan = true;
    }

    #[inline]
    pub const fn has_nan(&self) -> bool {
        self.has_nan
    }

    /// Current resident heap bytes used by the active tier (`0` for Tier 0 `Inline`).
    pub fn memory_bytes(&self) -> usize {
        match &self.state {
            TierState::Inline { .. } => 0,
            TierState::OpenHash(h) => h.bytes(),
            TierState::CompressedRuns { run, stage } => run
                .bytes()
                .saturating_add(stage.capacity().saturating_mul(size_of::<u64>())),
            TierState::Spillable(d) => d.memory_bytes(),
        }
    }

    /// Inserts a `u64` value, promoting across tiers automatically as needed.
    pub fn insert<H: Host>(&mut self, host: &H, val: u64) -> Result<(), SiftError> {
        self.finished_count = None;
        match &mut self.state {
            TierState::Inline { vals, len } => {
                for &x in &vals[..*len] {
                    if x == val {
                        return Ok(());
                    }
                }
                if *len < TIER0_INLINE_CAP {
                    vals[*len] = val;
                    *len += 1;
                    return Ok(());
                }
                let snapshot = *vals;
                let snap_len = *len;
                let mut h = OpenU64Hash::new(32);
                for &x in &snapshot[..snap_len] {
                    h.insert(x);
                }
                h.insert(val);
                self.state = TierState::OpenHash(h);
                self.maybe_promote_open_hash(host)?;
                Ok(())
            }
            TierState::OpenHash(h) => {
                h.insert(val);
                self.maybe_promote_open_hash(host)?;
                Ok(())
            }
            TierState::CompressedRuns { run, stage } => {
                stage.push(val);
                if stage.len() >= self.config.run_stage_cap {
                    *run = merge_run_and_stage(run, stage);
                    if run.bytes() > self.config.compressed_byte_limit {
                        self.promote_runs_to_spillable(host)?;
                    }
                }
                Ok(())
            }
            TierState::Spillable(d) => d.add_u64(host, 0, val),
        }
    }

    /// Inserts a slice of `u64` values with periodic interrupt checks.
    pub fn insert_batch<H: Host>(&mut self, host: &H, vals: &[u64]) -> Result<(), SiftError> {
        for (i, &v) in vals.iter().enumerate() {
            if (i & 255) == 0 {
                check_interrupts(host)?;
            }
            self.insert(host, v)?;
        }
        Ok(())
    }

    fn maybe_promote_open_hash<H: Host>(&mut self, host: &H) -> Result<(), SiftError> {
        let should_promote = match &self.state {
            TierState::OpenHash(h) => {
                h.len() > self.config.open_hash_limit
                    || h.bytes() > self.config.compressed_byte_limit
            }
            _ => false,
        };
        if !should_promote {
            return Ok(());
        }
        let sorted = match &self.state {
            TierState::OpenHash(h) => h.collect_sorted(),
            _ => return Ok(()),
        };
        let run = CompressedRun::from_sorted_unique(&sorted);
        let exceed = run.bytes() > self.config.compressed_byte_limit;
        self.state = TierState::CompressedRuns {
            run,
            stage: Vec::with_capacity(self.config.run_stage_cap.min(256)),
        };
        if exceed {
            self.promote_runs_to_spillable(host)?;
        }
        Ok(())
    }

    fn promote_runs_to_spillable<H: Host>(&mut self, host: &H) -> Result<(), SiftError> {
        let store = self.store.take().ok_or_else(|| SiftError::Invariant {
            msg: "TieredSet spill store already consumed".to_owned(),
        })?;
        let mut d = DistinctSet::with_store(store, self.config.budget_bytes);
        if let TierState::CompressedRuns { run, stage } = &mut self.state {
            let merged = merge_run_and_stage(run, stage);
            for v in merged.iter() {
                d.add_u64(host, 0, v)?;
            }
        }
        self.state = TierState::Spillable(d);
        Ok(())
    }

    /// Finalizes the set (resolving any Tier 3 spill partitions) and returns the exact distinct count
    /// (excluding `NaN`; use `count_with_nan` to include the `NaN` flag).
    pub fn finish<H: Host>(&mut self, host: &H) -> Result<u64, SiftError> {
        let cnt = match &mut self.state {
            TierState::Inline { len, .. } => *len as u64,
            TierState::OpenHash(h) => h.len() as u64,
            TierState::CompressedRuns { run, stage } => {
                if !stage.is_empty() {
                    *run = merge_run_and_stage(run, stage);
                }
                run.count as u64
            }
            TierState::Spillable(d) => {
                d.finish(host)?;
                d.count(0)
            }
        };
        self.finished_count = Some(cnt);
        Ok(cnt)
    }

    /// Finalizes and returns the exact distinct count including `+1` if `has_nan()` is true.
    pub fn finish_with_nan<H: Host>(&mut self, host: &H) -> Result<u64, SiftError> {
        let c = self.finish(host)?;
        Ok(c + u64::from(self.has_nan))
    }

    /// Returns the distinct count after `finish()`, or the current exact count for in-memory tiers.
    pub fn count(&self) -> u64 {
        if let Some(c) = self.finished_count {
            return c;
        }
        match &self.state {
            TierState::Inline { len, .. } => *len as u64,
            TierState::OpenHash(h) => h.len() as u64,
            TierState::CompressedRuns { run, stage } => {
                if stage.is_empty() {
                    run.count as u64
                } else {
                    let mut st = stage.clone();
                    merge_run_and_stage(run, &mut st).count as u64
                }
            }
            TierState::Spillable(d) => d.count(0),
        }
    }

    /// Emits every distinct `u64` value exactly once (finishing Tier 3 spills if active).
    pub fn visit_values<H: Host, F>(&mut self, host: &H, mut visit: F) -> Result<(), SiftError>
    where
        F: FnMut(u64),
    {
        match &mut self.state {
            TierState::Inline { vals, len } => {
                for &v in &vals[..*len] {
                    visit(v);
                }
                self.finished_count = Some(*len as u64);
                Ok(())
            }
            TierState::OpenHash(h) => {
                if h.has_zero {
                    visit(0);
                }
                for &v in &h.tab {
                    if v != 0 {
                        visit(v);
                    }
                }
                self.finished_count = Some(h.len() as u64);
                Ok(())
            }
            TierState::CompressedRuns { run, stage } => {
                if !stage.is_empty() {
                    *run = merge_run_and_stage(run, stage);
                }
                for v in run.iter() {
                    visit(v);
                }
                self.finished_count = Some(run.count as u64);
                Ok(())
            }
            TierState::Spillable(d) => {
                d.finish_with_visitor(host, |_, bytes| {
                    if bytes.len() == 8 {
                        let v = u64_at(bytes, 0);
                        visit(v);
                    }
                })?;
                self.finished_count = Some(d.count(0));
                Ok(())
            }
        }
    }
}
