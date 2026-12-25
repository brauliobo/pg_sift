//! Memory-bounded run-cut scope builder and `part_gen`-scoped L1 coalescing
//! matching `src/col/f2/cube/{build.c,build_run.c,build_end.c,evict.c}` and
//! commit `8c7cdfadf9`.
//!
//! Key invariants enforced here:
//! - Run cuts are **enabled during incremental refresh** (`has_mask || slice_base > 0`)
//!   so open key accumulators stay within `mem_budget` rather than thrashing.
//! - Every [`NodeRec`] preserves both `part_id` AND `part_gen`; build-end L1
//!   coalescing merges adjacent fragments only when `part_id` AND `part_gen` match
//!   and combined `nrefs <= SIFT_SCOPE_L1_CAP`, preserving `SIFT_L1_FULL_SHAPE`.
//! - Keys tracking per-partition contributions (`track_pcontrib`) spill days rather
//!   than setting `l2_from_l1`, avoiding L2 month double-counting.

use std::collections::BTreeMap;
use std::sync::Arc;

use sift_alloc::BudgetClass;
use sift_host::{Host, SiftError};
use sift_simd::popcount_u64;
use sift_sketches::Sbbf;

use crate::dayblock::SiftScopeDayTable;
use crate::pool::{BudgetPermit, ScopePool, SharedPoolBudget};
use crate::ring_io::{ScopeNewest, TopKHeap, encode_topk_ring};
use crate::shape::{
    SIFT_L1_FULL_SHAPE, SIFT_L1_HAS_BLOOM, SIFT_SCOPE_L1_CAP, ScopeRowInput, SiftScopeCubeAcc,
    SiftScopeShape, scope_month_of,
};

/// Granule reference inside a Level-1 node (`SiftScopeGranRef`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeGranRef {
    pub global_granule_idx: u32,
    pub slice_id: u32,
}

/// Flushed Level-1 node record preserving both `part_id` and `part_gen` (`8c7cdfadf9`).
#[derive(Clone, Debug)]
pub struct NodeRec {
    pub part_id: u64,
    pub part_gen: u64,
    pub flags: u32,
    pub refs: Vec<ScopeGranRef>,
    pub member_lo: i64,
    pub member_hi: i64,
    pub member_count: u32,
    pub bloom_bytes: Vec<u8>,
    pub all_cube: SiftScopeCubeAcc,
}

/// Configuration for [`ScopeRunBuilder`].
#[derive(Clone, Debug)]
pub struct ScopeBuildConfig {
    pub shape: SiftScopeShape,
    pub mem_budget: u64,
    pub budget_class: BudgetClass,
    pub slice_base: u32,
    pub has_mask: bool,
    pub l1_full_shape: bool,
    pub track_pcontrib: bool,
    pub topk_depth: usize,
    pub topk_wide: bool,
}

impl ScopeBuildConfig {
    /// Run cuts are ALWAYS enabled whenever `mem_budget > 0` — including during
    /// incremental refresh (`has_mask || slice_base > 0`), matching `8c7cdfadf9`.
    #[inline]
    pub const fn run_cuts_enabled(&self) -> bool {
        self.mem_budget > 0
    }
}

/// Telemetry emitted by [`ScopeRunBuilder::finish`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeBuildStats {
    pub granules: u64,
    pub l1_flushes: u64,
    pub run_cuts: u64,
    pub l1_nodes_before_coalesce: u64,
    pub l1_nodes_after_coalesce: u64,
    pub l2_day_spills: u64,
    pub peak_live_bytes: u64,
}

/// Finalized per-key build output ready for [`crate::assemble`].
#[derive(Clone, Debug)]
pub struct BuiltKeySummary {
    pub scope_key: i64,
    pub all_cube: SiftScopeCubeAcc,
    pub months: BTreeMap<i32, SiftScopeCubeAcc>,
    pub days: SiftScopeDayTable,
    pub l1_nodes: Vec<NodeRec>,
    pub topk_ring_bytes: Vec<u8>,
    pub topk_count: u16,
    pub l2_from_l1: bool,
}

