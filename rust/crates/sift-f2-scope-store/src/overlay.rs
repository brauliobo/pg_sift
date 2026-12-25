//! Live MVCC Scope Overlay (`ScopeOverlay`), Granule Scan Router (`ScopeRouter`),
//! and Member/Pair Lookup (`PairProbe` / `ScopeMemberLookup`) matching
//! `src/col/f2/scope/{over.c,over_delta.c,over_dv.c,route.h,route.c,probe.h,probe.c,members.h,members.c}`.

use std::collections::{BTreeMap, BTreeSet};

use sift_f2_cube::assemble::ScopeObject;
use sift_f2_cube::shape::{
    SIFT_SLA_FLOAT, ScopeRowInput, SiftScopeCubeAcc, SiftScopeNeedMask, SiftScopeShape,
};
use sift_f2_wire::meas_mask::SiftMeasMask;
use sift_host::SiftError;

use crate::ScopeCodec;

use crate::chunk_tree::ChunkTree;
use crate::delta_journal::{DeltaJournal, ScopeAbsorbed};
use crate::hot_cache::HotCache;
use crate::lineage::BridgePin;

/// 60% granule selectivity cutoff (`route.h`): above this, routing prunes too
/// little so queries scan all granules directly.
pub const SCOPE_ROUTER_MAX_PCT: u64 = 60;

// ---------------------------------------------------------------------------
// PairProbe & ScopeMemberLookup (`probe.h` / `members.h`)
// ---------------------------------------------------------------------------

/// One `(member, scope_key)` ownership pair.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct PairRow {
    pub member: i64,
    pub scope_key: i64,
}

/// Sorted, deduplicated `(member, scope_key)` pair map for O(log N) probes
/// (`SiftScopePairMap` / `probe.h`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PairProbe {
    by_member: Vec<PairRow>,
    by_key: Vec<(i64, i64)>, // (scope_key, member)
}

impl PairProbe {
    pub fn from_pairs(mut pairs: Vec<PairRow>) -> Self {
        pairs.sort_unstable();
        pairs.dedup();
        let mut by_key: Vec<(i64, i64)> = pairs.iter().map(|p| (p.scope_key, p.member)).collect();
        by_key.sort_unstable();
        Self {
            by_member: pairs,
            by_key,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.by_member.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.by_member.is_empty()
    }

    /// Returns all scope keys owned by `member` in ascending order.
    pub fn keys_for_member(&self, member: i64) -> Vec<i64> {
        let start = self.by_member.partition_point(|p| p.member < member);
        let mut out = Vec::new();
        for p in &self.by_member[start..] {
            if p.member != member {
                break;
            }
            out.push(p.scope_key);
        }
        out
    }

    /// Returns true iff `scope_key` owns `member` (`sift_f2_scope_owns_cell`).
    pub fn owns_member(&self, scope_key: i64, member: i64) -> bool {
        self.by_member
            .binary_search(&PairRow { member, scope_key })
            .is_ok()
    }

    /// Returns sorted distinct members belonging to any key in `scope_keys`.
    pub fn members_for_keys(&self, scope_keys: &[i64]) -> Vec<i64> {
        let mut set = BTreeSet::new();
        for &key in scope_keys {
            let start = self.by_key.partition_point(|&(k, _)| k < key);
            for &(k, m) in &self.by_key[start..] {
                if k != key {
                    break;
                }
                set.insert(m);
            }
        }
        set.into_iter().collect()
    }

    /// Returns sorted distinct scope keys affected by `changed_members`.
    pub fn affected_keys(&self, changed_members: &[i64]) -> Vec<i64> {
        let mut set = BTreeSet::new();
        for &m in changed_members {
            for k in self.keys_for_member(m) {
                set.insert(k);
            }
        }
        set.into_iter().collect()
    }
}

/// Snapshot-consistent member lookup pairing a base [`PairProbe`] with live
/// uncommitted pair additions/removals (`members.h`).
#[derive(Clone, Debug, Default)]
pub struct ScopeMemberLookup {
    base: PairProbe,
    added: BTreeSet<PairRow>,
    removed: BTreeSet<PairRow>,
}

impl ScopeMemberLookup {
    pub fn new(base: PairProbe) -> Self {
        Self {
            base,
            added: BTreeSet::new(),
            removed: BTreeSet::new(),
        }
    }

