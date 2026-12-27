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

use sift_agg_group::GroupRow;
use sift_host::{Host, SiftError, check_interrupts};
use sift_ht::hash_bytes;
use sift_sketches::Sbbf;
use sift_vec::{BitMask2048, ColData, ColVec, VEC_LEN};

use crate::explain::ExplainReport;
use crate::step::{ChildId, EmitBatch, PollEngine, StepAction, TupleBatch};

pub const SIP_EXACT_MAX: usize = 64;
pub const SIP_MIN_BLOCKS: usize = 32;
pub const SIP_MAX_BYTES: usize = 2 * 1024 * 1024;
pub const SIP_MAX_FPR: f64 = 0.30;

pub const SIP_ADAPT_WARMUP_BATCHES: u32 = 8;
pub const SIP_DISABLE_HIT_RATE: f64 = 0.70;
pub const SIP_REENABLE_HIT_RATE: f64 = 0.55;
pub const SIP_REPROBE_GRANULES: u32 = 64;
pub const SIP_EWMA_ALPHA: f64 = 0.25;

pub const SIP_FLAG_READY: u32 = 1 << 0;
pub const SIP_FLAG_EMPTY: u32 = 1 << 1;
pub const SIP_FLAG_HAS_RANGE: u32 = 1 << 2;
pub const SIP_FLAG_HAS_EXACT: u32 = 1 << 3;
pub const SIP_FLAG_HAS_BLOOM: u32 = 1 << 4;
pub const SIP_FLAG_BLOOM_OFF: u32 = 1 << 5;

