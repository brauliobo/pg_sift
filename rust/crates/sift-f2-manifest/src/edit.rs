//! Safe Rust `PartList` edit orchestration (`part_edit.c`) and `PartTail`
//! snapshot/in-place record helpers (`tail.c`).

use std::collections::HashSet;

use sift_f2_wire::page::BLCKSZ;
use sift_host::{BlockNo, SiftError};

use crate::manifest::edit::{
    AppliedPartUpdate, apply_part_updates_in_place, check_part_in_partition, drop_parts_from_slice,
};
use crate::part_tail::PartTailView;
use crate::partlist::{delta_fits, fold_add, fold_entry};
use crate::wire::{
    SIFT_CDLA_INDEXED_DIR, SIFT_PART_FLAG_PACKED_SLOT, SIFT_PART_TAIL_VER,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTLIST_CAP, SIFT_PARTLIST_DELTA_MAX_DEPTH,
    SiftColDeltaAnchor, SiftL0Bounds, SiftPartDesc, SiftPartitionEntry,
};

const INVALID_BLK: u32 = BlockNo::INVALID.as_u32();

/// Complete result of applying drops, updates, and adds to a partition's parts list
/// (`edit_parts` + `write_edited_parts` in `part_edit.c`).
#[derive(Clone, Debug)]
pub struct EditedPartsOutcome {
    pub parts: Vec<SiftPartDesc>,
    pub dropped: Vec<SiftPartDesc>,
    pub applied_updates: Vec<AppliedPartUpdate>,
    pub expire_gens: Vec<u64>,
    pub anchor: SiftColDeltaAnchor,
    pub has_anchor: bool,
    pub use_delta: bool,
    pub set_cd_dir: bool,
    pub new_min_xid: u64,
    pub least_gen: u64,
}

#[inline]
fn older_active(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else if a == 0 || b < a {
        b
    } else {
        a
    }
}

#[derive(Debug)]
pub struct ApplyFullPartlistEditArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub f21: bool,
    pub relist: bool,
    pub entry: &'a0 mut SiftPartitionEntry,
    pub cur_parts: Vec<SiftPartDesc>,
    pub drop_gens: &'a1 [u64],
    pub update_parts: &'a2 [SiftPartDesc],
    pub expect_parts: Option<&'a3 [SiftPartDesc]>,
    pub add_parts: &'a4 [SiftPartDesc],
    pub set_col_delta: bool,
    pub new_col_delta: SiftColDeltaAnchor,
    pub cur_anchor: SiftColDeltaAnchor,
    pub prev_depth: u16,
}
/// Applies `drop_gens`, `update_parts`/`expect_parts`, `add_parts`, and optional
/// legacy `col_delta` anchor update to `cur_parts`, updating `entry` summary fields
/// and deciding whether a Format 2.1 delta page may be emitted (`edit_parts` +
/// `write_edited_parts` in `part_edit.c`).
pub fn apply_full_partlist_edit(
    ApplyFullPartlistEditArgs {
        f21,
        relist,
        entry,
        mut cur_parts,
        drop_gens,
        update_parts,
        expect_parts,
        add_parts,
        set_col_delta,
        new_col_delta,
        cur_anchor,
        prev_depth,
    }: ApplyFullPartlistEditArgs<'_, '_, '_, '_, '_>,
) -> Result<EditedPartsOutcome, SiftError> {
    for p in add_parts {
        if (p.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0 {
            return Err(SiftError::invariant(
                "a packed descriptor must replace an existing generation",
            ));
        }
    }

    let drop_res = drop_parts_from_slice(&cur_parts, drop_gens, entry.part_id)?;
    cur_parts = drop_res.kept;
    let applied_updates =
        apply_part_updates_in_place(entry, &mut cur_parts, update_parts, expect_parts)?;

    let mut seen_gens: HashSet<u64> = cur_parts.iter().map(|p| p.part_gen).collect();
    let mut new_min_xid = 0u64;
    for p in add_parts {
        check_part_in_partition(entry, p)?;
        if !seen_gens.insert(p.part_gen) {
            return Err(SiftError::invalid(format!(
                "partition {} already has a part of generation {}",
                entry.part_id, p.part_gen
            )));
        }
        cur_parts.push(*p);
        new_min_xid = older_active(new_min_xid, p.min_xid);
    }

    let mut anchor = cur_anchor;
    let mut set_cd_dir = false;
    let tail_backed = entry.is_tail_backed();
    if !tail_backed && set_col_delta {
        anchor = new_col_delta;
        if !anchor.is_sane() {
            return Err(SiftError::invalid(format!(
                "the column delta anchor of partition {} is not valid",
                entry.part_id
            )));
        }
        new_min_xid = older_active(new_min_xid, anchor.min_xid);
        set_cd_dir = (anchor.flags & SIFT_CDLA_INDEXED_DIR) != 0;
    }

    let has_anchor = !tail_backed && anchor.has_chain();
    if has_anchor && cur_parts.is_empty() {
        return Err(SiftError::prereq(
            format!(
                "partition {} would keep a column delta chain and have no part",
                entry.part_id
            ),
            "The edit that drops the last part of a partition clears its chain.",
        ));
    }

    fold_entry(entry, &cur_parts);
    let least_gen = cur_parts.iter().map(|p| p.part_gen).min().unwrap_or(0);
    if !tail_backed {
        if has_anchor {
            entry.flags |= SIFT_PARTENTRY_HAS_COL_DELTA;
        } else {
            entry.flags &= !SIFT_PARTENTRY_HAS_COL_DELTA;
        }
    }

    let use_delta = f21
        && !relist
        && cur_parts.len() > SIFT_PARTLIST_CAP
        && entry.manifest_blk != INVALID_BLK
        && usize::from(prev_depth + 1) < SIFT_PARTLIST_DELTA_MAX_DEPTH
        && delta_fits(
            drop_gens.len(),
            add_parts.len(),
            update_parts.len(),
            has_anchor,
        );

    Ok(EditedPartsOutcome {
        parts: cur_parts,
        dropped: drop_res.dropped,
        applied_updates,
        expire_gens: drop_res.expired_remote,
        anchor,
        has_anchor,
        use_delta,
        set_cd_dir,
        new_min_xid,
        least_gen,
    })
}

/// Applies the Format 2.1 O(1) fast-add fold onto `entry` (`write_edited_parts` fast path).
pub fn apply_fast_add_fold(
    entry: &mut SiftPartitionEntry,
    add_parts: &[SiftPartDesc],
    has_anchor: bool,
) {
    fold_add(entry, add_parts);
    if !entry.is_tail_backed() {
        if has_anchor {
            entry.flags |= SIFT_PARTENTRY_HAS_COL_DELTA;
        } else {
            entry.flags &= !SIFT_PARTENTRY_HAS_COL_DELTA;
        }
    }
}

/// C-ABI mirror of `SiftXlPartTailSet` (`src/core/f2/meta.h`, 208 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CXlPartTailSet {
    pub gen_val: u64,
    pub tail_seq: u64,
    pub part_id: u32,
    pub is_new: u8,
    pub pad: [u8; 3],
    pub l0_head: u32,
    pub l0_pages: u32,
    pub l0_rows: u64,
    pub pd_head: u32,
    pub pd_pages: u32,
    pub pd_recs: u64,
    pub col_delta: SiftColDeltaAnchor,
    pub l0_bounds: SiftL0Bounds,
}

