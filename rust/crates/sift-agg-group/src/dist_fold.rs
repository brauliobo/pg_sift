//! `COUNT`/`SUM`/`AVG(DISTINCT)` phase machine (`Fast -> Spilled -> Finished`).
//!
//! Mirrors `src/agg/group/dist.c`, `dist_tiered.c`, and `dist_dict.c`:
//! - `Fast`: tracks `(gid, val)` pairs in `sift_ht::FusedDistinct` (for grouped `u64`
//!   `COUNT(DISTINCT)` fast path) or exact map for arbitrary-width / valued distincts.
//! - `Spilled`: once the group table spills (or distinct memory exceeds budget),
//!   migrates to canonical `(group_key_bytes, val)` pairs in `sift_ht::DistinctSet`
//!   so distinct counts remain exact across arbitrary group-table spills/replays.
//! - `Finished`: finalizes exact per-group `(count, sum_i128, sum_f64, nan_count)` results.

use std::collections::HashMap;

use sift_host::{Host, SiftError};
use sift_ht::{DistinctKey, DistinctSet, FusedDistinct, MemSpillStore};
use sift_vec::{ColVec, STRVIEW_INLINE_MAX, VecTag};

use crate::spec::{AggCallSpec, AggKind};

/// Lifecycle phase of distinct aggregate state (`AggDistPhase` in `src/agg/group/int.h`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum DistPhase {
    Fast = 0,
    Spilled = 1,
    Finished = 2,
}

/// Finalized distinct aggregate summary for one `(group, distinct_slot)`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DistResult {
    pub count: i64,
    pub sum_i128: i128,
    pub sum_f64: f64,
    pub nan_count: i64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ValPayload {
    None,
    I128(i128),
    F64(f64),
    Nan,
}

/// Per-distinct-aggregate folding engine managing `Fast -> Spilled -> Finished`.
#[derive(Debug)]
pub struct DistFoldEngine {
    phase: DistPhase,
    budget_bytes: usize,
    slots: Vec<DistSlotState>,
    spilled_set: Option<DistinctSet<MemSpillStore>>,
    spilled_results: HashMap<(u32, Vec<u8>), DistResult>,
    spilled_seen_vals: HashMap<(u32, Vec<u8>, Vec<u8>), ()>,
}

#[derive(Debug)]
struct DistSlotState {
    scale: i16,
    /// Grouped `u64` fast set (`sift_ht::FusedDistinct`) for integer `COUNT(DISTINCT)`.
    fused: Option<FusedDistinct>,
    /// Fast exact map for arbitrary-type or valued (`SUM`/`AVG`) distinct per `gid`.
    fast_exact: HashMap<(u32, Vec<u8>), ValPayload>,
    /// Per-gid results after `finish()`.
    fast_results: HashMap<u32, DistResult>,
}

impl DistFoldEngine {
    pub fn new(distinct_aggs: &[&AggCallSpec], budget_bytes: usize) -> Self {
        let mut slots = Vec::with_capacity(distinct_aggs.len());
        let per_slot_budget = budget_bytes.max(16 * 1024) / distinct_aggs.len().max(1);
        for spec in distinct_aggs {
            let use_fused = spec.kind == AggKind::CountDistinct
                && matches!(spec.arg_type, VecTag::I32 | VecTag::I64 | VecTag::Bool);
            let fused = use_fused.then(|| FusedDistinct::new(per_slot_budget));
            slots.push(DistSlotState {
                scale: spec.scale,
                fused,
                fast_exact: HashMap::new(),
                fast_results: HashMap::new(),
            });
        }
        Self {
            phase: DistPhase::Fast,
            budget_bytes: budget_bytes.max(16 * 1024),
            slots,
            spilled_set: None,
            spilled_results: HashMap::new(),
            spilled_seen_vals: HashMap::new(),
        }
    }

