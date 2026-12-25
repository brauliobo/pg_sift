//! Top-level `AggGroup` execution engine.
//!
//! Integrates:
//! - Cache-line `CompactTable` fast path with automatic promotion to `TwoLevelHt`
//! - `SaltedHt` -> 256-bucket `TwoLevelHt` escalation & partitioned `GroupSpill`
//! - Safe `FrozenRowSpill` statically materializing `BatchCol::ElidedByZoneProof` columns
//! - `LockSet` fast path for `LIMIT K` without `ORDER BY`
//! - `GROUPING SETS` / `ROLLUP` / `CUBE` single-set fold and rollup
//! - `COUNT`/`SUM`/`AVG(DISTINCT)` `Fast -> Spilled -> Finished` phase machine
//! - `FILTER (WHERE ...)` pivot with RAII `GroupFilterProofGuard`
//! - Pre-aggregated `CellBatch` merging (`merge_cells`), `absorb`, and ordered / Top-K emission.

use sift_host::{Host, SiftError};
use sift_ht::{TwoLevelHt, TwoLevelUpsert};
use sift_vec::{BatchCol, BatchSel, ColVec, FilterProofMask, ScanBatch, VecTag};

use crate::compact::CompactTable;
use crate::dist_fold::{DistFoldEngine, DistPhase};
use crate::emit::{
    collect_set_records, collect_set_records_cloned, decode_group_key, emit_all_sets,
};
use crate::ext_aggs::{GroupAggState, TextArena};
use crate::filter::{GroupFilterProofGuard, GroupFilterState};
use crate::frozen_rows::FrozenRowSpill;
use crate::gid_fold::{CellBatch, fold_gid_batch};
use crate::grouping_sets::{choose_fold_set, plan_rollup_schedule};
use crate::lock_k::LockSet;
use crate::order::{TopKGroups, sort_group_rows};
use crate::pack::{PackSpec, encode_wide_key_row, encode_wide_key_vals};
use crate::spec::{AggCallSpec, GroupRow, GroupSpec, GroupVal, KeySpec};
use crate::spill::{GroupKeyRepr, SetSpillState, absorb_states, make_set_ht, single_salted_ref};

/// Diagnostics reported by [`AggGroup::stats`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AggGroupStats {
    pub used_compact: bool,
    pub flushed_compact: bool,
    pub used_twolevel: bool,
    pub spilled_partitions: u32,
    pub frozen_rows_diverted: u64,
    pub frozen_cols_materialized: u64,
    pub used_single_set_fold: bool,
    pub lock_k_active: bool,
}

#[derive(Debug)]
pub(crate) struct AggSetState {
    pub(crate) set_idx: usize,
    pub(crate) mask: u64,
    pub(crate) key_map: Vec<usize>,
    pub(crate) pack: Option<PackSpec>,
    pub(crate) compact: Option<CompactTable>,
    pub(crate) compact_off: bool,
    pub(crate) tlht: Option<TwoLevelHt>,
    /// Ungrouped (`nk == 0`) plain accumulator state.
    pub(crate) plain: Option<Vec<GroupAggState>>,
    /// Per-group aggregate state pool indexed by `slot.agg.i64_at(0)`.
    pub(crate) states: Vec<Vec<GroupAggState>>,
    /// Canonical key bytes per `gid` for distinct spill migration.
    pub(crate) gid_keys: Vec<GroupKeyRepr>,
    pub(crate) spill: SetSpillState,
    pub(crate) dist: DistFoldEngine,
    pub(crate) lock: LockSet,
    pub(crate) frozen: bool,
}

