//! Retention partition-part dropping (`drop/{parts,plan}.{h,c}`) and safe full
//! partition drop with atomic manifest publish and FSM extent retirement.

use std::collections::HashSet;

use sift_f2_fsm::{BlockLifecycleHooks, FsmHorizons};
use sift_f2_l0::{FsmL0Store, l0_scan, pd_read_chain};
use sift_f2_manifest::{
    BoundBytes, ManifestEdit, ManifestEngine, SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1,
    SIFT_PART_EXT_EXPIRED, SIFT_PART_EXT_REMOTE, SIFT_PARTENTRY_HAS_COL_DELTA, SiftColDeltaAnchor,
    SiftPartDesc, SiftPartitionEntry, TtlPlan, TtlVerdict, classify_ttl, plan_ttl,
    read_col_delta_chain, read_part_tail, read_partlist,
};
use sift_f2_part::{PartHost, open_part};
use sift_f2_wire::tags::SIFT_PART_FLAG_UNFROZEN;
use sift_host::{BlockNo, ExtentRange, Host, SiftError};

use crate::alloc::{collect_parts_release_extents, part_owned_ranges};

/// Tally returned by `sift.drop_parts_before()` (`SiftDropResult`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DropResult {
    pub parts_dropped: i32,
    pub rows_dropped: i64,
    pub bytes_reclaimed: i64,
    pub parts_partial: i32,
    pub parts_unsettled: i32,
}

/// Converts a microsecond timestamp cutoff into the unit of a time column, rounding up
/// so no row strictly newer than `clock_us` is considered expired (`sift_drop_cutoff_units`).
#[inline]
pub const fn drop_cutoff_units(clock_us: i64, unit: i64) -> i64 {
    clock_us / unit + if clock_us % unit > 0 { 1 } else { 0 }
}

/// Returns `true` when no part in partition `e` can hold a row older than `cutoff` on `slot`
/// (`sift_drop_partition_skippable`).
#[inline]
pub const fn drop_partition_skippable(
    e: &SiftPartitionEntry,
    has_col_delta: bool,
    slot: usize,
    cutoff: i64,
) -> bool {
    !has_col_delta && slot < e.time_min.len() && e.time_min[slot] >= cutoff
}

/// Returns `true` when `anchor` indicates column deltas patched time column `slot`
/// (`sift_drop_time_dirty`).
#[inline]
pub const fn drop_time_dirty(anchor: &SiftColDeltaAnchor, slot: usize) -> bool {
    let bit = if slot == 0 {
        SIFT_CDLA_DIRTY_TIME0
    } else {
        SIFT_CDLA_DIRTY_TIME1
    };
    (anchor.flags & bit) != 0
}

/// Plans retention drops and marks for one partition purely from descriptors (`sift_drop_plan`).
pub fn plan_drop(
    parts: &[SiftPartDesc],
    slot: usize,
    cutoff: i64,
    horizon: u64,
    time_dirty: bool,
) -> (TtlPlan, DropResult) {
    let eff_cutoff = if time_dirty { i64::MIN } else { cutoff };
    let plan = plan_ttl(parts, slot, eff_cutoff, horizon);
    let mut tally = DropResult::default();
    let drop_set: HashSet<u64> = plan.drop_gens.iter().copied().collect();

    for d in parts {
        let v = classify_ttl(d, slot, cutoff);
        if v == TtlVerdict::Partial {
            tally.parts_partial += 1;
        }
        if drop_set.contains(&d.part_gen) {
            tally.parts_dropped += 1;
            tally.rows_dropped += (d.nrows.saturating_sub(d.ndead)) as i64;
            tally.bytes_reclaimed += d.nbytes as i64;
        } else if v == TtlVerdict::Expired {
            tally.parts_unsettled += 1;
        }
    }
    (plan, tally)
}

/// Computes the newest XID that wrote or deleted a row in `dropped` (`newest_dropped`).
pub fn newest_dropped_xid(dropped: &[SiftPartDesc]) -> u64 {
    let mut newest = 0u64;
    for p in dropped {
        newest = newest.max(p.dv_max_xid);
        if (p.flags & (SIFT_PART_FLAG_UNFROZEN as u16)) != 0 {
            newest = newest.max(p.max_xid);
        }
    }
    newest
}

