//! `VACUUM` / `sift.maintain()` planner & runner (`vacuum/{run,plan,seal,maint,tail}.{h,c}`):
//! - L0 slab sealing into immutable L1 parts with atomic manifest publish & FSM retirement
//! - DV settling (`SIFT_PART_FLAG_DV_SETTLED`) and all-visible sealing (`SIFT_PART_FLAG_ALL_VISIBLE`)
//! - Partition vacuum planning (`plan_partition_vacuum`) with settled-L0 isolation
//! - End-to-end maintenance orchestration including FSM reclaim and tail shrink coordination.

use std::collections::HashSet;

use sift_f2_fsm::{BlockLifecycleHooks, FsmHorizons, TailShrinkResult};
use sift_f2_l0::{
    DvExtentRef, FROZEN_XID, FsmL0Store, INVALID_XID, L0BatchHeader, PartSpec, RowBuf,
    SIFT_DV_FLAG_ALL_SETTLED, XidOracle, XidStatus, decode_batch, l0_scan, read_delvec,
    write_dv_stream,
};
use sift_f2_manifest::{
    BoundBytes, ManifestEdit, ManifestEngine, SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1,
    SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PARTENTRY_HAS_COL_DELTA, SiftPartDesc, SiftPartitionEntry,
    read_part_tail, read_partlist,
};
use sift_f2_part::PartHost;
use sift_f2_wire::tags::{SIFT_PART_FLAG_DV_SETTLED, SIFT_PART_FLAG_UNFROZEN};
use sift_host::{BlockNo, ExtentRange, Host, SiftError};

use crate::dead::{CompactAction, CompactResult};
use crate::epoch::CompactCut;
use crate::merge::{CompactExecOpts, execute_compaction, write_rowbuf_as_part};
use crate::plan::{
    CompactChain, CompactGroup, CompactMode, CompactPolicy, plan_compact_all, plan_compact_chained,
};
use crate::ranges::merge_neighbours;
use crate::tiered::{SIFT_COMPACT_L0_FANOUT, SIFT_COMPACT_L0_MAX, group_is_l0};

pub const SIFT_COMPACT_FOLD_DELTA: u8 = 1 << 0;
pub const SIFT_COMPACT_REWRITE_DEAD: u8 = 1 << 1;
pub const SIFT_COMPACT_SETTLE_L0: u8 = 1 << 2;

/// Maintenance / VACUUM execution mode (`SiftF2VacuumMode`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum VacuumMode {
    Cleanup,
    #[default]
    Maintain,
    Full,
    MergeAll,
}

/// Planned vacuum work for one partition (`VacuumPlan`).
#[derive(Clone, Debug)]
pub struct VacuumPlan {
    pub part_id: u64,
    pub key_lo: BoundBytes,
    pub groups: Vec<CompactGroup>,
    pub settle_deltas: bool,
    pub seal_l0: bool,
}

impl Default for VacuumPlan {
    fn default() -> Self {
        Self {
            part_id: 0,
            key_lo: [0u8; 40],
            groups: Vec::new(),
            settle_deltas: false,
            seal_l0: false,
        }
    }
}

/// Aggregate summary returned by [`run_vacuum`].
#[derive(Clone, Debug, Default)]
pub struct VacuumReport {
    pub l0_slabs_sealed: usize,
    pub parts_sealed: usize,
    pub dvs_settled: usize,
    pub groups_compacted: usize,
    pub rows_compacted: u64,
    pub dead_dropped: u64,
    pub neighbours_merged: usize,
    pub fsm_blocks_reclaimed: u64,
    pub tail_shrink: Option<TailShrinkResult>,
}