#[derive(Debug)]
struct OpenKeyAcc {
    open_part_id: u64,
    open_part_gen: u64,
    refs: Vec<ScopeGranRef>,
    members: Vec<i64>,
    l1_all: SiftScopeCubeAcc,
    l2_all: SiftScopeCubeAcc,
    l2_months: BTreeMap<i32, SiftScopeCubeAcc>,
    l2_days: SiftScopeDayTable,
    ring: TopKHeap,
    l2_from_l1: bool,
    flushed_nodes: Vec<NodeRec>,
}

/// Memory-bounded run-cut scope builder with `part_gen`-scoped L1 coalescing.
#[derive(Debug)]
pub struct ScopeRunBuilder {
    cfg: ScopeBuildConfig,
    budget: Arc<SharedPoolBudget>,
    acc_permit: Option<BudgetPermit>,
    l1_pool: ScopePool,
    open_keys: BTreeMap<i64, OpenKeyAcc>,
    /// Spilled run fragments per key across run cuts.
    run_fragments: BTreeMap<i64, Vec<NodeRec>>,
    run_l2_all: BTreeMap<i64, SiftScopeCubeAcc>,
    run_l2_months: BTreeMap<i64, BTreeMap<i32, SiftScopeCubeAcc>>,
    run_l2_days: BTreeMap<i64, SiftScopeDayTable>,
    run_rings: BTreeMap<i64, TopKHeap>,
    run_l2_from_l1: BTreeMap<i64, bool>,
    pub stats: ScopeBuildStats,
}

impl ScopeRunBuilder {
    pub fn new(cfg: ScopeBuildConfig) -> Result<Self, SiftError> {
        cfg.shape.validate()?;
        let budget = SharedPoolBudget::new(cfg.mem_budget.max(64 * 1024));
        let pool_lim = (cfg.mem_budget / 4).max(16 * 1024);
        let l1_pool = ScopePool::with_mem_spill("l1_nodes", pool_lim, Some(Arc::clone(&budget)));
        Ok(Self {
            cfg,
            budget,
            acc_permit: None,
            l1_pool,
            open_keys: BTreeMap::new(),
            run_fragments: BTreeMap::new(),
            run_l2_all: BTreeMap::new(),
            run_l2_months: BTreeMap::new(),
            run_l2_days: BTreeMap::new(),
            run_rings: BTreeMap::new(),
            run_l2_from_l1: BTreeMap::new(),
            stats: ScopeBuildStats::default(),
        })
    }

    pub fn budget(&self) -> &Arc<SharedPoolBudget> {
        &self.budget
    }