impl AggSetState {
    fn new(
        set_idx: usize,
        mask: u64,
        spec: &GroupSpec,
        distinct_aggs: &[&AggCallSpec],
        use_compact: bool,
        lock_k: Option<usize>,
    ) -> Result<Self, SiftError> {
        let mut key_map = Vec::new();
        let mut set_keys = Vec::new();
        for (i, k) in spec.keys.iter().enumerate() {
            if i < 64 && ((mask >> i) & 1) != 0 {
                key_map.push(i);
                set_keys.push(k.clone());
            }
        }
        let nk = key_map.len();
        let pack = PackSpec::plan(&set_keys);
        let wide = nk > 0 && pack.is_none();

        let compact = if nk > 0
            && use_compact
            && lock_k.is_none()
            && distinct_aggs.is_empty()
            && CompactTable::is_eligible(&set_keys, &spec.aggs, !spec.filters.is_empty())
        {
            CompactTable::try_new(set_keys.clone(), spec.aggs.clone(), spec.budget_bytes)
        } else {
            None
        };

        let tlht = if nk > 0 {
            Some(make_set_ht(wide, spec.twolevel_threshold, lock_k)?)
        } else {
            None
        };

        let dist_budget = (spec.budget_bytes / 3).max(16 * 1024);
        let dist = DistFoldEngine::new(distinct_aggs, dist_budget);

        Ok(Self {
            set_idx,
            mask,
            key_map,
            pack,
            compact_off: compact.is_none(),
            compact,
            tlht,
            plain: None,
            states: Vec::new(),
            gid_keys: Vec::new(),
            spill: SetSpillState::new(),
            dist,
            lock: LockSet::new(),
            frozen: false,
        })
    }

    fn resident_bytes(&self) -> usize {
        let ht_b = self.tlht.as_ref().map_or(0, TwoLevelHt::memory_bytes);
        let cmp_b = self.compact.as_ref().map_or(0, CompactTable::memory_bytes);
        let st_b = self.states.len().saturating_mul(128);
        ht_b.saturating_add(cmp_b).saturating_add(st_b)
    }

    fn group_count(&self) -> usize {
        if self.key_map.is_empty() {
            usize::from(self.plain.is_some())
        } else if let Some(cmp) = &self.compact {
            cmp.len()
        } else {
            self.tlht.as_ref().map_or(0, TwoLevelHt::len)
        }
    }

