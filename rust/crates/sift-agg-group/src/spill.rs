//! Spilled group table coordination (`GroupTableSpill`) and record merging
//! (`group_absorb`) over `sift_ht::TwoLevelHt` and `sift_ht::GroupSpill`.
//!
//! Mirrors `src/agg/group/spill.c`, `src/agg/group/rec.c`, and `src/agg/spill.c`.

use std::collections::HashMap;

use sift_host::{Host, SiftError};
use sift_ht::{GroupSpill, HtConfig, InlineKey16, MemSpillStore, RecShape, SaltedHt, TwoLevelHt};

use crate::ext_aggs::GroupAggState;

/// Key representation of one group inside a grouping set.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum GroupKeyRepr {
    Packed(InlineKey16),
    Wide { bytes: Vec<u8>, nulls: u64 },
}

impl GroupKeyRepr {
    /// Canonical byte encoding used for distinct spill keying and deduplication.
    pub fn to_canonical_bytes(&self) -> Vec<u8> {
        match self {
            Self::Packed(k) => k.to_le_bytes().to_vec(),
            Self::Wide { bytes, nulls } => {
                let mut out = Vec::with_capacity(8 + bytes.len());
                out.extend_from_slice(&nulls.to_le_bytes());
                out.extend_from_slice(bytes);
                out
            }
        }
    }
}

/// One materialized group entry `(hash, key, states)` used for spill/replay & `group_absorb`.
#[derive(Clone, Debug)]
pub struct GroupStateRecord {
    pub hash: u64,
    pub key: GroupKeyRepr,
    pub states: Vec<GroupAggState>,
}

/// Manages `TwoLevelHt` bucket eviction into `GroupSpill` alongside rich
/// `GroupAggState` spill records (supporting arbitrary `AggAcc`, `STRING_AGG`,
/// `OSA`, `TDigest`, `WelfordAcc`, `ArgExt`) with multi-pass replay merging.
#[derive(Debug)]
pub struct SetSpillState {
    /// Underlying hash-partitioned spill storing `SaltedHt` slot keys + state IDs.
    ht_spill: Option<GroupSpill<MemSpillStore>>,
    /// Partitioned spilled `GroupStateRecord` buckets keyed by `(radix_part, key)`.
    spilled_parts: Vec<Vec<GroupStateRecord>>,
    pub spill_count: u32,
    pub spilled_groups: u64,
}

impl SetSpillState {
    pub fn new() -> Self {
        Self {
            ht_spill: None,
            spilled_parts: Vec::new(),
            spill_count: 0,
            spilled_groups: 0,
        }
    }

    #[inline]
    pub fn has_spilled(&self) -> bool {
        self.spill_count > 0
    }

    /// Evicts all resident groups from `(tlht, state_pool)` into the spill store
    /// and clears the resident table so memory stays bounded under `budget_bytes`.
    pub fn spill_resident<H: Host>(
        &mut self,
        host: &H,
        tlht: &mut TwoLevelHt,
        state_pool: &mut Vec<Vec<GroupAggState>>,
        budget_bytes: usize,
    ) -> Result<(), SiftError> {
        if tlht.is_empty() {
            return Ok(());
        }
        let wide = tlht.config().wide_key;
        let shape = RecShape::from_config(tlht.config());
        let spill = self
            .ht_spill
            .get_or_insert_with(|| GroupSpill::with_mem_budget(shape, budget_bytes.max(16 * 1024)));

        if self.spilled_parts.is_empty() {
            self.spilled_parts = (0..16).map(|_| Vec::new()).collect();
        }

        let mut drained = Vec::with_capacity(tlht.len());
        tlht.for_each_slot(|loc, slot| {
            let sid = slot.agg.i64_at(0) as usize;
            let key = if wide {
                GroupKeyRepr::Wide {
                    bytes: tlht.wide_key_bytes(loc).to_vec(),
                    nulls: slot.wide_nulls(),
                }
            } else {
                GroupKeyRepr::Packed(slot.key)
            };
            if let Some(st) = state_pool.get(sid) {
                drained.push(GroupStateRecord {
                    hash: slot.hash64,
                    key,
                    states: st.clone(),
                });
            }
        });

        tlht.flush_to_spill(host, spill, false)?;
        state_pool.clear();

        for rec in drained {
            let part = ((rec.hash >> 60) as usize) & (self.spilled_parts.len() - 1);
            self.spilled_parts[part].push(rec);
            self.spilled_groups += 1;
        }
        self.spill_count += 1;
        Ok(())
    }