/// Checks whether a part's L0 deletion vector is settled against `horizon`.
fn part_l0_settled(part: &SiftPartDesc, horizon: u64) -> bool {
    if !BlockNo::new(part.dv_blk).is_valid() {
        return true;
    }
    if part.dv_max_xid != 0 {
        part.dv_max_xid < horizon
    } else {
        (part.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0
    }
}

/// Isolates settled L0 parts when both settled and unsettled L0 parts exist and at least
/// `SIFT_COMPACT_L0_FANOUT` settled L0 parts can form a clean batch (`select_settled_l0`).
fn select_settled_l0(parts: &[SiftPartDesc], horizon: u64) -> Option<(Vec<SiftPartDesc>, bool)> {
    let n_l0 = parts.iter().filter(|p| p.level == 0).count();
    if (n_l0 as u32) < SIFT_COMPACT_L0_FANOUT {
        return None;
    }
    let settled_flags: Vec<bool> = parts
        .iter()
        .map(|p| p.level == 0 && part_l0_settled(p, horizon))
        .collect();
    let n_settled = settled_flags.iter().filter(|&&b| b).count();
    if n_settled == n_l0 || (n_settled as u32) < SIFT_COMPACT_L0_FANOUT {
        return None;
    }
    let filtered: Vec<SiftPartDesc> = parts
        .iter()
        .enumerate()
        .filter(|&(i, p)| p.level != 0 || settled_flags[i])
        .map(|(_, p)| *p)
        .collect();
    Some((filtered, (n_l0 as u32) >= SIFT_COMPACT_L0_MAX))
}

/// Returns `true` when `mode` executes `group` (`sift_f2_vac_mode_runs_group`).
pub fn vac_mode_runs_group(
    mode: CompactMode,
    parts: &[SiftPartDesc],
    group: &CompactGroup,
) -> bool {
    mode != CompactMode::Light
        || group.drain_l1
        || group_is_l0(parts, &group.gens, group.join, false, 0.0)
}

/// Decides whether paced background/autovacuum maintenance defers tiered L2 merges
/// (`sift_f2_vac_plan_partition` in `vacuum/plan.c`).
pub fn vac_defer_l2_tiered(
    total_bytes: u64,
    total_rows: u64,
    total_dead: u64,
    now_us: i64,
    built_us: i64,
) -> bool {
    const MIN_BYTES: u64 = 4 * 1024 * 1024;
    const BUILD_GRACE_US: i64 = 60 * 1_000_000;
    if total_bytes < MIN_BYTES {
        return false;
    }
    let dead_share = if total_rows > 0 {
        (total_dead as f64) / (total_rows as f64)
    } else {
        0.0
    };
    dead_share < 0.10
        || (total_bytes as f64) * dead_share < (MIN_BYTES as f64)
        || now_us.saturating_sub(built_us) < BUILD_GRACE_US
}

/// Isolates settled L0 parts when both settled and unsettled L0 parts exist and at least
/// `SIFT_COMPACT_L0_FANOUT` settled L0 parts can form a clean batch (`select_settled_l0` in `plan.c`).
/// Returns `Some((keep_mask, crowded))` when filtering applies.
pub fn vac_select_settled_l0_mask(
    levels: &[u8],
    settled: &[bool],
    l0_max: u32,
) -> Option<(Vec<bool>, bool)> {
    let n = levels.len().min(settled.len());
    let n_l0 = levels[..n].iter().filter(|&&l| l == 0).count() as u32;
    if n_l0 < SIFT_COMPACT_L0_FANOUT {
        return None;
    }
    let mut n_settled = 0u32;
    for i in 0..n {
        if levels[i] == 0 && settled[i] {
            n_settled += 1;
        }
    }
    if n_settled == n_l0 || n_settled < SIFT_COMPACT_L0_FANOUT {
        return None;
    }
    let keep = (0..n).map(|i| levels[i] != 0 || settled[i]).collect();
    Some((keep, n_l0 >= l0_max))
}

/// Computes available data bytes that fit in a maintenance step's WAL write budget,
/// keeping one page reserved for incidental WAL (`rewrite_output_budget` in `vacuum/run.c`).
#[inline]
pub const fn vac_rewrite_output_budget(budget: u64, spent: u64, page_cost: u64) -> u64 {
    const BLCKSZ_U64: u64 = 8192;
    if page_cost == 0 {
        return 0;
    }
    let avail = budget.saturating_sub(spent);
    let fit = avail / page_cost;
    fit.saturating_sub(1).saturating_mul(BLCKSZ_U64)
}

/// Returns whether a column-delta chain on an index partition is due for folding
/// (`sift_f2_fold_due` index path in `vacuum/run.c`).
#[inline]
pub const fn vac_index_fold_due(
    npages: u32,
    anchor_flags: u16,
    bytes: u64,
    ceiling: u32,
    min_pages: u32,
) -> bool {
    const TID_ONLY: u16 = sift_f2_manifest::SIFT_CDLA_TID_ONLY;
    const BLCKSZ_U64: u64 = 8192;
    const L2_SHARE: u64 = crate::tiered::SIFT_COMPACT_L2_SHARE;
    npages >= ceiling
        || ((anchor_flags & TID_ONLY) == 0
            && npages >= min_pages
            && (npages as u64)
                .saturating_mul(BLCKSZ_U64)
                .saturating_mul(L2_SHARE)
                >= bytes)
}

/// Checks whether `(part_gen, header_blk)` appears in the prechecked `sealable` list
/// (`noted_sealable` in `vacuum/seal.c`).
#[inline]
pub fn vac_noted_sealable(sealable: &[(u64, u32)], part_gen: u64, header_blk: u32) -> bool {
    sealable
        .iter()
        .any(|&(g, blk)| g == part_gen && blk == header_blk)
}

/// Sums reusable FSM blocks across all size classes (`fsm_reusable_from_stats` in `vacuum/run.c`).
#[inline]
pub fn vac_fsm_reusable_total(class_blocks: &[u64]) -> u64 {
    class_blocks.iter().copied().sum()
}

/// Priority classification returned by [`vac_classify_compact_request`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VacCompactReqClass {
    None,
    L0UrgentP0 { urgency: u32 },
    L0ThresholdP1 { urgency: u32 },
    DeadOrCdP1,
    L2P2,
}