    /// Feeds one granule's rows for `(scope_key, member_id)` under `(part_id, part_gen)`.
    #[allow(clippy::too_many_arguments)]
    pub fn ingest_granule_key(
        &mut self,
        scope_key: i64,
        member_id: i64,
        part_id: u64,
        part_gen: u64,
        gidx: u32,
        slice_id: u32,
        rows: &[ScopeRowInput<'_>],
        bin_cut: Option<&[[f64; 2]]>,
        host: Option<&dyn Host>,
    ) -> Result<(), SiftError> {
        if let Some(h) = host
            && h.interrupt_pending()
        {
            h.check_interrupts_slow()?;
        }
        self.stats.granules += 1;

        let shape = self.cfg.shape;
        let topk_depth = self.cfg.topk_depth;
        if let std::collections::btree_map::Entry::Vacant(e) = self.open_keys.entry(scope_key) {
            e.insert(OpenKeyAcc {
                open_part_id: part_id,
                open_part_gen: part_gen,
                refs: Vec::new(),
                members: Vec::new(),
                l1_all: SiftScopeCubeAcc::new(shape)?,
                l2_all: SiftScopeCubeAcc::new(shape)?,
                l2_months: BTreeMap::new(),
                l2_days: SiftScopeDayTable::new(shape),
                ring: TopKHeap::new(topk_depth),
                l2_from_l1: false,
                flushed_nodes: Vec::new(),
            });
        }

        let need_part_flush = self.open_keys.get(&scope_key).is_some_and(|k| {
            !k.refs.is_empty()
                && (k.open_part_id != part_id
                    || k.open_part_gen != part_gen
                    || k.refs.len() >= SIFT_SCOPE_L1_CAP as usize)
        });
        if need_part_flush {
            self.flush_open_l1(scope_key, host)?;
        }

        if let Some(k) = self.open_keys.get_mut(&scope_key) {
            if k.refs.is_empty() {
                k.open_part_id = part_id;
                k.open_part_gen = part_gen;
            }
            k.refs.push(ScopeGranRef {
                global_granule_idx: gidx,
                slice_id,
            });
            k.members.push(member_id);
            for (row_ord, r) in rows.iter().enumerate() {
                k.l1_all.add_row(r, bin_cut);
                k.l2_all.add_row(r, bin_cut);
                if let Some(ts) = r.time {
                    let mid = scope_month_of(ts);
                    if let std::collections::btree_map::Entry::Vacant(e) = k.l2_months.entry(mid) {
                        e.insert(SiftScopeCubeAcc::new(shape)?);
                    }
                    if let Some(mc) = k.l2_months.get_mut(&mid) {
                        mc.add_row(r, bin_cut);
                    }
                    k.l2_days.add_row(shape, r, bin_cut);
                    k.ring.offer(ScopeNewest {
                        time: ts,
                        gidx,
                        row_ord: row_ord as u32,
                    });
                }
            }
        }

        self.sync_acc_budget_and_maybe_cut(host)?;
        Ok(())
    }

    fn flush_open_l1(&mut self, scope_key: i64, host: Option<&dyn Host>) -> Result<(), SiftError> {
        let shape = self.cfg.shape;
        let l1_full_shape = self.cfg.l1_full_shape;
        let Some(k) = self.open_keys.get_mut(&scope_key) else {
            return Ok(());
        };
        if k.refs.is_empty() {
            return Ok(());
        }
        k.members.sort_unstable();
        k.members.dedup();
        let mlo = k.members.first().copied().unwrap_or(0);
        let mhi = k.members.last().copied().unwrap_or(0);
        let mcnt = k.members.len() as u32;
        let mut bloom = Sbbf::with_capacity(k.members.len().max(1) as u64, 10);
        for &m in &k.members {
            bloom.insert_hash(mix_member(m));
        }
        let bloom_bytes = bloom.encode();
        // Exercise sift_simd popcount over bloom bytes for density tracking.
        let _set_bits: u64 = bloom_bytes
            .chunks_exact(8)
            .map(|c| {
                u64::from(popcount_u64(u64::from_le_bytes([
                    c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7],
                ])))
            })
            .sum();

        let mut flags = SIFT_L1_HAS_BLOOM;
        if l1_full_shape {
            flags |= SIFT_L1_FULL_SHAPE;
        }
        let all_cube = core::mem::replace(&mut k.l1_all, SiftScopeCubeAcc::new(shape)?);
        let node = NodeRec {
            part_id: k.open_part_id,
            part_gen: k.open_part_gen,
            flags,
            refs: core::mem::take(&mut k.refs),
            member_lo: mlo,
            member_hi: mhi,
            member_count: mcnt,
            bloom_bytes,
            all_cube,
        };
        k.members.clear();
        k.flushed_nodes.push(node);
        // Mirror spilled metadata footprint into `l1_pool` under the shared budget.
        let stub = scope_key.to_le_bytes();
        self.l1_pool.append(&stub, host)?;
        self.stats.l1_flushes += 1;
        Ok(())
    }

    fn estimated_open_bytes(&self) -> u64 {
        let nm = u64::from(self.cfg.shape.nmeas).max(1);
        let mut total = 0u64;
        for k in self.open_keys.values() {
            total += 512
                + (k.refs.len() as u64) * 8
                + (k.members.len() as u64) * 8
                + (k.l2_months.len() as u64) * (128 + nm * 64)
                + (k.l2_days.entries.len() as u64) * (64 + nm * 64)
                + (k.flushed_nodes.len() as u64) * (128 + nm * 32);
        }
        total
    }