/// Executes `sift.drop_parts_before()` across all partitions in `engine`:
/// - Drops all wholly expired settled parts atomically per partition
/// - Marks/unmarks unsettled expired parts with `SIFT_PART_EXT_EXPIRED`
/// - Collects part extents + DV extents into FSM quarantine
/// - Invokes `on_clear_vm_range(lo_blk, hi_blk)` for every dropped part's TID range
/// - Reclaims matured FSM extents and optionally executes `tail_shrink`.
#[allow(clippy::too_many_arguments)]
pub fn execute_drop_parts_before<H, L, F>(
    engine: &ManifestEngine<'_, H, L>,
    slot: usize,
    cutoff: i64,
    horizon: u64,
    allow_truncate: bool,
    horizons: &FsmHorizons,
    mut on_clear_vm_range: F,
) -> Result<DropResult, SiftError>
where
    H: Host + PartHost,
    L: BlockLifecycleHooks + Copy,
    F: FnMut(u32, u32),
{
    let host = engine.host();
    let rel = engine.rel();
    let (meta, mr) = engine.read_directory()?;
    let max_pages = meta.data.high_water.max(64) as usize;
    let mut total = DropResult::default();

    for e in &mr.entries {
        let has_cd = (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
        let pl = read_partlist(host, rel, e, max_pages)?;
        let any_flagged = pl
            .parts
            .iter()
            .any(|p| (p.ext_flags & SIFT_PART_EXT_EXPIRED) != 0);
        if drop_partition_skippable(e, has_cd, slot, cutoff) && !any_flagged {
            continue;
        }
        let anchor = if e.is_tail_backed() {
            read_part_tail(host, rel, e)?.col_delta
        } else {
            pl.anchor
        };
        let (plan, tally) = plan_drop(
            &pl.parts,
            slot,
            cutoff,
            horizon,
            drop_time_dirty(&anchor, slot),
        );

        let mut upd = Vec::with_capacity(plan.mark_gens.len() + plan.unmark_gens.len());
        for &g in &plan.mark_gens {
            if let Some(mut p) = pl.parts.iter().find(|p| p.part_gen == g).copied() {
                p.ext_flags |= SIFT_PART_EXT_EXPIRED;
                upd.push(p);
            }
        }
        for &g in &plan.unmark_gens {
            if let Some(mut p) = pl.parts.iter().find(|p| p.part_gen == g).copied() {
                p.ext_flags &= !SIFT_PART_EXT_EXPIRED;
                upd.push(p);
            }
        }

        if !plan.drop_gens.is_empty() || !upd.is_empty() {
            let dropped_descs: Vec<SiftPartDesc> = plan
                .drop_gens
                .iter()
                .filter_map(|&g| pl.parts.iter().find(|p| p.part_gen == g).copied())
                .collect();
            for p in &dropped_descs {
                if p.tid_max != 0 {
                    on_clear_vm_range((p.tid_min >> 16) as u32, (p.tid_max >> 16) as u32);
                }
            }
            let release_extents =
                collect_parts_release_extents(host, rel, e.part_id as u32, &dropped_descs, true)?;
            let safe_xid = newest_dropped_xid(&dropped_descs);
            let edit = ManifestEdit {
                part_id: e.part_id,
                key_lo: e.key_lo,
                drop_gens: plan.drop_gens,
                update_parts: upd,
                relist: true,
                release_extents,
                safe_xid,
                ..ManifestEdit::default()
            };
            engine.commit_edit(&edit, horizons)?;
        }

        total.parts_dropped += tally.parts_dropped;
        total.rows_dropped += tally.rows_dropped;
        total.bytes_reclaimed += tally.bytes_reclaimed;
        total.parts_partial += tally.parts_partial;
        total.parts_unsettled += tally.parts_unsettled;
    }

    if total.parts_dropped > 0 {
        let _ = engine.fsm().reclaim(horizons)?;
        if allow_truncate {
            let _ = engine.fsm().tail_shrink(horizons, false)?;
        }
    }
    Ok(total)
}

/// Safely drops every part, L0 slab chain, pending-delete chain, and column-delta chain
/// owned by partition `(part_id, key_lo)`, retiring every extent cleanly to `FsmEngine`
/// in one atomic manifest commit (`drop_partition`).
pub fn drop_partition<H: Host + PartHost, L: BlockLifecycleHooks + Copy>(
    engine: &ManifestEngine<'_, H, L>,
    part_id: u64,
    key_lo: BoundBytes,
    safe_xid: u64,
    horizons: &FsmHorizons,
) -> Result<DropResult, SiftError> {
    let host = engine.host();
    let rel = engine.rel();
    let (meta, mr) = engine.read_directory()?;
    let max_pages = meta.data.high_water.max(64) as usize;
    let Some(entry) = mr
        .entries
        .iter()
        .find(|e| e.part_id == part_id && e.key_lo == key_lo)
    else {
        return Ok(DropResult::default());
    };

    let pl = read_partlist(host, rel, entry, max_pages)?;
    let tv = read_part_tail(host, rel, entry)?;
    let mut release_extents = Vec::new();
    let mut drop_gens = Vec::with_capacity(pl.parts.len());
    let mut tally = DropResult::default();

    for p in &pl.parts {
        drop_gens.push(p.part_gen);
        tally.parts_dropped += 1;
        tally.rows_dropped += p.nrows.saturating_sub(p.ndead) as i64;
        tally.bytes_reclaimed += p.nbytes as i64;
        if (p.ext_flags & SIFT_PART_EXT_REMOTE) == 0
            && (p.flags & (sift_f2_manifest::SIFT_PART_FLAG_PACKED_SLOT as u16)) == 0
            && BlockNo::new(p.header_blk).is_valid()
        {
            let opened = open_part(host, rel, p.header_blk, p.part_gen, part_id as u32)?;
            release_extents.extend(part_owned_ranges(&opened)?);
        }
        if BlockNo::new(p.dv_blk).is_valid() && p.dv_nblocks > 0 {
            release_extents.push(ExtentRange::new(BlockNo::new(p.dv_blk), p.dv_nblocks)?);
        }
        if BlockNo::new(p.col_delta_blk).is_valid() && p.col_delta_nblocks > 0 {
            release_extents.push(ExtentRange::new(
                BlockNo::new(p.col_delta_blk),
                p.col_delta_nblocks,
            )?);
        }
    }

    if tv.l0_head.is_valid() {
        let lc = engine.lifecycle();
        let l0_store = FsmL0Store::new(engine.fsm(), host, &lc, rel, part_id as u32, *horizons);
        let scan = l0_scan(&l0_store, tv.l0_head, true)?;
        for blk in scan.pages {
            if blk.is_valid() {
                release_extents.push(ExtentRange::single(blk)?);
            }
        }
    }
    if tv.pd_head.is_valid() {
        let (_, pd_pages, _) =
            pd_read_chain(host, rel, part_id as u32, tv.pd_head.as_u32(), false)?;
        for blk in pd_pages {
            if blk.is_valid() {
                release_extents.push(ExtentRange::single(blk)?);
            }
        }
    }
    let cd_anchor = if entry.is_tail_backed() {
        tv.col_delta
    } else {
        pl.anchor
    };
    if cd_anchor.has_chain() {
        let chain = read_col_delta_chain(host, rel, part_id as u32, &cd_anchor, None, max_pages)?;
        for b in chain.dir_blocks {
            release_extents.push(ExtentRange::single(b)?);
        }
        for dp in chain.pages {
            release_extents.push(ExtentRange::single(dp.blk)?);
        }
    }

    let edit = ManifestEdit {
        part_id,
        key_lo,
        drop_gens,
        set_l0_slab: tv.l0_head.is_valid().then_some((BlockNo::INVALID, 0, 0)),
        set_pend_del: tv.pd_head.is_valid().then_some((BlockNo::INVALID, 0, 0)),
        set_col_delta: cd_anchor
            .has_chain()
            .then_some(SiftColDeltaAnchor::default()),
        relist: true,
        release_extents,
        safe_xid,
        ..ManifestEdit::default()
    };
    engine.commit_edit(&edit, horizons)?;
    let _ = engine.fsm().reclaim(horizons)?;
    Ok(tally)
}