    pub fn add_pair(&mut self, member: i64, scope_key: i64) {
        let p = PairRow { member, scope_key };
        self.removed.remove(&p);
        self.added.insert(p);
    }

    pub fn remove_pair(&mut self, member: i64, scope_key: i64) {
        let p = PairRow { member, scope_key };
        self.added.remove(&p);
        self.removed.insert(p);
    }

    pub fn owns_member(&self, scope_key: i64, member: i64) -> bool {
        let p = PairRow { member, scope_key };
        if self.removed.contains(&p) {
            return false;
        }
        self.added.contains(&p) || self.base.owns_member(scope_key, member)
    }

    pub fn keys_for_member(&self, member: i64) -> Vec<i64> {
        let mut set: BTreeSet<i64> = self.base.keys_for_member(member).into_iter().collect();
        for p in &self.removed {
            if p.member == member {
                set.remove(&p.scope_key);
            }
        }
        for p in &self.added {
            if p.member == member {
                set.insert(p.scope_key);
            }
        }
        set.into_iter().collect()
    }
}

// ---------------------------------------------------------------------------
// ScopeRouter (`route.h` / `route.c`)
// ---------------------------------------------------------------------------

/// Per-part granule run descriptor in [`ScopeRouter`] (`SiftScopeRoutePart`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeRoutePart {
    pub part_gen: u64,
    pub base: u32,
    pub phys_first: u32,
    pub ngranules: u32,
    pub wanted: bool,
}

/// Granule-level scan router derived from a scope summary (`SiftScopeRouter`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeRouter {
    pub parts: Vec<ScopeRoutePart>,
    pub total_granules: u32,
    pub wanted_granules: BTreeSet<u32>,
}

impl ScopeRouter {
    /// Builds a router if the selected granules are `<= 60%` of `total_granules`
    /// (`route.h` cutoff). Returns `None` when routing would prune too little.
    pub fn build(
        mut parts: Vec<ScopeRoutePart>,
        total_granules: u32,
        wanted_granules: BTreeSet<u32>,
    ) -> Option<Self> {
        if total_granules == 0 {
            return None;
        }
        let wanted_cnt = wanted_granules.len() as u64;
        if wanted_cnt.saturating_mul(100) > u64::from(total_granules) * SCOPE_ROUTER_MAX_PCT {
            return None;
        }
        parts.sort_by_key(|p| (p.part_gen, p.phys_first));
        for p in &mut parts {
            p.wanted = (p.base..p.base + p.ngranules).any(|g| wanted_granules.contains(&g));
        }
        Some(Self {
            parts,
            total_granules,
            wanted_granules,
        })
    }

    /// Returns `true` if `part_gen` should be scanned (parts absent from the
    /// summary — e.g. post-watermark parts — are ALWAYS wanted!).
    pub fn wants_part(&self, part_gen: u64) -> bool {
        let mut found_any = false;
        for p in &self.parts {
            if p.part_gen == part_gen {
                found_any = true;
                if p.wanted {
                    return true;
                }
            }
        }
        !found_any
    }

    /// Returns `true` if physical `granule` of `part_gen` must be scanned.
    pub fn wants_granule(&self, part_gen: u64, granule: u32) -> bool {
        let mut found_part = false;
        for p in &self.parts {
            if p.part_gen == part_gen {
                found_part = true;
                if granule >= p.phys_first && granule < p.phys_first + p.ngranules {
                    let global_g = p.base + (granule - p.phys_first);
                    return self.wanted_granules.contains(&global_g);
                }
            }
        }
        !found_part
    }