/// Telemetry counters recorded while probing a [`SipFilter`] (`SiftSipStats`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SipStats {
    pub granules_probed: u64,
    pub granules_pruned: u64,
    pub rows_in: u64,
    pub rows_out: u64,
}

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
    pub const fn is_ready(&self) -> bool {
        (self.state_flags & SIP_FLAG_READY) != 0
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.is_ready() && (self.state_flags & SIP_FLAG_EMPTY) != 0
    }

    #[inline]
    pub const fn n_inserted(&self) -> u64 {
        self.n_inserted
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

    /// Inserts one precomputed 64-bit hash for hash-only/composite keys.
    pub fn insert_hash(&mut self, hash: u64) {
        self.n_inserted = self.n_inserted.saturating_add(1);
        self.hash_only = true;
        self.exact_open = false;
        self.exact_keys.clear();
        self.sbbf.insert_hash(hash);
    }

    /// Merges another unfinalized filter of compatible block count into `self`.
    pub fn merge_from(&mut self, other: &Self) {
        if other.n_inserted == 0 {
            return;
        }
        self.n_inserted = self.n_inserted.saturating_add(other.n_inserted);
        self.exact_open = false;
        self.exact_keys.clear();
        if other.hash_only {
            self.hash_only = true;
        } else if !self.hash_only {
            if other.min_key < self.min_key {
                self.min_key = other.min_key;
            }
            if other.max_key > self.max_key {
                self.max_key = other.max_key;
            }
        }
        let _ = self.sbbf.merge(&other.sbbf);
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
    pub fn estimated_fpr(&self) -> f64 {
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

    /// Level 1/2 granule zone check: returns `false` if `[zmin, zmax]` cannot match any key.
    pub fn probe_granule(&self, zmin: i64, zmax: i64, st: &mut SipStats) -> bool {
        st.granules_probed += 1;
        if !self.is_ready() {
            return true;
        }
        if (self.state_flags & SIP_FLAG_EMPTY) != 0 {
            st.granules_pruned += 1;
            return false;
        }
        if (self.state_flags & SIP_FLAG_HAS_RANGE) != 0
            && (zmax < self.min_key || zmin > self.max_key)
        {
            st.granules_pruned += 1;
            return false;
        }
        if (self.state_flags & SIP_FLAG_HAS_EXACT) != 0 {
            let pos = self.exact_keys.partition_point(|&k| k < zmin);
            if pos >= self.exact_keys.len() || self.exact_keys[pos] > zmax {
                st.granules_pruned += 1;
                return false;
            }
        }
        true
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

    /// Level 3 vectorized batch probe: clears bits in `io_mask` for NULL or non-matching keys.
    pub fn probe_vec(
        &self,
        keys: &ColVec<'_>,
        io_mask: &mut BitMask2048,
        st: &mut SipStats,
    ) -> u16 {
        let in_cnt = io_mask.popcount_prefix(keys.len);
        st.rows_in += u64::from(in_cnt);
        if !self.is_ready() || in_cnt == 0 {
            st.rows_out += u64::from(in_cnt);
            return in_cnt;
        }
        if (self.state_flags & SIP_FLAG_EMPTY) != 0 {
            *io_mask = BitMask2048::ZERO;
            return 0;
        }

        let active: Vec<u16> = io_mask.iter_ones(keys.len).collect();
        let mut tmp = [0u8; sift_vec::STRVIEW_INLINE_MAX];
        for r in active {
            let idx = usize::from(r);
            if !keys.valid.is_valid(idx) {
                io_mask.clear(idx);
                continue;
            }
            let keep = match keys.data {
                ColData::I32(v) => self.probe_i64(i64::from(v[idx])),
                ColData::I64(v) => self.probe_i64(v[idx]),
                ColData::Str(v) => {
                    let b = v[idx].as_bytes_with(&mut tmp);
                    self.sbbf.contains_hash(hash_bytes(b))
                }
                ColData::Dict32 { codes, dict } => {
                    let b = dict.get(codes[idx]).unwrap_or(&[]);
                    self.sbbf.contains_hash(hash_bytes(b))
                }
                _ => true,
            };
            if !keep {
                io_mask.clear(idx);
            }
        }
        let out_cnt = io_mask.popcount_prefix(keys.len);
        st.rows_out += u64::from(out_cnt);
        out_cnt
    }
}

#[inline]
fn hash_i64_sip(key: i64) -> u64 {
    hash_bytes(&key.to_le_bytes())
}

/// Adaptive per-scan probe state with EWMA hit-rate auto-disable and periodic reprobe
/// (`SiftSipProbeState`).
#[derive(Clone, Debug, Default)]
pub struct SipProbeState {
    pub stats: SipStats,
    pub ewma_hit_rate: f64,
    pub batches_probed: u32,
    pub granules_skipped_probe: u32,
    pub auto_disables: u32,
    pub auto_reenables: u32,
    pub reprobe_in: u32,
    pub reprobe_out: u32,
    pub vec_disabled: bool,
    pub reprobing: bool,
}

impl SipProbeState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Probes one batch adaptively; bypasses Bloom probing while `vec_disabled && !reprobing`.
    pub fn probe_vec_adapt(
        &mut self,
        sip: &SipFilter,
        keys: &ColVec<'_>,
        io_mask: &mut BitMask2048,
    ) -> u16 {
        let in_cnt = io_mask.popcount_prefix(keys.len);
        if in_cnt == 0 {
            return 0;
        }
        if self.vec_disabled && !self.reprobing {
            return in_cnt;
        }
        let out_cnt = sip.probe_vec(keys, io_mask, &mut self.stats);
        if self.reprobing {
            self.reprobe_in = self.reprobe_in.saturating_add(u32::from(in_cnt));
            self.reprobe_out = self.reprobe_out.saturating_add(u32::from(out_cnt));
            return out_cnt;
        }
        let rate = f64::from(out_cnt) / f64::from(in_cnt);
        if self.batches_probed == 0 {
            self.ewma_hit_rate = rate;
        } else {
            self.ewma_hit_rate =
                SIP_EWMA_ALPHA * rate + (1.0 - SIP_EWMA_ALPHA) * self.ewma_hit_rate;
        }
        self.batches_probed = self.batches_probed.saturating_add(1);
        if self.batches_probed >= SIP_ADAPT_WARMUP_BATCHES
            && self.ewma_hit_rate > SIP_DISABLE_HIT_RATE
        {
            self.vec_disabled = true;
            self.granules_skipped_probe = 0;
            self.auto_disables = self.auto_disables.saturating_add(1);
        }
        out_cnt
    }

    /// Called at the end of every granule to drive periodic reprobing when disabled.
    pub fn on_granule_end(&mut self) {
        if !self.vec_disabled {
            return;
        }
        if self.reprobing {
            self.reprobing = false;
            if self.reprobe_in > 0 {
                let rate = f64::from(self.reprobe_out) / f64::from(self.reprobe_in);
                self.ewma_hit_rate = rate;
                if rate < SIP_REENABLE_HIT_RATE {
                    self.vec_disabled = false;
                    self.auto_reenables = self.auto_reenables.saturating_add(1);
                }
            }
            self.reprobe_in = 0;
            self.reprobe_out = 0;
            self.granules_skipped_probe = 0;
            return;
        }
        self.granules_skipped_probe = self.granules_skipped_probe.saturating_add(1);
        if self.granules_skipped_probe >= SIP_REPROBE_GRANULES {
            self.reprobing = true;
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SipExecPhase {
    Building,
    Probing,
    Done,
}

/// Control-flow-inverted runtime SIP filter executor (`SipExec`):
/// pulls build keys from `build_child_id`, finalizes a [`SipFilter`], then filters
/// rows from `probe_child_id`.
#[derive(Debug)]
pub struct SipExecEngine {
    build_child_id: ChildId,
    probe_child_id: ChildId,
    build_key_col: usize,
    probe_key_col: usize,
    phase: SipExecPhase,
    filter: SipFilter,
    probe_state: SipProbeState,
    pending: Option<TupleBatch>,
}

impl SipExecEngine {
    pub fn new(
        build_child_id: ChildId,
        probe_child_id: ChildId,
        build_key_col: usize,
        probe_key_col: usize,
        est_ndv: u64,
        max_bytes: usize,
    ) -> Self {
        Self {
            build_child_id,
            probe_child_id,
            build_key_col,
            probe_key_col,
            phase: SipExecPhase::Building,
            filter: SipFilter::new(est_ndv, max_bytes),
            probe_state: SipProbeState::new(),
            pending: None,
        }
    }

    #[inline]
    pub const fn filter(&self) -> &SipFilter {
        &self.filter
    }

    #[inline]
    pub const fn probe_state(&self) -> &SipProbeState {
        &self.probe_state
    }

    pub fn explain(&self, analyze: bool) -> ExplainReport {
        let mut r = ExplainReport::new("Sift SIP Filter");
        r.prop("Keys Inserted", self.filter.n_inserted().to_string());
        if analyze {
            r.prop("Rows In", self.probe_state.stats.rows_in.to_string());
            r.prop("Rows Out", self.probe_state.stats.rows_out.to_string());
            r.prop_u64_nonzero("Auto Disables", u64::from(self.probe_state.auto_disables));
        }
        r
    }
}

impl PollEngine for SipExecEngine {
    fn step<H: Host>(&mut self, host: &H) -> Result<StepAction, SiftError> {
        check_interrupts(host)?;
        loop {
            match self.phase {
                SipExecPhase::Building => {
                    if let Some(batch) = self.pending.take() {
                        if batch.eof {
                            self.filter.finalize();
                            self.phase = if self.filter.is_empty() {
                                SipExecPhase::Done
                            } else {
                                SipExecPhase::Probing
                            };
                            continue;
                        }
                        for r in batch.sel.iter() {
                            if let Some(k) =
                                batch.value_at(self.build_key_col, usize::from(r)).as_i64()
                            {
                                self.filter.insert_i64(k);
                            }
                        }
                    }
                    return Ok(StepAction::NeedChildBatch {
                        child_id: self.build_child_id,
                        max_rows: VEC_LEN as u16,
                        reset_child: false,
                    });
                }
                SipExecPhase::Probing => {
                    if let Some(mut batch) = self.pending.take() {
                        if batch.eof {
                            self.phase = SipExecPhase::Done;
                            return Ok(StepAction::Done);
                        }
                        let mut mask = batch.sel.mask;
                        let kept = batch.with_col_vecs(|cols| {
                            self.probe_state.probe_vec_adapt(
                                &self.filter,
                                &cols[self.probe_key_col],
                                &mut mask,
                            )
                        });
                        batch.sel.mask = mask;
                        batch.sel.n_active = kept;
                        batch.sel.all_active = kept == batch.n_raw();
                        batch.sel.has_sel = false;
                        if kept > 0 {
                            let rows: Vec<GroupRow> = batch
                                .to_rows()
                                .into_iter()
                                .map(|vals| GroupRow {
                                    keys: vals,
                                    aggs: Vec::new(),
                                    set_idx: 0,
                                })
                                .collect();
                            return Ok(StepAction::EmitRows(EmitBatch::new(rows)));
                        }
                    }
                    return Ok(StepAction::NeedChildBatch {
                        child_id: self.probe_child_id,
                        max_rows: VEC_LEN as u16,
                        reset_child: false,
                    });
                }
                SipExecPhase::Done => return Ok(StepAction::Done),
            }
        }
    }

    fn push_child_batch(&mut self, child_id: ChildId, batch: TupleBatch) -> Result<(), SiftError> {
        let expected = match self.phase {
            SipExecPhase::Building => self.build_child_id,
            SipExecPhase::Probing => self.probe_child_id,
            SipExecPhase::Done => return Ok(()),
        };
        if child_id != expected {
            return Err(SiftError::InvalidParam {
                msg: format!("SipExecEngine expected child {expected}, got {child_id}"),
            });
        }
        self.pending = Some(batch);
        Ok(())
    }
}