#[derive(Debug)]
pub struct BuildInPlaceTailXlogRecArgs<'a0> {
    pub page: &'a0 [u8; BLCKSZ],
    pub blk: u32,
    pub part_id: u32,
    pub set_l0: bool,
    pub l0_head: u32,
    pub l0_pages: u32,
    pub l0_rows: u64,
    pub set_pd: bool,
    pub pd_head: u32,
    pub pd_pages: u32,
    pub pd_recs: u64,
    pub set_cd: bool,
    pub cd: Option<SiftColDeltaAnchor>,
    pub set_l0_bounds: bool,
    pub l0_bounds: Option<SiftL0Bounds>,
}
/// Builds a `SiftXlPartTailSet` WAL record from the current `PartTail` page buffer and
/// selective field updates (`update_in_place` in `tail.c`).
pub fn build_in_place_tail_xlog_rec(
    BuildInPlaceTailXlogRecArgs {
        page,
        blk,
        part_id,
        set_l0,
        l0_head,
        l0_pages,
        l0_rows,
        set_pd,
        pd_head,
        pd_pages,
        pd_recs,
        set_cd,
        cd,
        set_l0_bounds,
        l0_bounds,
    }: BuildInPlaceTailXlogRecArgs<'_>,
) -> Result<CXlPartTailSet, SiftError> {
    let cur: PartTailView =
        crate::part_tail::decode_part_tail_page(page, BlockNo::new(blk), part_id)?;
    let eff_l0 = if set_l0 {
        l0_head
    } else {
        cur.l0_head.as_u32()
    };
    let eff_bounds = if eff_l0 == INVALID_BLK {
        SiftL0Bounds::default()
    } else if set_l0_bounds {
        l0_bounds.unwrap_or_default()
    } else if cur.tail_ver >= SIFT_PART_TAIL_VER {
        cur.l0_bounds
    } else {
        SiftL0Bounds::default()
    };
    Ok(CXlPartTailSet {
        gen_val: cur.tail_gen,
        tail_seq: cur.tail_seq.saturating_add(1),
        part_id,
        is_new: 0,
        pad: [0; 3],
        l0_head: eff_l0,
        l0_pages: if set_l0 { l0_pages } else { cur.l0_pages },
        l0_rows: if set_l0 { l0_rows } else { cur.l0_rows },
        pd_head: if set_pd {
            pd_head
        } else {
            cur.pd_head.as_u32()
        },
        pd_pages: if set_pd { pd_pages } else { cur.pd_pages },
        pd_recs: if set_pd { pd_recs } else { cur.pd_recs },
        col_delta: if set_cd {
            cd.unwrap_or_else(SiftColDeltaAnchor::none)
        } else {
            cur.col_delta
        },
        l0_bounds: eff_bounds,
    })
}