/// Classifies a partition compaction maintenance request (`sift_f2_vac_request_compact`).
#[allow(clippy::too_many_arguments)]
pub const fn vac_classify_compact_request(
    l0_count: u32,
    l0_threshold: u32,
    keep_dead: bool,
    single_dead_l0: bool,
    partition_dead_due: bool,
    cdpages: u32,
    cd_fold_max_pages: u32,
    planned: bool,
) -> VacCompactReqClass {
    if l0_count >= SIFT_COMPACT_L0_MAX {
        return VacCompactReqClass::L0UrgentP0 { urgency: l0_count };
    }
    if l0_count >= l0_threshold {
        return VacCompactReqClass::L0ThresholdP1 { urgency: l0_count };
    }
    if (!keep_dead && single_dead_l0) || cdpages >= cd_fold_max_pages {
        return VacCompactReqClass::DeadOrCdP1;
    }
    if planned || (!keep_dead && partition_dead_due) || cdpages > 0 {
        return VacCompactReqClass::L2P2;
    }
    VacCompactReqClass::None
}

/// Plans vacuum compaction groups for one partition (`sift_f2_vac_plan_partition`).
#[allow(clippy::too_many_arguments)]
pub fn plan_partition_vacuum(
    entry: &SiftPartitionEntry,
    parts: &[SiftPartDesc],
    horizon: u64,
    cut: &CompactCut,
    mode: CompactMode,
    vac_mode: VacuumMode,
    compact_flags: u8,
    budget: u64,
    l0_crowded: bool,
    keep_dead: bool,
    dirty_time: u16,
) -> VacuumPlan {
    let seal_l0 = if entry.is_tail_backed() {
        entry.disk_tail_blk().is_valid()
    } else {
        BlockNo::new(entry.l0_slab_blk).is_valid()
    };
    if vac_mode == VacuumMode::MergeAll {
        return VacuumPlan {
            part_id: entry.part_id,
            key_lo: entry.key_lo,
            groups: plan_compact_all(parts, budget, Some(cut)),
            settle_deltas: false,
            seal_l0,
        };
    }

    let mut policy = CompactPolicy::default();
    if (compact_flags & SIFT_COMPACT_SETTLE_L0) != 0 {
        policy.l0_threshold = 1;
    }
    let mut chain = CompactChain {
        policy,
        fold_gens: Vec::new(),
        dirty_time: dirty_time & (SIFT_CDLA_DIRTY_TIME0 | SIFT_CDLA_DIRTY_TIME1),
        l0_crowded,
        defer_l2_tiered: false,
        rewrite_dead: (compact_flags & SIFT_COMPACT_REWRITE_DEAD) != 0,
        keep_dead,
        mode,
        allow_overlap_reorder: true,
    };

    let mut groups = if let Some((filtered, settled_crowded)) = select_settled_l0(parts, horizon) {
        let orig_crowded = chain.l0_crowded;
        chain.l0_crowded |= settled_crowded;
        let g = plan_compact_chained(&filtered, budget, Some(cut), &chain);
        if g.is_empty() {
            chain.l0_crowded = orig_crowded;
            plan_compact_chained(parts, budget, Some(cut), &chain)
        } else {
            g
        }
    } else {
        plan_compact_chained(parts, budget, Some(cut), &chain)
    };

    if mode == CompactMode::Light && (compact_flags & SIFT_COMPACT_REWRITE_DEAD) == 0 {
        groups.retain(|g| {
            if !g.join && g.gens.len() == 1 {
                parts
                    .iter()
                    .find(|p| p.part_gen == g.gens[0])
                    .is_none_or(|p| part_l0_settled(p, horizon))
            } else {
                true
            }
        });
    }

    let settle_deltas = (entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0
        && (compact_flags & SIFT_COMPACT_FOLD_DELTA) == 0;
    VacuumPlan {
        part_id: entry.part_id,
        key_lo: entry.key_lo,
        groups,
        settle_deltas,
        seal_l0,
    }
}

/// Seals a partition's L0 slab chain / `L0SD` shard directory into a fresh immutable L1 part,
/// atomically swapping the manifest (`set_l0_slab = INVALID`, `add_parts = [l1]`) and retiring
/// all drained L0 slab pages to `FsmEngine` (`seal_l0_to_l1`).
#[allow(clippy::too_many_arguments)]
pub fn seal_l0_to_l1<H: Host + PartHost, L: BlockLifecycleHooks + Copy, O: XidOracle + ?Sized>(
    engine: &ManifestEngine<'_, H, L>,
    part_id: u64,
    key_lo: BoundBytes,
    spec: &PartSpec,
    horizon: u64,
    granule_rows: usize,
    horizons: &FsmHorizons,
    oracle: &O,
) -> Result<Option<SiftPartDesc>, SiftError> {
    let host = engine.host();
    let rel = engine.rel();
    let (_, mr) = engine.read_directory()?;
    let Some(entry) = mr
        .entries
        .iter()
        .find(|e| e.part_id == part_id && e.key_lo == key_lo)
    else {
        return Ok(None);
    };
    let tv = read_part_tail(host, rel, entry)?;
    if !tv.l0_head.is_valid() {
        return Ok(None);
    }

    let lc = engine.lifecycle();
    let l0_store = FsmL0Store::new(engine.fsm(), host, &lc, rel, part_id as u32, *horizons);
    let scan = l0_scan(&l0_store, tv.l0_head, true)?;

    // Decode all L0 batches into a RowBuf, dropping aborted rows and freezing settled ones.
    let mut rb = RowBuf::new(spec);
    for raw_batch in &scan.batches {
        let bh = L0BatchHeader::decode(raw_batch)?;
        let xmin = bh.xmin;
        let final_xmin = if xmin == FROZEN_XID || xmin == INVALID_XID {
            FROZEN_XID
        } else {
            match oracle.status(xmin) {
                XidStatus::Aborted => continue,
                XidStatus::Committed if u64::from(xmin) < horizon => FROZEN_XID,
                _ => xmin,
            }
        };
        let mut batch_rb = RowBuf::new(spec);
        decode_batch(raw_batch, &mut batch_rb, spec, None, host)?;
        for r in 0..batch_rb.len() {
            rb.copy_row_from(&batch_rb, r, final_xmin, batch_rb.cmin[r], 0)?;
        }
    }

    let mut add_parts = Vec::new();
    let mut out_desc = None;
    if !rb.is_empty() {
        rb.sort(spec);
        let new_gen = engine.new_gen(1)?;
        let (desc, _) = write_rowbuf_as_part(
            engine,
            part_id as u32,
            new_gen,
            1,
            0,
            &rb,
            spec,
            granule_rows,
            None,
            horizons,
        )?;
        out_desc = Some(desc);
        add_parts.push(desc);
    }

    let mut release_extents = Vec::with_capacity(scan.pages.len());
    for blk in scan.pages {
        if blk.is_valid() {
            release_extents.push(ExtentRange::single(blk)?);
        }
    }
    let edit = ManifestEdit {
        part_id,
        key_lo,
        add_parts,
        set_l0_slab: Some((BlockNo::INVALID, 0, 0)),
        release_extents,
        safe_xid: horizon,
        ..ManifestEdit::default()
    };
    engine.commit_edit(&edit, horizons)?;
    Ok(out_desc)
}

/// Settles due deletion vectors (`SIFT_PART_FLAG_DV_SETTLED`) and seals all-visible parts
/// (`SIFT_PART_FLAG_ALL_VISIBLE`) in one atomic manifest commit per partition
/// (`sift_f2_vac_settle_or_seal_parts`).
/// Returns `(parts_sealed, dvs_settled)`.
#[allow(clippy::too_many_arguments)]
pub fn settle_or_seal_parts<
    H: Host + PartHost,
    L: BlockLifecycleHooks + Copy,
    O: XidOracle + ?Sized,
>(
    engine: &ManifestEngine<'_, H, L>,
    part_id: u64,
    key_lo: BoundBytes,
    filter_gens: Option<&[u64]>,
    settle_dv: bool,
    horizon: u64,
    horizons: &FsmHorizons,
    oracle: &O,
) -> Result<(usize, usize), SiftError> {
    let host = engine.host();
    let rel = engine.rel();
    let (meta, mr) = engine.read_directory()?;
    let Some(entry) = mr
        .entries
        .iter()
        .find(|e| e.part_id == part_id && e.key_lo == key_lo)
    else {
        return Ok((0, 0));
    };
    let pl = read_partlist(host, rel, entry, meta.data.high_water.max(64) as usize)?;
    let want: Option<HashSet<u64>> = filter_gens.map(|gs| gs.iter().copied().collect());

    let mut updates = Vec::new();
    let mut expects = Vec::new();
    let mut release_extents = Vec::new();
    let mut sealed = 0usize;
    let mut dvs_settled = 0usize;

    for orig in &pl.parts {
        if let Some(ref w) = want
            && !w.contains(&orig.part_gen)
        {
            continue;
        }
        let mut d = *orig;
        let mut changed = false;

        // 1. Settle DV if due and past horizon.
        if settle_dv
            && BlockNo::new(d.dv_blk).is_valid()
            && d.dv_nblocks > 0
            && (d.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) == 0
            && (d.dv_max_xid == 0 || d.dv_max_xid < horizon)
        {
            let dv_ref = DvExtentRef {
                blk: BlockNo::new(d.dv_blk),
                nblocks: d.dv_nblocks,
                dv_gen: d.dv_gen,
                stream_len: 0,
            };
            let grows = vec![8192u16; d.ngranules.max(1) as usize];
            let dv_orig = read_delvec(host, rel, dv_ref, d.part_gen, &grows, oracle)?;
            let new_dv_gen = engine.new_gen(1)?;
            let (dv, _) = dv_orig.settle(horizon, new_dv_gen, oracle);
            if (dv.stream_flags & SIFT_DV_FLAG_ALL_SETTLED) != 0 {
                if dv.ndead_total() == 0 {
                    // All marks aborted — drop DV extent completely.
                    release_extents.push(ExtentRange::new(dv_ref.blk, dv_ref.nblocks)?);
                    d.dv_blk = BlockNo::INVALID.as_u32();
                    d.dv_nblocks = 0;
                    d.dv_gen = 0;
                    d.ndead = 0;
                    d.dv_max_xid = 0;
                    d.flags &= !(SIFT_PART_FLAG_DV_SETTLED as u16);
                } else {
                    let bytes = dv.encode_v2(oracle)?;
                    let new_ref = write_dv_stream(
                        engine.fsm(),
                        host,
                        rel,
                        part_id as u32,
                        new_dv_gen,
                        &bytes,
                        horizons,
                        &engine.lifecycle(),
                    )?;
                    release_extents.push(ExtentRange::new(dv_ref.blk, dv_ref.nblocks)?);
                    d.dv_blk = new_ref.blk.as_u32();
                    d.dv_nblocks = new_ref.nblocks;
                    d.dv_gen = new_ref.dv_gen;
                    d.ndead = dv.ndead_total();
                    d.dv_max_xid = dv.stream_xid_max;
                    d.flags |= SIFT_PART_FLAG_DV_SETTLED as u16;
                }
                changed = true;
                dvs_settled += 1;
            }
        }

        // 2. Seal part as ALL_VISIBLE when all inserters committed before `horizon`.
        let needs_seal = (d.flags & (SIFT_PART_FLAG_ALL_VISIBLE as u16)) == 0
            || (d.flags & (SIFT_PART_FLAG_UNFROZEN as u16)) != 0;
        let inserters_settled = if d.max_xid == 0 || d.max_xid == u64::from(FROZEN_XID) {
            true
        } else if d.max_xid < horizon {
            oracle.status(d.max_xid as u32) == XidStatus::Committed
        } else {
            false
        };
        if needs_seal && inserters_settled {
            d.flags |= SIFT_PART_FLAG_ALL_VISIBLE as u16;
            d.flags &= !(SIFT_PART_FLAG_UNFROZEN as u16);
            changed = true;
            sealed += 1;
        }

        if changed {
            expects.push(*orig);
            updates.push(d);
        }
    }

    if !updates.is_empty() {
        let edit = ManifestEdit {
            part_id,
            key_lo,
            update_parts: updates,
            expect_parts: Some(expects),
            release_extents,
            safe_xid: horizon,
            ..ManifestEdit::default()
        };
        engine.commit_edit(&edit, horizons)?;
    }
    Ok((sealed, dvs_settled))
}

/// Runs a full `VACUUM` / `sift.maintain()` maintenance pass over the relation:
/// 1. Seals pending L0 slabs into L1 parts
/// 2. Plans & executes LSM compaction groups per partition
/// 3. Settles due DVs and seals all-visible parts
/// 4. Optionally merges small idle neighbouring partitions
/// 5. Reclaims matured FSM quarantine extents and coordinates `tail_shrink`.
#[allow(clippy::too_many_arguments)]
pub fn run_vacuum<H: Host + PartHost, L: BlockLifecycleHooks + Copy, O: XidOracle + ?Sized>(
    engine: &ManifestEngine<'_, H, L>,
    spec: &PartSpec,
    vac_mode: VacuumMode,
    cut: &CompactCut,
    horizon: u64,
    budget: u64,
    allow_truncate: bool,
    horizons: &FsmHorizons,
    oracle: &O,
) -> Result<VacuumReport, SiftError> {
    let mut report = VacuumReport::default();
    let (_, mr) = engine.read_directory()?;
    let crowded = crate::tiered::l0_crowded(&mr.entries);
    let compact_mode = match vac_mode {
        VacuumMode::Cleanup => CompactMode::Autovacuum,
        VacuumMode::Maintain => CompactMode::Light,
        VacuumMode::Full | VacuumMode::MergeAll => CompactMode::Foreground,
    };

    for entry in &mr.entries {
        // Step 1: Seal any pending L0 slab chain into L1.
        if seal_l0_to_l1(
            engine,
            entry.part_id,
            entry.key_lo,
            spec,
            horizon,
            sift_granule::GRANULE_ROWS,
            horizons,
            oracle,
        )?
        .is_some()
        {
            report.l0_slabs_sealed += 1;
        }

        // Step 2: Plan and run compaction groups for this partition.
        let (meta, cur_mr) = engine.read_directory()?;
        let Some(fresh) = cur_mr
            .entries
            .iter()
            .find(|e| e.part_id == entry.part_id && e.key_lo == entry.key_lo)
        else {
            continue;
        };
        let pl = read_partlist(
            engine.host(),
            engine.rel(),
            fresh,
            meta.data.high_water.max(64) as usize,
        )?;
        let plan = plan_partition_vacuum(
            fresh,
            &pl.parts,
            horizon,
            cut,
            compact_mode,
            vac_mode,
            0,
            budget,
            crowded,
            false,
            0,
        );
        for g in &plan.groups {
            if !vac_mode_runs_group(compact_mode, &pl.parts, g) {
                continue;
            }
            let opts = CompactExecOpts {
                action: if g.join {
                    CompactAction::JoinOnly
                } else {
                    CompactAction::TryJoin
                },
                cut: *cut,
                horizon,
                keep_level: g.keep_level,
                ..CompactExecOpts::default()
            };
            let (_, cres): (Vec<SiftPartDesc>, CompactResult) = execute_compaction(
                engine,
                fresh.part_id,
                fresh.key_lo,
                &g.gens,
                spec,
                &opts,
                horizons,
                oracle,
            )?;
            if cres.nparts_in > 0 {
                report.groups_compacted += 1;
                report.rows_compacted += cres.rows_out;
                report.dead_dropped += cres.dead_dropped;
            }
        }

        // Step 3: Settle due DVs and seal all-visible parts.
        let (s, d) = settle_or_seal_parts(
            engine,
            fresh.part_id,
            fresh.key_lo,
            None,
            true,
            horizon,
            horizons,
            oracle,
        )?;
        report.parts_sealed += s;
        report.dvs_settled += d;
    }

    // Step 4: Merge small idle neighbouring partitions in Full / MergeAll modes.
    if matches!(vac_mode, VacuumMode::Full | VacuumMode::MergeAll) {
        report.neighbours_merged = merge_neighbours(engine, horizons, 0)?;
    }

    // Step 5: Reclaim matured FSM quarantine + optional tail shrink.
    report.fsm_blocks_reclaimed = engine.fsm().reclaim(horizons)?;
    if allow_truncate {
        let ts = engine.fsm().tail_shrink(horizons, false)?;
        report.tail_shrink = Some(ts);
    }
    Ok(report)
}