    /// Filters `[lo, hi)` granule spans for `part_gen` to only those intersecting wanted granules.
    pub fn filter_spans(&self, part_gen: u64, spans: &[(u32, u32)]) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        for &(lo, hi) in spans {
            let mut cur_start = None;
            for g in lo..hi {
                if self.wants_granule(part_gen, g) {
                    cur_start.get_or_insert(g);
                } else if let Some(s) = cur_start.take() {
                    out.push((s, g));
                }
            }
            if let Some(s) = cur_start {
                out.push((s, hi));
            }
        }
        out
    }

    /// Intersects two routers (`sift_scope_router_intersect`).
    pub fn intersect(&self, other: &Self) -> Self {
        let wanted_granules: BTreeSet<u32> = self
            .wanted_granules
            .intersection(&other.wanted_granules)
            .copied()
            .collect();
        let mut parts = self.parts.clone();
        for p in &mut parts {
            p.wanted = (p.base..p.base + p.ngranules).any(|g| wanted_granules.contains(&g));
        }
        Self {
            parts,
            total_granules: self.total_granules.min(other.total_granules),
            wanted_granules,
        }
    }
}

// ---------------------------------------------------------------------------
// Live MVCC Scope Overlay (`ScopeOverlay`)
// ---------------------------------------------------------------------------

/// Uncommitted or post-watermark added row overlaid onto a scope cube.
#[derive(Clone, Debug)]
pub struct LiveAddedRow {
    pub part_gen: u64,
    pub member: i64,
    pub time: Option<i64>,
    pub meas: Vec<Option<Result<i64, ()>>>,
    pub dims: Vec<i64>,
    pub dsets: Vec<Option<i64>>,
}

/// Live DV-deleted row to subtract from a committed scope cube unless already absorbed.
#[derive(Clone, Debug)]
pub struct LiveDeletedRow {
    pub part_gen: u64,
    pub granule: u32,
    pub row: u16,
    pub member: i64,
    pub time: Option<i64>,
    pub meas: Vec<Option<i64>>,
}

/// Live column-delta measure update (`old_val -> new_val`) unless already absorbed.
#[derive(Clone, Debug)]
pub struct LiveMeasurePatch {
    pub part_gen: u64,
    pub granule: u32,
    pub row: u16,
    pub attnum: i16,
    pub member: i64,
    pub meas_idx: usize,
    pub old_val: Option<i64>,
    pub new_val: Option<i64>,
}

/// Query options for [`ScopeOverlay::query_key`].
#[derive(Copy, Clone, Debug)]
pub struct OverlayQuery {
    pub scope_key: i64,
    pub need: SiftScopeNeedMask,
    pub need_exact_minmax: bool,
}

/// Result of resolving a scope key across committed chunks + delta journal + live deltas.
#[derive(Clone, Debug)]
pub struct LiveOverlayResult {
    pub cube: Option<SiftScopeCubeAcc>,
    /// False if a live delete/patch invalidated a needed min/max extremum without a
    /// known runner-up (signaling caller to fall back to granule scan for exact extrema).
    pub exact: bool,
    pub applied_added: u64,
    pub applied_deletes: u64,
    pub skipped_absorbed_deletes: u64,
    pub applied_patches: u64,
    pub skipped_absorbed_patches: u64,
}

/// Live MVCC scope overlay combining:
/// 1. Base committed `ChunkTree` (decoded via `ScopeObject` + optional `HotCache`),
/// 2. Committed `SDJ1` [`DeltaJournal`] overlay,
/// 3. [`ScopeAbsorbed`] tombstone/cell set (preventing double-subtraction/patching),
/// 4. [`BridgePin`] replacement skip set,
/// 5. Live uncommitted added rows, DV deletions, and column-delta patches,
/// 6. Snapshot-consistent [`ScopeMemberLookup`].
#[derive(Debug)]
pub struct ScopeOverlay {
    shape: SiftScopeShape,
    base_cubes: BTreeMap<i64, SiftScopeCubeAcc>,
    delta_journal: Option<DeltaJournal>,
    absorbed: ScopeAbsorbed,
    bridge_pin: BridgePin,
    members: ScopeMemberLookup,
    added_rows: Vec<LiveAddedRow>,
    deleted_rows: Vec<LiveDeletedRow>,
    measure_patches: Vec<LiveMeasurePatch>,
}

