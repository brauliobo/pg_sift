//! Direct/open-addressed cache-line `CompactTable` for fixed-width integer keys
//! and integer `COUNT(*)` / `COUNT` / `SUM` / `AVG` aggregates.
//!
//! Mirrors `src/agg/group/compact.{h,c}`: packs `(key_words, row_count, sums...)`
//! contiguously in flat `u64` slots so probing and updating touch a single cache line.
//! Automatically promotes/flushes to `TwoLevelHt` when a NULL argument, overflow risk,
//! or memory cap is reached.

use sift_ht::InlineKey16;
use sift_vec::{AggAcc, AvgAcc, BatchSel, ColVec, VecTag};

use crate::ext_aggs::GroupAggState;
use crate::pack::PackSpec;
use crate::spec::{AggCallSpec, AggKind, GroupRow, GroupVal, KeySpec};

const COMPACT_MIN_SLOTS: usize = 64;
const COMPACT_MAX_LOAD_NUM: usize = 7;
const COMPACT_MAX_LOAD_DEN: usize = 10;

/// Single-cache-line flat open-addressed group table (`SiftCompact`).
#[derive(Clone, Debug)]
pub struct CompactTable {
    pack: PackSpec,
    key_specs: Vec<KeySpec>,
    agg_specs: Vec<AggCallSpec>,
    /// Number of `i64` sum lanes stored after `(key0, key1, count)`.
    n_sums: usize,
    /// Map from `agg_idx` -> `Option<sum_lane_idx>`.
    agg_to_sum: Vec<Option<usize>>,
    /// Words per slot: `3 + n_sums` (`[key0, key1, count, sum0, sum1, ...]`).
    stride: usize,
    cap: usize,
    count: usize,
    max_bytes: usize,
    words: Vec<u64>,
}

impl CompactTable {
    /// Returns `true` if `key_specs` and `agg_specs` are eligible for `CompactTable`
    /// (`group_compact_eligible` in `src/agg/group/compact.c`).
    pub fn is_eligible(
        key_specs: &[KeySpec],
        agg_specs: &[AggCallSpec],
        has_filters: bool,
    ) -> bool {
        if has_filters || PackSpec::plan(key_specs).is_none() {
            return false;
        }
        let mut n_sums = 0usize;
        for a in agg_specs {
            if a.filter_idx.is_some() {
                return false;
            }
            match a.kind {
                AggKind::CountStar | AggKind::CountRows => {}
                AggKind::Count | AggKind::Sum | AggKind::Avg => {
                    if !matches!(a.arg_type, VecTag::I32 | VecTag::I64 | VecTag::Bool) {
                        return false;
                    }
                    if matches!(a.kind, AggKind::Sum | AggKind::Avg) {
                        n_sums += 1;
                    }
                }
                _ => return false,
            }
        }
        // Keep slot <= 64 bytes (8 u64 words: 2 key + 1 count + up to 5 sums).
        n_sums <= 5
    }