    fn flush_compact(&mut self, stats: &mut AggGroupStats) -> Result<(), SiftError> {
        let Some(mut cmp) = self.compact.take() else {
            return Ok(());
        };
        self.compact_off = true;
        stats.flushed_compact = true;
        let drained = cmp.drain_to_states();
        let Some(tlht) = self.tlht.as_mut() else {
            return Ok(());
        };
        for (hash, key, st) in drained {
            let out = tlht.upsert(hash, key)?;
            if let Some(loc) = out.loc() {
                if out.is_inserted() {
                    let gid = self.states.len();
                    self.states.push(st);
                    self.gid_keys.push(GroupKeyRepr::Packed(key));
                    if let Some(slot) = tlht.slot_mut(loc) {
                        slot.agg.set_i64_at(0, gid as i64);
                    }
                } else if let Some(slot) = tlht.slot(loc) {
                    let gid = slot.agg.i64_at(0) as usize;
                    absorb_states(&mut self.states[gid], &st)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn ensure_plain(
        &mut self,
        aggs: &[AggCallSpec],
        agg_to_dist: &[Option<usize>],
    ) -> Result<&mut Vec<GroupAggState>, SiftError> {
        if self.plain.is_none() {
            let mut st = Vec::with_capacity(aggs.len());
            for (i, a) in aggs.iter().enumerate() {
                st.push(GroupAggState::new(
                    a,
                    self.mask,
                    agg_to_dist[i].unwrap_or(0),
                )?);
            }
            self.plain = Some(st);
        }
        self.plain.as_mut().ok_or_else(|| SiftError::Invariant {
            msg: "plain group state missing after init".to_owned(),
        })
    }
}

/// Top-level vectorized group aggregation engine (`SiftAggGroup`).
#[derive(Debug)]
pub struct AggGroup {
    spec: GroupSpec,
    sets: Vec<AggSetState>,
    fold_set: Option<usize>,
    fold_owed: bool,
    fold_off: bool,
    agg_to_dist: Vec<Option<usize>>,
    filters: GroupFilterState,
    text_arena: TextArena,
    frozen_rows: Option<FrozenRowSpill>,
    stats: AggGroupStats,
}

impl AggGroup {
    /// Creates a new `AggGroup` engine for `spec`.
    pub fn new(spec: GroupSpec) -> Result<Self, SiftError> {
        let filters = GroupFilterState::new(spec.filters.clone())?;
        let mut distinct_aggs: Vec<&AggCallSpec> = Vec::new();
        let mut agg_to_dist = Vec::with_capacity(spec.aggs.len());
        for a in &spec.aggs {
            if a.kind.is_distinct() {
                agg_to_dist.push(Some(distinct_aggs.len()));
                distinct_aggs.push(a);
            } else {
                agg_to_dist.push(None);
            }
        }

        let fold_set = choose_fold_set(&spec);
        let eff_sets = spec.effective_sets();
        let allow_lock = spec
            .lock_k
            .filter(|_| eff_sets.len() == 1 && distinct_aggs.is_empty());

        let mut sets = Vec::with_capacity(eff_sets.len());
        for (idx, &mask) in eff_sets.iter().enumerate() {
            let use_cmp = spec.enable_compact && fold_set.is_none();
            sets.push(AggSetState::new(
                idx,
                mask,
                &spec,
                &distinct_aggs,
                use_cmp,
                allow_lock,
            )?);
        }

        let stats = AggGroupStats {
            used_compact: sets.iter().any(|s| s.compact.is_some()),
            used_single_set_fold: fold_set.is_some(),
            ..AggGroupStats::default()
        };

        Ok(Self {
            spec,
            sets,
            fold_set,
            fold_owed: false,
            fold_off: false,
            agg_to_dist,
            filters,
            text_arena: TextArena::new(),
            frozen_rows: None,
            stats,
        })
    }

    #[inline]
    pub const fn spec(&self) -> &GroupSpec {
        &self.spec
    }

    #[inline]
    pub const fn stats(&self) -> AggGroupStats {
        self.stats
    }

    #[inline]
    pub fn filter_all_true(&self) -> FilterProofMask {
        self.filters.filter_all_true()
    }

    /// Enters a scoped granule `FILTER` all-true proof region.
    ///
    /// The returned RAII [`GroupFilterProofGuard`] automatically resets
    /// `filter_all_true` on drop (normal return or error exit).
    pub fn enter_filter_proof(&mut self, proof: FilterProofMask) -> GroupFilterProofGuard<'_> {
        self.filters.enter_filter_proof(proof)
    }

    /// Manually freezes the group tables so future unseen groups are diverted to
    /// [`FrozenRowSpill`]. Also triggered automatically when `prefer_frozen_rows` is
    /// enabled and resident memory exceeds `budget_bytes`.
    pub fn freeze(&mut self, col_tags: Vec<VecTag>, col_scales: Vec<i16>) {
        self.fold_off = true;
        for s in &mut self.sets {
            let _ = s.flush_compact(&mut self.stats);
            s.frozen = true;
        }
        if self.frozen_rows.is_none() {
            self.frozen_rows = Some(FrozenRowSpill::with_mem_store(col_tags, col_scales));
        }
    }

    /// Folds one [`ScanBatch`] into all active grouping sets, accepting a lazy
    /// `loader` for any `BatchCol::ElidedByZoneProof` columns.
    ///
    /// If frozen-row spill diverts any row, `FrozenRowSpill::divert_rows` statically
    /// materializes every zone-elided column via `loader` before serialization!
    pub fn update<'a, H, F>(
        &mut self,
        host: &H,
        batch: &mut ScanBatch<'a>,
        mut loader: F,
    ) -> Result<(), SiftError>
    where
        H: Host,
        F: FnMut(u16, VecTag) -> Result<ColVec<'a>, SiftError>,
    {
        if batch.sel.is_empty() {
            return Ok(());
        }

        let batch_proof = batch.filter_all_true();
        let combined_proof = FilterProofMask(self.filters.filter_all_true().0 | batch_proof.0);

        // Materialize any elided column that is NOT covered by an active all-true proof
        // or is needed as a key/aggregate input.
        let mut needed = vec![false; batch.cols.len()];
        for k in &self.spec.keys {
            if k.col_idx < needed.len() {
                needed[k.col_idx] = true;
            }
        }
        for a in &self.spec.aggs {
            if let Some(c) = a.arg_col
                && c < needed.len()
            {
                needed[c] = true;
            }
            if let Some(c) = a.arg2_col
                && c < needed.len()
            {
                needed[c] = true;
            }
        }
        for (f_idx, clause) in self.filters.clauses().iter().enumerate() {
            if !combined_proof.contains_clause(f_idx) {
                for p in &clause.preds {
                    if p.col < needed.len() {
                        needed[p.col] = true;
                    }
                }
            }
        }

        let mut ready_cols = Vec::with_capacity(batch.cols.len());
        for (i, col) in batch.cols.iter_mut().enumerate() {
            if needed[i] {
                ready_cols.push(*col.ensure_ready(&mut loader)?);
            } else if let Some(v) = col.as_ready() {
                ready_cols.push(*v);
            } else {
                ready_cols.push(ColVec::all_valid(
                    sift_vec::ColData::Const(sift_vec::ConstVal::Null),
                    0,
                ));
            }
        }

        self.filters
            .eval_batch(&ready_cols, &batch.sel, batch_proof)?;

        let only_set = if let Some(fs) = self.fold_set
            && !self.fold_off
        {
            self.fold_owed = true;
            Some(fs)
        } else {
            None
        };

        let mut diverted_rows: Vec<u16> = Vec::new();
        let mut diverted_hashes: Vec<u64> = Vec::new();

        for s_idx in 0..self.sets.len() {
            if only_set.is_some_and(|only| only != s_idx) {
                continue;
            }
            self.update_set(
                host,
                s_idx,
                &ready_cols,
                &batch.sel,
                &mut diverted_rows,
                &mut diverted_hashes,
            )?;
        }

        if !diverted_rows.is_empty() {
            let tags: Vec<VecTag> = batch.cols.iter().map(BatchCol::tag).collect();
            let scales: Vec<i16> = batch
                .cols
                .iter()
                .map(|c| c.as_ready().map_or(0, |v| v.data.scale()))
                .collect();
            let spill = self
                .frozen_rows
                .get_or_insert_with(|| FrozenRowSpill::with_mem_store(tags, scales));
            // Statically materializes ALL remaining `ElidedByZoneProof` columns!
            spill.divert_rows(&mut batch.cols, &diverted_rows, &diverted_hashes, loader)?;
            self.stats.frozen_rows_diverted = spill.stats().rows_diverted;
            self.stats.frozen_cols_materialized = spill.stats().columns_materialized;
        }

        Ok(())
    }

    fn update_set<H: Host>(
        &mut self,
        host: &H,
        s_idx: usize,
        cols: &[ColVec<'_>],
        bs: &BatchSel,
        diverted_rows: &mut Vec<u16>,
        diverted_hashes: &mut Vec<u64>,
    ) -> Result<(), SiftError> {
        // Ungrouped set (nk == 0).
        if self.sets[s_idx].key_map.is_empty() {
            let _ = self.sets[s_idx].ensure_plain(&self.spec.aggs, &self.agg_to_dist)?;
            for r in bs.iter() {
                let row = usize::from(r);
                for (agg_idx, a) in self.spec.aggs.iter().enumerate() {
                    if !self.filters.row_passes(a.filter_idx, row) {
                        continue;
                    }
                    if let Some(dslot) = self.agg_to_dist[agg_idx] {
                        if let Some(cidx) = a.arg_col {
                            self.sets[s_idx].dist.offer_row(
                                host,
                                dslot,
                                0,
                                &[],
                                &cols[cidx],
                                row,
                            )?;
                        }
                    } else if let Some(plain) = self.sets[s_idx].plain.as_mut() {
                        plain[agg_idx].fold_row(a, cols, row, &mut self.text_arena)?;
                    }
                }
            }
            return Ok(());
        }

        // Fast path: cache-line CompactTable.
        if let Some(cmp) = self.sets[s_idx].compact.as_mut() {
            if cmp.try_fold_batch(cols, bs) {
                return Ok(());
            }
            self.sets[s_idx].flush_compact(&mut self.stats)?;
        }

        // Optional LockSet pre-filter for LIMIT K once locked.
        let mut active_mask = bs.mask;
        active_mask.mask_tail(bs.n_raw);
        if let Some(lock_k) = self.spec.lock_k {
            let s = &mut self.sets[s_idx];
            if !s.lock.is_built()
                && s.tlht.as_ref().is_some_and(|t| t.len() >= lock_k)
                && let Some(single) = s.tlht.as_ref().and_then(single_salted_ref)
            {
                let key0_int = matches!(
                    self.spec.keys[s.key_map[0]].tag,
                    VecTag::Bool | VecTag::I32 | VecTag::I64
                );
                s.lock.build_from_ht(single, s.pack.as_ref(), key0_int);
                self.stats.lock_k_active = true;
            }
            if s.lock.is_usable() {
                let k0 = &cols[self.spec.keys[s.key_map[0]].col_idx];
                let (filtered, cnt) = s.lock.filter_rows(k0, &active_mask, bs.n_raw);
                if cnt == 0 {
                    return Ok(());
                }
                active_mask = filtered;
            }
        }

        let key_map = self.sets[s_idx].key_map.clone();
        let key_specs_owned: Vec<KeySpec> = key_map
            .iter()
            .map(|&ki| self.spec.keys[ki].clone())
            .collect();
        let mut sel = Vec::with_capacity(usize::from(bs.n_active));
        let mut gids = Vec::with_capacity(usize::from(bs.n_active));
        let mut wbuf = Vec::with_capacity(64);

        for r in active_mask.iter_ones(bs.n_raw) {
            let row = usize::from(r);
            let (hash, repr) = encode_set_row_key(
                self.sets[s_idx].pack.as_ref(),
                &key_specs_owned,
                cols,
                row,
                &mut wbuf,
            );

            let frozen = self.sets[s_idx].frozen;
            let gid_opt = self.upsert_group(s_idx, hash, &repr, frozen)?;
            if let Some(gid) = gid_opt {
                sel.push(r);
                gids.push(gid);
                // Offer distinct values immediately.
                if !self.sets[s_idx].dist.is_empty() {
                    let gkey_bytes = self.sets[s_idx].gid_keys[gid].to_canonical_bytes();
                    for (agg_idx, a) in self.spec.aggs.iter().enumerate() {
                        if let Some(dslot) = self.agg_to_dist[agg_idx]
                            && self.filters.row_passes(a.filter_idx, row)
                            && let Some(cidx) = a.arg_col
                        {
                            self.sets[s_idx].dist.offer_row(
                                host,
                                dslot,
                                gid as u32,
                                &gkey_bytes,
                                &cols[cidx],
                                row,
                            )?;
                        }
                    }
                }
            } else if frozen {
                diverted_rows.push(r);
                diverted_hashes.push(hash);
            }
        }

        if !sel.is_empty() {
            fold_gid_batch(
                &self.spec.aggs,
                cols,
                &sel,
                &gids,
                &mut self.sets[s_idx].states,
                &self.filters,
                &mut self.text_arena,
            )?;
        }

        if self.sets[s_idx]
            .tlht
            .as_ref()
            .is_some_and(TwoLevelHt::is_two_level)
        {
            self.stats.used_twolevel = true;
        }

        // Enforce memory budget via spill or frozen-row diversion.
        let total_mem = self.resident_bytes();
        if total_mem > self.spec.budget_bytes && !self.sets[s_idx].frozen {
            if self.spec.prefer_frozen_rows {
                self.sets[s_idx].frozen = true;
                self.fold_off = true;
            } else {
                self.spill_set(host, s_idx)?;
            }
        }
        Ok(())
    }

    fn upsert_group(
        &mut self,
        s_idx: usize,
        hash: u64,
        repr: &GroupKeyRepr,
        frozen: bool,
    ) -> Result<Option<usize>, SiftError> {
        let s = &mut self.sets[s_idx];
        let Some(tlht) = s.tlht.as_mut() else {
            return Ok(None);
        };

        if frozen {
            let loc = match repr {
                GroupKeyRepr::Packed(k) => tlht.find(hash, *k),
                GroupKeyRepr::Wide { bytes, nulls } => tlht.find_wide(hash, bytes, *nulls),
            };
            return Ok(loc.and_then(|l| tlht.slot(l).map(|sl| sl.agg.i64_at(0) as usize)));
        }

        let outcome = match repr {
            GroupKeyRepr::Packed(k) => tlht.upsert(hash, *k)?,
            GroupKeyRepr::Wide { bytes, nulls } => tlht.upsert_wide(hash, bytes, *nulls)?,
        };
        match outcome {
            TwoLevelUpsert::Locked => Ok(None),
            TwoLevelUpsert::Found(loc) => Ok(tlht.slot(loc).map(|sl| sl.agg.i64_at(0) as usize)),
            TwoLevelUpsert::Inserted(loc) => {
                let gid = s.states.len();
                let mut st = Vec::with_capacity(self.spec.aggs.len());
                for (i, a) in self.spec.aggs.iter().enumerate() {
                    st.push(GroupAggState::new(
                        a,
                        s.mask,
                        self.agg_to_dist[i].unwrap_or(0),
                    )?);
                }
                s.states.push(st);
                s.gid_keys.push(repr.clone());
                if let Some(sl) = tlht.slot_mut(loc) {
                    sl.agg.set_i64_at(0, gid as i64);
                }
                Ok(Some(gid))
            }
        }
    }

    fn spill_set<H: Host>(&mut self, host: &H, s_idx: usize) -> Result<(), SiftError> {
        let s = &mut self.sets[s_idx];
        if s.dist.phase() == DistPhase::Fast && !s.dist.is_empty() {
            let keys_ref = &s.gid_keys;
            s.dist.transition_to_spilled(host, |gid| {
                keys_ref
                    .get(gid as usize)
                    .map_or_else(Vec::new, GroupKeyRepr::to_canonical_bytes)
            })?;
        }
        if let Some(tlht) = s.tlht.as_mut() {
            s.spill
                .spill_resident(host, tlht, &mut s.states, self.spec.budget_bytes)?;
            s.gid_keys.clear();
            self.stats.spilled_partitions += 1;
        }
        Ok(())
    }

    fn resident_bytes(&self) -> usize {
        self.sets
            .iter()
            .map(AggSetState::resident_bytes)
            .sum::<usize>()
            .saturating_add(self.text_arena.bytes_used())
    }

    /// Merges a pre-aggregated [`CellBatch`] directly into groups (`merge_cells`).
    pub fn merge_cells<H: Host>(
        &mut self,
        host: &H,
        key_cols: &[ColVec<'_>],
        cells: &CellBatch,
    ) -> Result<(), SiftError> {
        if cells.sel.is_empty() {
            return Ok(());
        }
        let only_set = if let Some(fs) = self.fold_set
            && !self.fold_off
        {
            self.fold_owed = true;
            Some(fs)
        } else {
            None
        };

        for s_idx in 0..self.sets.len() {
            if only_set.is_some_and(|only| only != s_idx) {
                continue;
            }
            self.sets[s_idx].flush_compact(&mut self.stats)?;
            if self.sets[s_idx].key_map.is_empty() {
                let plain = self.sets[s_idx].ensure_plain(&self.spec.aggs, &self.agg_to_dist)?;
                for r in cells.sel.iter() {
                    absorb_states(plain, &cells.cell_states[usize::from(r)])?;
                }
                continue;
            }

            let key_map = self.sets[s_idx].key_map.clone();
            let kspecs_owned: Vec<KeySpec> = key_map
                .iter()
                .map(|&ki| self.spec.keys[ki].clone())
                .collect();
            let mut wbuf = Vec::new();

            for r in cells.sel.iter() {
                let row = usize::from(r);
                let (hash, repr) = encode_set_row_key(
                    self.sets[s_idx].pack.as_ref(),
                    &kspecs_owned,
                    key_cols,
                    row,
                    &mut wbuf,
                );
                if let Some(gid) = self.upsert_group(s_idx, hash, &repr, false)? {
                    absorb_states(&mut self.sets[s_idx].states[gid], &cells.cell_states[row])?;
                }
            }

            if self.resident_bytes() > self.spec.budget_bytes {
                self.spill_set(host, s_idx)?;
            }
        }
        Ok(())
    }

    /// Absorbs all partial groups from another `AggGroup` with the same [`GroupSpec`]
    /// (`group_absorb`, used for parallel worker combination).
    pub fn absorb<H: Host>(&mut self, host: &H, mut other: Self) -> Result<(), SiftError> {
        self.settle_grouping_sets(host)?;
        other.settle_grouping_sets(host)?;
        self.fold_off = true;

        for s_idx in 0..self.sets.len() {
            self.sets[s_idx].flush_compact(&mut self.stats)?;
            other.sets[s_idx].flush_compact(&mut other.stats)?;

            if self.sets[s_idx].key_map.is_empty() {
                if let Some(src_plain) = other.sets[s_idx].plain.take() {
                    let dst_plain =
                        self.sets[s_idx].ensure_plain(&self.spec.aggs, &self.agg_to_dist)?;
                    absorb_states(dst_plain, &src_plain)?;
                }
                continue;
            }

            let src_recs =
                collect_set_records(host, &mut other.sets[s_idx], self.spec.budget_bytes)?;
            for rec in src_recs {
                if let Some(gid) = self.upsert_group(s_idx, rec.hash, &rec.key, false)? {
                    absorb_states(&mut self.sets[s_idx].states[gid], &rec.states)?;
                }
            }
        }
        Ok(())
    }

    /// Settles single-set `GROUPING SETS` / `ROLLUP` / `CUBE` rollups.
    fn settle_grouping_sets<H: Host>(&mut self, host: &H) -> Result<(), SiftError> {
        let Some(fold_idx) = self.fold_set else {
            return Ok(());
        };
        if !self.fold_owed {
            return Ok(());
        }
        self.fold_owed = false;

        let masks: Vec<u64> = self.sets.iter().map(|s| s.mask).collect();
        let counts: Vec<usize> = self.sets.iter().map(AggSetState::group_count).collect();
        let schedule = plan_rollup_schedule(&masks, fold_idx, &counts);

        for (parent_idx, target_idx) in schedule {
            let parent_recs = collect_set_records_cloned(
                host,
                &mut self.sets[parent_idx],
                self.spec.budget_bytes,
            )?;
            let parent_key_map = self.sets[parent_idx].key_map.clone();
            let parent_pack = self.sets[parent_idx].pack.clone();
            let parent_specs_owned: Vec<KeySpec> = parent_key_map
                .iter()
                .map(|&ki| self.spec.keys[ki].clone())
                .collect();
            let parent_specs: Vec<&KeySpec> = parent_specs_owned.iter().collect();

            let target_key_map = self.sets[target_idx].key_map.clone();
            let target_specs_owned: Vec<KeySpec> = target_key_map
                .iter()
                .map(|&ki| self.spec.keys[ki].clone())
                .collect();
            let target_specs: Vec<&KeySpec> = target_specs_owned.iter().collect();

            // Map each target key to its position inside parent's decoded key vector.
            let mut pos_in_parent = Vec::with_capacity(target_key_map.len());
            for &tk in &target_key_map {
                let pos = parent_key_map
                    .iter()
                    .position(|&pk| pk == tk)
                    .ok_or_else(|| SiftError::Invariant {
                        msg: format!("target key {tk} missing from parent grouping set"),
                    })?;
                pos_in_parent.push(pos);
            }

            let mut wbuf = Vec::new();
            for rec in parent_recs {
                if target_key_map.is_empty() {
                    let plain =
                        self.sets[target_idx].ensure_plain(&self.spec.aggs, &self.agg_to_dist)?;
                    absorb_states(plain, &rec.states)?;
                    continue;
                }
                let decoded = decode_group_key(&rec.key, parent_pack.as_ref(), &parent_specs)?;
                let sub_vals: Vec<&GroupVal> = pos_in_parent.iter().map(|&p| &decoded[p]).collect();

                let (hash, repr) = if let Some(tpack) = &self.sets[target_idx].pack {
                    let ints: Vec<Option<i64>> = sub_vals.iter().map(|v| v.as_i64()).collect();
                    let (h, k) = tpack.pack_values(&ints);
                    (h, GroupKeyRepr::Packed(k))
                } else {
                    let (h, nulls) = encode_wide_key_vals(&sub_vals, &target_specs, &mut wbuf);
                    (
                        h,
                        GroupKeyRepr::Wide {
                            bytes: wbuf.clone(),
                            nulls,
                        },
                    )
                };

                if let Some(gid) = self.upsert_group(target_idx, hash, &repr, false)? {
                    absorb_states(&mut self.sets[target_idx].states[gid], &rec.states)?;
                }
            }
        }
        Ok(())
    }

    /// Finalizes all grouping sets, replays any spilled partitions and frozen rows,
    /// finishes distinct sets, applies ordering / Top-K, and returns emitted [`GroupRow`]s.
    pub fn finalize<H: Host>(&mut self, host: &H) -> Result<Vec<GroupRow>, SiftError> {
        self.settle_grouping_sets(host)?;

        let mut all_rows = emit_all_sets(host, &self.spec, &mut self.sets, &self.agg_to_dist)?;

        // Replay diverted frozen rows with `FilterProofMask::NONE` (all elided columns were
        // materialized at divert time).
        if let Some(mut fspill) = self.frozen_rows.take() {
            let replayed = fspill.drain_replay_batches()?;
            self.stats.frozen_rows_diverted = fspill.stats().rows_diverted;
            self.stats.frozen_cols_materialized = fspill.stats().columns_materialized;
            if !replayed.is_empty() {
                let mut replay_spec = self.spec.clone();
                replay_spec.prefer_frozen_rows = false;
                replay_spec.order_by.clear();
                replay_spec.topk = None;
                let mut replay_group = Self::new(replay_spec)?;
                for rb in &replayed {
                    let mut scratches: Vec<Vec<sift_vec::StrView<'_>>> =
                        (0..rb.cols.len()).map(|_| Vec::new()).collect();
                    let bcols: Vec<BatchCol<'_>> = rb
                        .cols
                        .iter()
                        .zip(scratches.iter_mut())
                        .map(|(oc, sc)| BatchCol::ready(oc.as_col_vec(sc)))
                        .collect();
                    let mut sbatch = ScanBatch::new(rb.sel.clone(), bcols);
                    replay_group.update(host, &mut sbatch, |col_id, tag| {
                        Err(SiftError::Invariant {
                            msg: format!(
                                "unexpected elided column {col_id} ({tag:?}) during frozen row replay"
                            ),
                        })
                    })?;
                }
                let extra = replay_group.finalize(host)?;
                all_rows.extend(extra);
            }
        }

        if let Some(k) = self.spec.topk {
            let mut tk = TopKGroups::new(k, self.spec.order_by.clone());
            for row in all_rows {
                tk.push(row);
            }
            return Ok(tk.into_sorted_vec());
        }

        if !self.spec.order_by.is_empty() {
            sort_group_rows(&mut all_rows, &self.spec.order_by);
        }

        Ok(all_rows)
    }
}

fn encode_set_row_key(
    pack: Option<&PackSpec>,
    key_specs: &[KeySpec],
    cols: &[ColVec<'_>],
    row: usize,
    wbuf: &mut Vec<u8>,
) -> (u64, GroupKeyRepr) {
    let kcols: Vec<&ColVec<'_>> = key_specs.iter().map(|k| &cols[k.col_idx]).collect();
    if let Some(ps) = pack {
        let (h, k) = ps.pack_row(&kcols, row);
        (h, GroupKeyRepr::Packed(k))
    } else {
        let refs: Vec<&KeySpec> = key_specs.iter().collect();
        let (h, nulls) = encode_wide_key_row(&kcols, &refs, row, wbuf);
        (
            h,
            GroupKeyRepr::Wide {
                bytes: wbuf.clone(),
                nulls,
            },
        )
    }
}