impl ScopeOverlay {
    /// Opens an overlay over a committed [`ChunkTree`], optional [`DeltaJournal`],
    /// and [`ScopeMemberLookup`].
    pub fn from_chunk_tree(
        tree: &ChunkTree,
        shape: SiftScopeShape,
        delta_journal: Option<DeltaJournal>,
        absorbed: ScopeAbsorbed,
        bridge_pin: BridgePin,
        members: ScopeMemberLookup,
        hot_cache: Option<&HotCache>,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<Self, SiftError> {
        let raw = tree.read_all(hot_cache, host)?;
        let raw_host = host.and_then(ScopeCodec::as_host);
        let obj = ScopeObject::open(raw, raw_host)?;
        let mut base_cubes = BTreeMap::new();
        for (idx, ke) in obj.key_dir.iter().enumerate() {
            let cube = obj.read_key_cube(idx, SiftScopeNeedMask::ALL, raw_host)?;
            base_cubes.insert(ke.scope_key, cube);
        }
        let eff_absorbed = match &delta_journal {
            Some(dj) if !dj.payload.absorbed.is_empty() => dj.payload.absorbed.clone(),
            _ => absorbed,
        };
        Ok(Self {
            shape,
            base_cubes,
            delta_journal,
            absorbed: eff_absorbed,
            bridge_pin,
            members,
            added_rows: Vec::new(),
            deleted_rows: Vec::new(),
            measure_patches: Vec::new(),
        })
    }

    /// Opens an overlay over a committed [`ChunkTree`] plus an optional native v3
    /// `SDJ1` delta journal byte slice (`open_v3_overlay`), merging overlay keys over base.
    #[allow(clippy::too_many_arguments)]
    pub fn from_chunk_tree_v3_dj(
        tree: &ChunkTree,
        shape: SiftScopeShape,
        v3_dj_bytes: Option<&[u8]>,
        absorbed: ScopeAbsorbed,
        bridge_pin: BridgePin,
        members: ScopeMemberLookup,
        hot_cache: Option<&HotCache>,
        host: Option<&dyn ScopeCodec>,
    ) -> Result<Self, SiftError> {
        let raw = tree.read_all(hot_cache, host)?;
        let raw_host = host.and_then(ScopeCodec::as_host);
        let obj = ScopeObject::open(raw, raw_host)?;
        let mut base_cubes = BTreeMap::new();
        for (idx, ke) in obj.key_dir.iter().enumerate() {
            let cube = obj.read_key_cube(idx, SiftScopeNeedMask::ALL, raw_host)?;
            base_cubes.insert(ke.scope_key, cube);
        }
        if let Some(dj_bytes) = v3_dj_bytes {
            let (_hdr, ov) = DeltaJournal::open_v3_overlay(dj_bytes, &obj, host)?;
            for (idx, ke) in ov.key_dir.iter().enumerate() {
                let cube = ov.read_key_cube(idx, SiftScopeNeedMask::ALL, raw_host)?;
                base_cubes.insert(ke.scope_key, cube);
            }
        }
        Ok(Self {
            shape,
            base_cubes,
            delta_journal: None,
            absorbed,
            bridge_pin,
            members,
            added_rows: Vec::new(),
            deleted_rows: Vec::new(),
            measure_patches: Vec::new(),
        })
    }

    /// Constructs an overlay directly from pre-loaded key cubes (useful in tests & incremental refresh).
    pub fn from_cubes(
        shape: SiftScopeShape,
        base_cubes: BTreeMap<i64, SiftScopeCubeAcc>,
        delta_journal: Option<DeltaJournal>,
        absorbed: ScopeAbsorbed,
        bridge_pin: BridgePin,
        members: ScopeMemberLookup,
    ) -> Self {
        let eff_absorbed = match &delta_journal {
            Some(dj) if !dj.payload.absorbed.is_empty() => dj.payload.absorbed.clone(),
            _ => absorbed,
        };
        Self {
            shape,
            base_cubes,
            delta_journal,
            absorbed: eff_absorbed,
            bridge_pin,
            members,
            added_rows: Vec::new(),
            deleted_rows: Vec::new(),
            measure_patches: Vec::new(),
        }
    }

    pub fn push_added_row(&mut self, row: LiveAddedRow) {
        self.added_rows.push(row);
    }

    pub fn push_deleted_row(&mut self, row: LiveDeletedRow) {
        self.deleted_rows.push(row);
    }

    pub fn push_measure_patch(&mut self, patch: LiveMeasurePatch) {
        self.measure_patches.push(patch);
    }

    pub fn members(&self) -> &ScopeMemberLookup {
        &self.members
    }

    pub fn members_mut(&mut self) -> &mut ScopeMemberLookup {
        &mut self.members
    }

    /// Resolves `query.scope_key` across committed base, `SDJ1` delta journal,
    /// and live MVCC deltas.
    pub fn query_key(&self, query: OverlayQuery) -> Result<LiveOverlayResult, SiftError> {
        // 1. Resolve committed cube: SDJ1 delta journal overrides base ChunkTree per key.
        let mut acc_opt: Option<SiftScopeCubeAcc> = if let Some(dj) = &self.delta_journal
            && let Some(override_opt) = dj.payload.updated_keys.get(&query.scope_key)
        {
            override_opt.clone()
        } else {
            self.base_cubes.get(&query.scope_key).cloned()
        };

        let mut exact = true;
        let mut applied_added = 0u64;
        let mut applied_deletes = 0u64;
        let mut skipped_absorbed_deletes = 0u64;
        let mut applied_patches = 0u64;
        let mut skipped_absorbed_patches = 0u64;

        // 2. Subtract live DV-deleted rows belonging to `scope_key`, skipping absorbed rows.
        for del in &self.deleted_rows {
            if !self.members.owns_member(query.scope_key, del.member) {
                continue;
            }
            if self
                .absorbed
                .is_row_absorbed(del.part_gen, del.granule, del.row)
            {
                skipped_absorbed_deletes += 1;
                continue;
            }
            if let Some(acc) = acc_opt.as_mut() {
                applied_deletes += 1;
                if !subtract_live_row(acc, del, query.need.meas_mask) && query.need_exact_minmax {
                    exact = false;
                }
            }
        }

        // 3. Apply live column-delta measure patches, skipping cells already absorbed.
        for p in &self.measure_patches {
            if !self.members.owns_member(query.scope_key, p.member) {
                continue;
            }
            if let Some(abs_cell) = self
                .absorbed
                .cell_for(p.part_gen, p.granule, p.row, p.attnum)
                && p.new_val == Some(abs_cell.val)
            {
                skipped_absorbed_patches += 1;
                continue;
            }
            if let Some(acc) = acc_opt.as_mut() {
                applied_patches += 1;
                if !apply_live_patch(acc, p) && query.need_exact_minmax {
                    exact = false;
                }
            }
        }

        // 4. Add live post-watermark / L0-slab rows (skipping bridged replacement parts!).
        for add in &self.added_rows {
            if add.part_gen != 0 && self.bridge_pin.is_replacement(add.part_gen) {
                continue;
            }
            if !self.members.owns_member(query.scope_key, add.member) {
                continue;
            }
            let acc = match acc_opt.as_mut() {
                Some(a) => a,
                None => acc_opt.insert(SiftScopeCubeAcc::new(self.shape)?),
            };
            let row_in = ScopeRowInput {
                time: add.time,
                meas: &add.meas,
                dims: &add.dims,
                dsets: &add.dsets,
            };
            acc.add_row(&row_in, None);
            applied_added += 1;
        }

        let final_cube = acc_opt.filter(|a| a.row_count > 0);
        Ok(LiveOverlayResult {
            cube: final_cube,
            exact,
            applied_added,
            applied_deletes,
            skipped_absorbed_deletes,
            applied_patches,
            skipped_absorbed_patches,
        })
    }
}

trait ExtremumCnt {
    fn dec_if_gt_one(&mut self) -> bool;
}

impl ExtremumCnt for u32 {
    fn dec_if_gt_one(&mut self) -> bool {
        if *self > 1 {
            *self -= 1;
            true
        } else {
            false
        }
    }
}

impl ExtremumCnt for u64 {
    fn dec_if_gt_one(&mut self) -> bool {
        if *self > 1 {
            *self -= 1;
            true
        } else {
            false
        }
    }
}

/// Decrements min/max extremum multiplicity for removed `val`; returns `false`
/// if an extremum was invalidated with no duplicate remaining.
fn remove_extremum<C: ExtremumCnt>(
    val: i64,
    min: i64,
    min_cnt: &mut C,
    max: i64,
    max_cnt: &mut C,
) -> bool {
    let mut exact = true;
    if val == min {
        exact &= min_cnt.dec_if_gt_one();
    }
    if val == max {
        exact &= max_cnt.dec_if_gt_one();
    }
    exact
}

/// Subtracts one deleted row from `acc`. Returns `false` if a needed min/max
/// extremum was invalidated without exact multiplicity remaining.
fn subtract_live_row(
    acc: &mut SiftScopeCubeAcc,
    del: &LiveDeletedRow,
    wanted_meas: SiftMeasMask,
) -> bool {
    let mut exact = true;
    acc.row_count = acc.row_count.saturating_sub(1);
    if let Some(ts) = del.time
        && acc.has_time
    {
        acc.time_nn = acc.time_nn.saturating_sub(1);
        exact &= remove_extremum(
            ts,
            acc.time_min,
            &mut acc.time_min_cnt,
            acc.time_max,
            &mut acc.time_max_cnt,
        );
    }
    for (m, leaf) in acc.leaf.iter_mut().enumerate() {
        let Some(val_opt) = del.meas.get(m).copied() else {
            continue;
        };
        let Some(v) = val_opt else {
            leaf.nnull = leaf.nnull.saturating_sub(1);
            continue;
        };
        if (leaf.zflags & SIFT_SLA_FLOAT) != 0 {
            leaf.sum_f -= f64::from_bits(v as u64);
        } else {
            leaf.sum -= i128::from(v);
        }
        if wanted_meas.test(m as u32) {
            exact &= remove_extremum(v, leaf.min, &mut leaf.min_cnt, leaf.max, &mut leaf.max_cnt);
        }
    }
    exact
}

/// Applies one column-delta measure patch (`old_val -> new_val`). Returns `false`
/// if an extremum was invalidated without knowing the next extremum.
fn apply_live_patch(acc: &mut SiftScopeCubeAcc, p: &LiveMeasurePatch) -> bool {
    let Some(leaf) = acc.leaf.get_mut(p.meas_idx) else {
        return true;
    };
    let is_float = (leaf.zflags & SIFT_SLA_FLOAT) != 0;
    let mut exact = true;

    match (p.old_val, p.new_val) {
        (Some(old), Some(new)) if old == new => return true,
        (None, None) => return true,
        (Some(old), Some(new)) => {
            if is_float {
                let fo = f64::from_bits(old as u64);
                let fn_ = f64::from_bits(new as u64);
                leaf.sum_f = leaf.sum_f - fo + fn_;
                if (old == leaf.min && leaf.min_cnt <= 1) || (old == leaf.max && leaf.max_cnt <= 1)
                {
                    exact = false;
                }
            } else {
                leaf.sum = leaf.sum - i128::from(old) + i128::from(new);
                exact &= remove_extremum(
                    old,
                    leaf.min,
                    &mut leaf.min_cnt,
                    leaf.max,
                    &mut leaf.max_cnt,
                );
                if new < leaf.min {
                    leaf.min = new;
                    leaf.min_cnt = 1;
                } else if new == leaf.min {
                    leaf.min_cnt = leaf.min_cnt.saturating_add(1);
                }
                if new > leaf.max {
                    leaf.max = new;
                    leaf.max_cnt = 1;
                } else if new == leaf.max {
                    leaf.max_cnt = leaf.max_cnt.saturating_add(1);
                }
            }
        }
        (Some(old), None) => {
            leaf.nnull += 1;
            if is_float {
                leaf.sum_f -= f64::from_bits(old as u64);
            } else {
                leaf.sum -= i128::from(old);
            }
            if (old == leaf.min && leaf.min_cnt <= 1) || (old == leaf.max && leaf.max_cnt <= 1) {
                exact = false;
            }
        }
        (None, Some(new)) => {
            leaf.nnull = leaf.nnull.saturating_sub(1);
            if is_float {
                leaf.sum_f += f64::from_bits(new as u64);
            } else {
                leaf.sum += i128::from(new);
                if new < leaf.min {
                    leaf.min = new;
                    leaf.min_cnt = 1;
                }
                if new > leaf.max {
                    leaf.max = new;
                    leaf.max_cnt = 1;
                }
            }
        }
    }
    exact
}