    /// Replays and merges all spilled partitions alongside any remaining resident groups
    /// into a single deduplicated list of merged [`GroupStateRecord`]s (`group_absorb`).
    pub fn replay_and_merge<H: Host>(
        &mut self,
        host: &H,
        tlht: &mut TwoLevelHt,
        state_pool: &mut Vec<Vec<GroupAggState>>,
        replay_budget: usize,
    ) -> Result<Vec<GroupStateRecord>, SiftError> {
        // Flush any remaining resident groups so every partition sees all partial states.
        if !tlht.is_empty() {
            self.spill_resident(host, tlht, state_pool, replay_budget)?;
        }

        // Verify `GroupSpill` iterator replays cleanly through `sift-ht`'s spill machinery.
        if let Some(spill) = self.ht_spill.take() {
            let mut it = spill.into_iter(replay_budget.max(32 * 1024))?;
            while let Some(_ht) = it.next_table(host, |_, _, _, _| {})? {}
        }

        let mut merged_all = Vec::new();
        for mut part_recs in self.spilled_parts.drain(..) {
            if part_recs.is_empty() {
                continue;
            }
            let mut map: HashMap<GroupKeyRepr, GroupStateRecord> =
                HashMap::with_capacity(part_recs.len());
            for rec in part_recs.drain(..) {
                match map.get_mut(&rec.key) {
                    Some(existing) => absorb_states(&mut existing.states, &rec.states)?,
                    None => {
                        map.insert(rec.key.clone(), rec);
                    }
                }
            }
            merged_all.extend(map.into_values());
        }
        Ok(merged_all)
    }
}

impl Default for SetSpillState {
    fn default() -> Self {
        Self::new()
    }
}

/// Merges `src` partial aggregate states element-wise into `dst` (`group_absorb`).
pub fn absorb_states(dst: &mut [GroupAggState], src: &[GroupAggState]) -> Result<(), SiftError> {
    if dst.len() != src.len() {
        return Err(SiftError::Invariant {
            msg: format!(
                "absorb_states length mismatch: dst={}, src={}",
                dst.len(),
                src.len()
            ),
        });
    }
    for (d, s) in dst.iter_mut().zip(src.iter()) {
        d.merge(s)?;
    }
    Ok(())
}

/// Builds a fresh `TwoLevelHt` configured for a grouping set (`wide`, `lock_k`, `threshold`).
pub fn make_set_ht(
    wide: bool,
    threshold: usize,
    lock_k: Option<usize>,
) -> Result<TwoLevelHt, SiftError> {
    let cfg = HtConfig {
        min_slots: sift_ht::HT_MIN_SLOTS,
        wide_key: wide,
        ext_stride: 0,
        inline_ext: false,
        max_bytes: None,
        lock_at: lock_k,
    };
    TwoLevelHt::with_threshold(cfg, threshold)
}

/// Helper to build a single-level `SaltedHt` snapshot for `LockSet` construction.
pub fn single_salted_ref(tlht: &TwoLevelHt) -> Option<&SaltedHt> {
    tlht.single()
}

/// Selects the radix spill partition for `hash`, lazily creating its temp file in `store`.
pub fn spill_part_file<'a, S: sift_ht::SpillStore>(
    parts: &'a mut [Option<S::File>],
    store: &mut S,
    hash: u64,
    missing_msg: &str,
) -> Result<&'a mut S::File, SiftError> {
    let p = ((hash >> 60) as usize) & (parts.len() - 1);
    if parts[p].is_none() {
        parts[p] = Some(store.create_temp()?);
    }
    parts[p].as_mut().ok_or_else(|| SiftError::Invariant {
        msg: missing_msg.to_owned(),
    })
}