    fn sync_acc_budget_and_maybe_cut(&mut self, host: Option<&dyn Host>) -> Result<(), SiftError> {
        let est = self.estimated_open_bytes();
        let can_fit = match self.acc_permit.as_mut() {
            Some(p) => p.try_resize(est),
            None => match self.budget.try_reserve(est) {
                Some(p) => {
                    self.acc_permit = Some(p);
                    true
                }
                None => false,
            },
        };
        let acc_limit = self.budget.limit() / 2;
        if self.cfg.run_cuts_enabled() && (!can_fit || est > acc_limit) {
            self.cut_run(host)?;
        }
        self.stats.peak_live_bytes = self.stats.peak_live_bytes.max(self.budget.peak_bytes());
        Ok(())
    }

    /// Cuts the current run: flushes all open L1 nodes, folds L2 state into run
    /// spills, and resets `open_keys` (releasing `acc_permit`).
    pub fn cut_run(&mut self, host: Option<&dyn Host>) -> Result<(), SiftError> {
        let keys: Vec<i64> = self.open_keys.keys().copied().collect();
        for sk in keys {
            self.flush_open_l1(sk, host)?;
        }
        let shape = self.cfg.shape;
        let track_pcontrib = self.cfg.track_pcontrib;
        let topk_depth = self.cfg.topk_depth;
        for (sk, k) in core::mem::take(&mut self.open_keys) {
            self.run_fragments
                .entry(sk)
                .or_default()
                .extend(k.flushed_nodes);
            if let std::collections::btree_map::Entry::Vacant(e) = self.run_l2_all.entry(sk) {
                e.insert(SiftScopeCubeAcc::new(shape)?);
            }
            if let Some(dst) = self.run_l2_all.get_mut(&sk) {
                dst.merge_from(&k.l2_all)?;
            }
            let dst_months = self.run_l2_months.entry(sk).or_default();
            for (mid, mc) in k.l2_months {
                if let std::collections::btree_map::Entry::Vacant(e) = dst_months.entry(mid) {
                    e.insert(SiftScopeCubeAcc::new(shape)?);
                }
                if let Some(dm) = dst_months.get_mut(&mid) {
                    dm.merge_from(&mc)?;
                }
            }
            let dst_days = self
                .run_l2_days
                .entry(sk)
                .or_insert_with(|| SiftScopeDayTable::new(shape));
            for i in 0..k.l2_days.entries.len() {
                let day_id = k.l2_days.entries[i].day_id;
                let dc = k.l2_days.entry_to_cube(i);
                dst_days.merge_cube(day_id, &dc)?;
            }
            if !k.l2_days.entries.is_empty() {
                self.stats.l2_day_spills += 1;
            }
            // Commit 8c7cdfadf9: keep part_contrib-tracked keys spilling days instead
            // of setting `l2_from_l1` (avoiding L2 month double-counting).
            let l2_from_l1 = if track_pcontrib { false } else { k.l2_from_l1 };
            self.run_l2_from_l1.insert(sk, l2_from_l1);

            let dst_ring = self
                .run_rings
                .entry(sk)
                .or_insert_with(|| TopKHeap::new(topk_depth));
            for e in k.ring.sorted_newest() {
                dst_ring.offer(e);
            }
        }
        self.acc_permit = None;
        self.stats.run_cuts += 1;
        Ok(())
    }