    #[inline]
    pub const fn phase(&self) -> DistPhase {
        self.phase
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Offers a single `(gid, group_key_bytes, row)` observation to distinct slot `slot_idx`.
    pub fn offer_row<H: Host>(
        &mut self,
        host: &H,
        slot_idx: usize,
        gid: u32,
        group_key: &[u8],
        col: &ColVec<'_>,
        row: usize,
    ) -> Result<(), SiftError> {
        if self.phase == DistPhase::Finished {
            return Err(SiftError::Invariant {
                msg: "DistFoldEngine::offer_row called after finish".to_owned(),
            });
        }
        let Some(slot) = self.slots.get_mut(slot_idx) else {
            return Ok(());
        };
        let is_nan = col.nan_at(row);
        if !is_nan && !col.valid_at(row) {
            return Ok(());
        }

        let mut dkey = DistinctKey::new();
        let payload = encode_distinct_val(col, row, slot.scale, &mut dkey);

        if self.phase == DistPhase::Fast {
            if let Some(fused) = slot.fused.as_mut()
                && let Some(v) = col.int_at(row)
            {
                if fused.add(gid, v as u64, 1) {
                    return Ok(());
                }
                // Fused table hit budget cap: transition to Spilled phase.
                self.spilled_set
                    .get_or_insert_with(|| DistinctSet::new(self.budget_bytes));
                self.phase = DistPhase::Spilled;
            } else {
                let estimated_bytes = slot.fast_exact.len() * 64;
                if estimated_bytes < self.budget_bytes {
                    slot.fast_exact
                        .entry((gid, dkey.as_bytes().to_vec()))
                        .or_insert(payload);
                    return Ok(());
                }
                self.spilled_set
                    .get_or_insert_with(|| DistinctSet::new(self.budget_bytes));
                self.phase = DistPhase::Spilled;
            }
        }

        self.record_spilled(host, slot_idx as u32, group_key, dkey.as_bytes(), payload)
    }

    /// Transitions from `Fast -> Spilled`, migrating all buffered `(gid, val)` pairs
    /// into canonical group-key-addressed spilled storage (`group_dist_spill`).
    pub fn transition_to_spilled<H: Host, F>(
        &mut self,
        host: &H,
        mut gid_to_key: F,
    ) -> Result<(), SiftError>
    where
        F: FnMut(u32) -> Vec<u8>,
    {
        if self.phase != DistPhase::Fast {
            return Ok(());
        }
        self.spilled_set
            .get_or_insert_with(|| DistinctSet::new(self.budget_bytes));

        let mut pending: Vec<(u32, Vec<u8>, Vec<u8>, ValPayload)> = Vec::new();
        for (slot_idx, slot) in self.slots.iter_mut().enumerate() {
            let sid = slot_idx as u32;
            if let Some(fused) = slot.fused.take() {
                fused.drain(|gid, val_u64, _mask| {
                    let gk = gid_to_key(gid);
                    let mut dk = DistinctKey::new();
                    dk.push_i64(val_u64 as i64);
                    pending.push((
                        sid,
                        gk,
                        dk.as_bytes().to_vec(),
                        ValPayload::I128(i128::from(val_u64 as i64)),
                    ));
                });
            }
            for ((gid, val_bytes), payload) in slot.fast_exact.drain() {
                let gk = gid_to_key(gid);
                pending.push((sid, gk, val_bytes, payload));
            }
        }

        self.phase = DistPhase::Spilled;
        for (sid, gk, vb, payload) in pending {
            self.record_spilled(host, sid, &gk, &vb, payload)?;
        }
        Ok(())
    }

    fn record_spilled<H: Host>(
        &mut self,
        host: &H,
        slot_id: u32,
        group_key: &[u8],
        val_bytes: &[u8],
        payload: ValPayload,
    ) -> Result<(), SiftError> {
        if let Some(ds) = self.spilled_set.as_mut() {
            let mut dk = DistinctKey::new();
            dk.push_bytes(group_key);
            dk.push_bytes(val_bytes);
            ds.add_key(host, slot_id, &dk)?;
        }

        let seen_key = (slot_id, group_key.to_vec(), val_bytes.to_vec());
        if self.spilled_seen_vals.insert(seen_key, ()).is_none() {
            let entry = self
                .spilled_results
                .entry((slot_id, group_key.to_vec()))
                .or_default();
            apply_payload(entry, payload);
        }
        Ok(())
    }

    /// Transitions to `Finished` and computes final per-group distinct summaries.
    pub fn finish<H: Host>(&mut self, host: &H) -> Result<(), SiftError> {
        if self.phase == DistPhase::Finished {
            return Ok(());
        }
        if let Some(ds) = self.spilled_set.as_mut() {
            ds.finish(host)?;
        }
        if self.phase == DistPhase::Fast {
            for slot in &mut self.slots {
                if let Some(mut fused) = slot.fused.take() {
                    let counts = fused.arm_counts();
                    for (gid, arms) in counts {
                        let entry = slot.fast_results.entry(gid).or_default();
                        entry.count += arms[0] as i64;
                    }
                }
                for ((gid, _val_bytes), payload) in slot.fast_exact.drain() {
                    let entry = slot.fast_results.entry(gid).or_default();
                    apply_payload(entry, payload);
                }
            }
        }
        self.phase = DistPhase::Finished;
        Ok(())
    }

    /// Looks up the finalized [`DistResult`] for `(slot_idx, gid, group_key)`.
    pub fn result_for(&self, slot_idx: usize, gid: u32, group_key: &[u8]) -> DistResult {
        if let Some(r) = self
            .spilled_results
            .get(&(slot_idx as u32, group_key.to_vec()))
        {
            return *r;
        }
        self.slots
            .get(slot_idx)
            .and_then(|s| s.fast_results.get(&gid).copied())
            .unwrap_or_default()
    }
}

fn apply_payload(res: &mut DistResult, payload: ValPayload) {
    res.count += 1;
    match payload {
        ValPayload::None => {}
        ValPayload::I128(v) => res.sum_i128 = res.sum_i128.wrapping_add(v),
        ValPayload::F64(v) => res.sum_f64 += v,
        ValPayload::Nan => res.nan_count += 1,
    }
}

fn encode_distinct_val(
    col: &ColVec<'_>,
    row: usize,
    scale: i16,
    out: &mut DistinctKey,
) -> ValPayload {
    if col.nan_at(row) {
        out.push_nan();
        return ValPayload::Nan;
    }
    if let Some(x) = col.int_at(row) {
        if scale > 0 || col.tag() == VecTag::Num64 {
            out.push_decimal(i128::from(x), scale);
        } else {
            out.push_i64(x);
        }
        return ValPayload::I128(i128::from(x));
    }
    if let Some(x) = col.i128_at(row) {
        out.push_decimal(x, scale);
        return ValPayload::I128(x);
    }
    if let Some(x) = col.f64_at(row) {
        out.push_f64(x);
        return ValPayload::F64(x);
    }
    let mut tmp = [0u8; STRVIEW_INLINE_MAX];
    if let Some(b) = col.str_at(row, &mut tmp) {
        out.push_bytes(b);
    } else {
        out.push_null();
    }
    ValPayload::None
}