/// Checks whether two partition-directory snapshots have identical partition identity,
/// manifest generation, and tail pointers (`snapshot_entries_match` in `tail.c`).
pub fn snapshot_entries_match_slice(
    plan: &[SiftPartitionEntry],
    cur: &[SiftPartitionEntry],
) -> bool {
    if plan.len() != cur.len() {
        return false;
    }
    plan.iter().zip(cur.iter()).all(|(a, b)| {
        a.part_id == b.part_id
            && a.manifest_gen == b.manifest_gen
            && a.disk_tail_blk() == b.disk_tail_blk()
            && a.is_tail_backed() == b.is_tail_backed()
    })
}

/// Checks whether a captured partition entry moved incompatibly across a manifest version
/// change (`sift_part_tail_read_chain_at` in `tail.c`).
/// Returns `0` = unchanged, `1` = moved (abort), `2` = need `entry_has_part_gen` check.
pub fn eval_tail_chain_move(
    orig: &SiftPartitionEntry,
    now: &SiftPartitionEntry,
    snap_manifest_ver: u64,
    in_recovery: bool,
    part_gen: u64,
) -> i32 {
    let moved = now.part_id != orig.part_id
        || now.manifest_gen != orig.manifest_gen
        || now.disk_tail_blk() != orig.disk_tail_blk();
    if !moved {
        return 0;
    }
    if snap_manifest_ver != 0
        || in_recovery
        || part_gen == u64::MAX
        || part_gen == 0
        || now.part_id != orig.part_id
    {
        return 1;
    }
    if now.manifest_gen != orig.manifest_gen {
        return 2;
    }
    0
}

/// Checks whether any partition in `entries` needs tail hydration (`plan_needs_hydration`).
pub fn plan_needs_hydration_all(entries: &[SiftPartitionEntry]) -> bool {
    entries.iter().any(|e| {
        e.disk_tail_blk().as_u32() != INVALID_BLK
            || (!e.is_tail_backed() && (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
    })
}

#[derive(Debug)]
pub struct CombineIsEntryOnlyArgs {
    pub has_owners: bool,
    pub set_scopes: bool,
    pub set_tier: bool,
    pub set_cd_dir: bool,
    pub set_part_tail: bool,
    pub set_ptal_v2: bool,
    pub d_partitions: i32,
    pub nstruct_release: i32,
}
/// Evaluates whether a manifest `Change` affects only one partition entry and its retired
/// blocks so it may take the commit combiner fast path (`entry_only` in `combine.c`).
#[inline]
pub const fn combine_is_entry_only(
    CombineIsEntryOnlyArgs {
        has_owners,
        set_scopes,
        set_tier,
        set_cd_dir,
        set_part_tail,
        set_ptal_v2,
        d_partitions,
        nstruct_release,
    }: CombineIsEntryOnlyArgs,
) -> bool {
    !has_owners
        && !set_scopes
        && !set_tier
        && !set_cd_dir
        && !set_part_tail
        && !set_ptal_v2
        && d_partitions == 0
        && nstruct_release == 0
}

/// Applies one combined delta entry update against `before`, computing accounting deltas
/// and whether `tail_bump` is needed (`publish_batch` loop in `combine.c`).
pub fn apply_combined_entry_delta(
    before: &SiftPartitionEntry,
    after: &SiftPartitionEntry,
) -> (i64, i64, i64, i64, bool) {
    let d_rows = after.total_rows.wrapping_sub(before.total_rows) as i64;
    let d_dead = after.total_dead.wrapping_sub(before.total_dead) as i64;
    let d_bytes = after.total_bytes.wrapping_sub(before.total_bytes) as i64;
    let d_l0 = i64::from(after.l0_count) - i64::from(before.l0_count);
    let tail_bump = after.is_tail_backed() && before.disk_tail_blk() != after.disk_tail_blk();
    (d_rows, d_dead, d_bytes, d_l0, tail_bump)
}

/// Checks via `Host` whether `entry`'s partlist contains `part_gen` (`entry_has_part_gen` in `tail.c`).
pub fn part_list_contains_gen_via<H: sift_host::Host>(
    host: &H,
    rel: sift_host::RelHandle,
    entry: &SiftPartitionEntry,
    part_gen: u64,
) -> Result<bool, SiftError> {
    if entry.manifest_blk == INVALID_BLK || entry.nparts == 0 {
        return Ok(false);
    }
    let read = crate::partlist::read_partlist(host, rel, entry, usize::MAX)?;
    Ok(read.parts.iter().any(|p| p.part_gen == part_gen))
}