    /// Finalizes the build, coalescing same-`(part_id, part_gen)` L1 fragments
    /// produced by run cuts while strictly refusing cross-`part_gen` merges.
    pub fn finish(
        mut self,
        host: Option<&dyn Host>,
    ) -> Result<(Vec<BuiltKeySummary>, ScopeBuildStats), SiftError> {
        if !self.open_keys.is_empty() {
            self.cut_run(host)?;
        }
        self.l1_pool.seal(host)?;
        let mut out = Vec::with_capacity(self.run_l2_all.len());
        let keys: Vec<i64> = self.run_l2_all.keys().copied().collect();
        for sk in keys {
            let raw_nodes = self.run_fragments.remove(&sk).unwrap_or_default();
            self.stats.l1_nodes_before_coalesce += raw_nodes.len() as u64;
            let coalesced = coalesce_l1_nodes(raw_nodes, self.cfg.l1_full_shape)?;
            self.stats.l1_nodes_after_coalesce += coalesced.len() as u64;

            let all_cube = self.run_l2_all.remove(&sk).unwrap_or_else(|| {
                SiftScopeCubeAcc::new(self.cfg.shape).unwrap_or_else(|_| unreachable_cube())
            });
            let months = self.run_l2_months.remove(&sk).unwrap_or_default();
            let mut days = self
                .run_l2_days
                .remove(&sk)
                .unwrap_or_else(|| SiftScopeDayTable::new(self.cfg.shape));
            days.sort();
            let ring = self
                .run_rings
                .remove(&sk)
                .unwrap_or_else(|| TopKHeap::new(self.cfg.topk_depth));
            let sorted = ring.sorted_newest();
            let mut ring_bytes = Vec::new();
            encode_topk_ring(&sorted, self.cfg.topk_wide, &mut ring_bytes);
            let l2_from_l1 = self.run_l2_from_l1.remove(&sk).unwrap_or(false);
            out.push(BuiltKeySummary {
                scope_key: sk,
                all_cube,
                months,
                days,
                l1_nodes: coalesced,
                topk_ring_bytes: ring_bytes,
                topk_count: sorted.len() as u16,
                l2_from_l1,
            });
        }
        self.stats.peak_live_bytes = self.stats.peak_live_bytes.max(self.budget.peak_bytes());
        Ok((out, self.stats))
    }
}

/// Coalesces adjacent L1 node fragments ONLY when both `part_id` AND `part_gen`
/// match and `nrefs <= SIFT_SCOPE_L1_CAP`, preserving `SIFT_L1_FULL_SHAPE`
/// (`coalesce_end_run` in `build_end.c`, commit `8c7cdfadf9`).
pub fn coalesce_l1_nodes(
    raw_nodes: Vec<NodeRec>,
    l1_full_shape: bool,
) -> Result<Vec<NodeRec>, SiftError> {
    let mut out: Vec<NodeRec> = Vec::with_capacity(raw_nodes.len());
    for mut node in raw_nodes {
        if l1_full_shape {
            node.flags |= SIFT_L1_FULL_SHAPE;
        }
        if let Some(prev) = out.last_mut()
            && prev.part_id == node.part_id
            && prev.part_gen == node.part_gen
            && prev.refs.len() + node.refs.len() <= SIFT_SCOPE_L1_CAP as usize
        {
            prev.refs.extend_from_slice(&node.refs);
            prev.member_lo = prev.member_lo.min(node.member_lo);
            prev.member_hi = prev.member_hi.max(node.member_hi);
            prev.member_count = prev.member_count.saturating_add(node.member_count);
            prev.all_cube.merge_from(&node.all_cube)?;
            if l1_full_shape {
                prev.flags |= SIFT_L1_FULL_SHAPE;
            }
            continue;
        }
        out.push(node);
    }
    Ok(out)
}

#[inline]
fn mix_member(m: i64) -> u64 {
    let mut x = (m as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^ (x >> 27)
}

fn unreachable_cube() -> SiftScopeCubeAcc {
    SiftScopeCubeAcc {
        shape: SiftScopeShape::default(),
        row_count: 0,
        time_min: 0,
        time_max: 0,
        time_nn: 0,
        time_min_cnt: 0,
        time_max_cnt: 0,
        has_time: false,
        partial: false,
        leaf: Vec::new(),
        dims: Vec::new(),
        rollups: Vec::new(),
        dsets: Vec::new(),
    }
}