    /// Creates a new `CompactTable` if eligible, otherwise returns `None`.
    pub fn try_new(
        key_specs: Vec<KeySpec>,
        agg_specs: Vec<AggCallSpec>,
        max_bytes: usize,
    ) -> Option<Self> {
        let pack = PackSpec::plan(&key_specs)?;
        let mut agg_to_sum = Vec::with_capacity(agg_specs.len());
        let mut n_sums = 0usize;
        for a in &agg_specs {
            if matches!(a.kind, AggKind::Sum | AggKind::Avg) {
                agg_to_sum.push(Some(n_sums));
                n_sums += 1;
            } else {
                agg_to_sum.push(None);
            }
        }
        let stride = 3 + n_sums;
        let cap = COMPACT_MIN_SLOTS;
        if cap * stride * 8 > max_bytes {
            return None;
        }
        Some(Self {
            pack,
            key_specs,
            agg_specs,
            n_sums,
            agg_to_sum,
            stride,
            cap,
            count: 0,
            max_bytes,
            words: vec![0u64; cap * stride],
        })
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    pub fn memory_bytes(&self) -> usize {
        self.words.len() * 8
    }

    /// Attempts to fold all active rows of `bs` into the compact table (`group_compact_batch`).
    ///
    /// Returns `false` if any active row has a NULL argument for `COUNT`/`SUM`/`AVG`,
    /// an integer sum would overflow `i64`, or growth would exceed `max_bytes`.
    /// When `false` is returned, NO partial updates from the failing row are applied;
    /// the caller should flush the table into `TwoLevelHt` and fold the batch there.
    pub fn try_fold_batch(&mut self, cols: &[ColVec<'_>], bs: &BatchSel) -> bool {
        if bs.is_empty() {
            return true;
        }
        // Pre-validate non-NULL arguments for all active rows before mutating.
        for a in &self.agg_specs {
            if let Some(col_idx) = a.arg_col {
                let col = &cols[col_idx];
                if !matches!(col.valid, sift_vec::Validity::AllValid)
                    || col.data.nan_mask().is_present()
                {
                    for r in bs.iter() {
                        if !col.valid_at(usize::from(r)) {
                            return false;
                        }
                    }
                }
            }
        }

        // Pre-check conservative overflow on active rows.
        let key_cols: Vec<&ColVec<'_>> = self.key_specs.iter().map(|k| &cols[k.col_idx]).collect();
        let mut row_vals = vec![0i64; self.n_sums];

        for r in bs.iter() {
            let row = usize::from(r);
            let (hash, key) = self.pack.pack_row(&key_cols, row);
            for (agg_idx, a) in self.agg_specs.iter().enumerate() {
                if let Some(lane) = self.agg_to_sum[agg_idx]
                    && let Some(col_idx) = a.arg_col
                {
                    let Some(v) = cols[col_idx].int_at(row) else {
                        return false;
                    };
                    row_vals[lane] = v;
                }
            }
            if !self.try_upsert_and_add(hash, key, &row_vals) {
                return false;
            }
        }
        true
    }

    fn try_upsert_and_add(&mut self, hash: u64, key: InlineKey16, sums: &[i64]) -> bool {
        if (self.count + 1) * COMPACT_MAX_LOAD_DEN > self.cap * COMPACT_MAX_LOAD_NUM
            && !self.try_grow()
        {
            return false;
        }
        let mask = self.cap - 1;
        let mut pos = (hash as usize) & mask;
        loop {
            let base = pos * self.stride;
            let cnt = self.words[base + 2];
            if cnt == 0 {
                self.words[base] = key.words[0];
                self.words[base + 1] = key.words[1];
                self.words[base + 2] = 1;
                for (lane, &v) in sums.iter().enumerate() {
                    self.words[base + 3 + lane] = v as u64;
                }
                self.count += 1;
                return true;
            }
            if self.words[base] == key.words[0] && self.words[base + 1] == key.words[1] {
                // Check overflow before mutating any lane.
                for (lane, &v) in sums.iter().enumerate() {
                    let cur = self.words[base + 3 + lane] as i64;
                    if cur.checked_add(v).is_none() {
                        return false;
                    }
                }
                self.words[base + 2] = cnt + 1;
                for (lane, &v) in sums.iter().enumerate() {
                    let cur = self.words[base + 3 + lane] as i64;
                    self.words[base + 3 + lane] = cur.wrapping_add(v) as u64;
                }
                return true;
            }
            pos = (pos + 1) & mask;
        }
    }

    fn try_grow(&mut self) -> bool {
        let next_cap = self.cap.saturating_mul(2);
        let next_bytes = next_cap.saturating_mul(self.stride).saturating_mul(8);
        if next_bytes > self.max_bytes {
            return false;
        }
        let old = core::mem::replace(&mut self.words, vec![0u64; next_cap * self.stride]);
        let old_cap = self.cap;
        self.cap = next_cap;
        let mask = next_cap - 1;

        for i in 0..old_cap {
            let src = i * self.stride;
            if old[src + 2] == 0 {
                continue;
            }
            let key = InlineKey16::new(old[src], old[src + 1]);
            let hash = PackSpec::hash_key(key);
            let mut pos = (hash as usize) & mask;
            while self.words[pos * self.stride + 2] != 0 {
                pos = (pos + 1) & mask;
            }
            let dst = pos * self.stride;
            self.words[dst..dst + self.stride].copy_from_slice(&old[src..src + self.stride]);
        }
        true
    }

    /// Visits every occupied slot, yielding `(hash, InlineKey16, Vec<GroupAggState>)`
    /// for flushing into a general hash table (`group_compact_flush`).
    pub fn drain_to_states(&mut self) -> Vec<(u64, InlineKey16, Vec<GroupAggState>)> {
        let mut out = Vec::with_capacity(self.count);
        for i in 0..self.cap {
            let base = i * self.stride;
            let cnt = self.words[base + 2] as i64;
            if cnt == 0 {
                continue;
            }
            let key = InlineKey16::new(self.words[base], self.words[base + 1]);
            let hash = PackSpec::hash_key(key);
            let mut states = Vec::with_capacity(self.agg_specs.len());
            for (agg_idx, a) in self.agg_specs.iter().enumerate() {
                let st = match a.kind {
                    AggKind::CountStar | AggKind::Count => GroupAggState::Acc(AggAcc::Count {
                        count: cnt,
                        nan_count: 0,
                    }),
                    AggKind::Sum => {
                        let lane = self.agg_to_sum[agg_idx].unwrap_or(0);
                        let sum = i128::from(self.words[base + 3 + lane] as i64);
                        GroupAggState::Acc(AggAcc::SumI64 {
                            count: cnt,
                            sum,
                            nan_count: 0,
                        })
                    }
                    AggKind::Avg => {
                        let lane = self.agg_to_sum[agg_idx].unwrap_or(0);
                        let sum = i128::from(self.words[base + 3 + lane] as i64);
                        GroupAggState::Acc(AggAcc::Avg(AvgAcc::Int {
                            count: cnt,
                            sum,
                            nan_count: 0,
                        }))
                    }
                    _ => GroupAggState::CountRows(cnt),
                };
                states.push(st);
            }
            out.push((hash, key, states));
        }
        self.words.fill(0);
        self.count = 0;
        out
    }

    /// Directly emits finalized [`GroupRow`]s without building a secondary hash table.
    pub fn emit_rows(&self, set_idx: usize, total_keys: usize, key_map: &[usize]) -> Vec<GroupRow> {
        let mut rows = Vec::with_capacity(self.count);
        for i in 0..self.cap {
            let base = i * self.stride;
            let cnt = self.words[base + 2] as i64;
            if cnt == 0 {
                continue;
            }
            let key = InlineKey16::new(self.words[base], self.words[base + 1]);
            let mut keys = vec![GroupVal::Null; total_keys];
            for (local_k, &global_k) in key_map.iter().enumerate() {
                keys[global_k] = self.pack.unpack_val(key, local_k, &self.key_specs[local_k]);
            }
            let mut aggs = Vec::with_capacity(self.agg_specs.len());
            for (agg_idx, a) in self.agg_specs.iter().enumerate() {
                let val = match a.kind {
                    AggKind::CountStar | AggKind::Count | AggKind::CountRows => GroupVal::I64(cnt),
                    AggKind::Sum => {
                        let lane = self.agg_to_sum[agg_idx].unwrap_or(0);
                        GroupVal::I64(self.words[base + 3 + lane] as i64)
                    }
                    AggKind::Avg => {
                        let lane = self.agg_to_sum[agg_idx].unwrap_or(0);
                        let sum = self.words[base + 3 + lane] as i64;
                        GroupVal::F64((sum as f64) / (cnt as f64))
                    }
                    _ => GroupVal::Null,
                };
                aggs.push(val);
            }
            rows.push(GroupRow {
                keys,
                aggs,
                set_idx,
            });
        }
        rows
    }
}
