//! Safe Rust `PartList` edit orchestration (`part_edit.c`) and `PartTail`
//! snapshot/in-place record helpers (`tail.c`).

use sift_f2_wire::page::BLCKSZ;
use sift_host::{BlockNo, SiftError};

use crate::manifest::edit::{
    AppliedPartUpdate, check_expected_part, check_part_in_partition, merge_preserved_part_flags,
};
use crate::part_tail::PartTailView;
use crate::partlist::{delta_fits, fold_add};
use crate::wire::{
    SIFT_CDLA_INDEXED_DIR, SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT, SIFT_PART_TAIL_VER,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTLIST_CAP, SIFT_PARTLIST_DELTA_MAX_DEPTH, SiftColDeltaAnchor, SiftL0Bounds,
    SiftPartDesc, SiftPartitionEntry,
};

const INVALID_BLK: u32 = BlockNo::INVALID.as_u32();

/// Where each generation stands in one of the arrays of an edit.
#[derive(Debug)]
struct Positions(Vec<(u64, usize)>);

impl Positions {
    fn new(generations: impl Iterator<Item = u64>) -> Self {
        let mut sorted: Vec<_> = generations.zip(0..).collect();
        sorted.sort_unstable();
        Self(sorted)
    }

    fn of(&self, generation: u64) -> impl Iterator<Item = usize> + '_ {
        let from = self.0.partition_point(|&(g, _)| g < generation);
        self.0[from..].iter().take_while(move |&&(g, _)| g == generation).map(|&(_, at)| at)
    }

    fn repeated(&self) -> Option<u64> {
        self.0.windows(2).find(|w| w[0].0 == w[1].0).map(|w| w[0].0)
    }
}

/// The changes one manifest edit makes to the parts of a partition, applied to one part of its list at a time.
#[derive(Debug)]
pub struct PartListEdit<'a> {
    part_id: u64,
    drop_gens: &'a [u64],
    update_parts: &'a [SiftPartDesc],
    expect_parts: Option<&'a [SiftPartDesc]>,
    add_parts: &'a [SiftPartDesc],
    drops: Positions,
    updates: Positions,
    adds: Positions,
}

impl<'a> PartListEdit<'a> {
    pub fn new(
        entry: &SiftPartitionEntry,
        drop_gens: &'a [u64],
        update_parts: &'a [SiftPartDesc],
        expect_parts: Option<&'a [SiftPartDesc]>,
        add_parts: &'a [SiftPartDesc],
    ) -> Result<Self, SiftError> {
        if add_parts.iter().any(|p| (p.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0) {
            return Err(SiftError::invariant("a packed descriptor must replace an existing generation"));
        }
        if expect_parts.is_some_and(|expected| expected.len() != update_parts.len()) {
            return Err(SiftError::invalid("expect_parts length must match update_parts length"));
        }
        let edit = Self {
            part_id: entry.part_id,
            drop_gens,
            update_parts,
            expect_parts,
            add_parts,
            drops: Positions::new(drop_gens.iter().copied()),
            updates: Positions::new(update_parts.iter().map(|p| p.part_gen)),
            adds: Positions::new(add_parts.iter().map(|p| p.part_gen)),
        };
        if let Some(generation) = edit.drops.repeated() {
            return Err(edit.no_part_to_drop(generation));
        }
        update_parts.iter().chain(add_parts).try_for_each(|p| check_part_in_partition(entry, p))?;
        if let Some(generation) = edit.adds.repeated() {
            return Err(edit.already_a_part(generation));
        }
        Ok(edit)
    }

    fn no_part_to_drop(&self, generation: u64) -> SiftError {
        SiftError::invalid(format!("partition {} has no part of generation {generation}", self.part_id))
    }

    fn already_a_part(&self, generation: u64) -> SiftError {
        SiftError::invalid(format!("partition {} already has a part of generation {generation}", self.part_id))
    }

    /// The part after the edit, or `None` when the edit drops it; `note` gets every update with its position.
    pub fn next_version(
        &self,
        part: &SiftPartDesc,
        mut note: impl FnMut(usize, AppliedPartUpdate),
    ) -> Result<Option<SiftPartDesc>, SiftError> {
        if self.drops.of(part.part_gen).next().is_some() {
            return Ok(None);
        }
        let mut now = *part;
        for at in self.updates.of(part.part_gen) {
            if let Some(expected) = self.expect_parts {
                check_expected_part(&now, &expected[at])?;
            }
            let updated = merge_preserved_part_flags(&now, self.update_parts[at]);
            note(at, AppliedPartUpdate { prev: now, updated });
            now = updated;
        }
        Ok(Some(now))
    }
}

/// The values of `found` by position, or the first of the `wanted` positions that is missing.
fn in_order<T>(mut found: Vec<(usize, T)>, wanted: usize) -> Result<Vec<T>, usize> {
    found.sort_unstable_by_key(|&(at, _)| at);
    match (0..wanted).find(|&at| found.get(at).is_none_or(|f| f.0 != at)) {
        Some(missing) => Err(missing),
        None => Ok(found.into_iter().map(|(_, value)| value).collect()),
    }
}

/// What an edit makes of the list, gathered while the old list is read; it keeps only the parts the edit names.
#[derive(Debug)]
pub struct EditedList<'a> {
    edit: &'a PartListEdit<'a>,
    entry: SiftPartitionEntry,
    dropped: Vec<(usize, SiftPartDesc)>,
    applied: Vec<(usize, AppliedPartUpdate)>,
    least_gen: Option<u64>,
}

/// Result of an edit of a partition's parts.
#[derive(Clone, Debug)]
pub struct EditedPartsOutcome {
    pub entry: SiftPartitionEntry,
    pub dropped: Vec<SiftPartDesc>,
    pub applied_updates: Vec<AppliedPartUpdate>,
    pub expire_gens: Vec<u64>,
    pub anchor: SiftColDeltaAnchor,
    pub has_anchor: bool,
    pub use_delta: bool,
    pub set_cd_dir: bool,
    pub least_gen: u64,
}

impl<'a> EditedList<'a> {
    pub fn new(edit: &'a PartListEdit<'a>, entry: &SiftPartitionEntry) -> Self {
        let mut entry = *entry;
        entry.reset_no_parts();
        Self { edit, entry, dropped: Vec::new(), applied: Vec::new(), least_gen: None }
    }

    fn count(&mut self, parts: &[SiftPartDesc]) {
        fold_add(&mut self.entry, parts);
        self.least_gen = parts.iter().map(|p| p.part_gen).chain(self.least_gen).min();
    }

    /// Takes the next part of the old list.
    pub fn take(&mut self, part: &SiftPartDesc) -> Result<(), SiftError> {
        let applied = &mut self.applied;
        let Some(now) = self.edit.next_version(part, |at, update| applied.push((at, update)))? else {
            self.dropped.extend(self.edit.drops.of(part.part_gen).map(|at| (at, *part)));
            return Ok(());
        };
        if self.edit.adds.of(part.part_gen).next().is_some() {
            return Err(self.edit.already_a_part(part.part_gen));
        }
        self.count(&[now]);
        Ok(())
    }

    /// Adds the new parts and decides whether the edit fits a delta page or the list is written anew.
    /// `anchor` and `depth` are those of the old list, `new_anchor` is set when the edit changes the chain.
    pub fn finish(
        mut self,
        may_use_delta: bool,
        new_anchor: Option<SiftColDeltaAnchor>,
        mut anchor: SiftColDeltaAnchor,
        depth: u16,
    ) -> Result<EditedPartsOutcome, SiftError> {
        let edit = self.edit;
        let dropped = in_order(core::mem::take(&mut self.dropped), edit.drop_gens.len())
            .map_err(|at| edit.no_part_to_drop(edit.drop_gens[at]))?;
        let applied_updates = in_order(core::mem::take(&mut self.applied), edit.update_parts.len()).map_err(|at| {
            SiftError::invalid(format!(
                "partition {} has no part of generation {} to update",
                edit.part_id, edit.update_parts[at].part_gen
            ))
        })?;
        self.count(edit.add_parts);
        let mut entry = self.entry;
        let tail_backed = entry.is_tail_backed();
        let mut set_cd_dir = false;
        if let Some(new_anchor) = new_anchor.filter(|_| !tail_backed) {
            if !new_anchor.is_sane() {
                return Err(SiftError::invalid(format!(
                    "the column delta anchor of partition {} is not valid",
                    entry.part_id
                )));
            }
            set_cd_dir = (new_anchor.flags & SIFT_CDLA_INDEXED_DIR) != 0;
            anchor = new_anchor;
        }
        let has_anchor = !tail_backed && anchor.has_chain();
        if has_anchor && entry.nparts == 0 {
            return Err(SiftError::prereq(
                format!("partition {} would keep a column delta chain and have no part", entry.part_id),
                "The edit that drops the last part of a partition clears its chain.",
            ));
        }
        if !tail_backed {
            entry.flags &= !SIFT_PARTENTRY_HAS_COL_DELTA;
            if has_anchor {
                entry.flags |= SIFT_PARTENTRY_HAS_COL_DELTA;
            }
        }
        let use_delta = may_use_delta
            && entry.nparts as usize > SIFT_PARTLIST_CAP
            && entry.manifest_blk != INVALID_BLK
            && usize::from(depth + 1) < SIFT_PARTLIST_DELTA_MAX_DEPTH
            && delta_fits(edit.drop_gens.len(), edit.add_parts.len(), edit.update_parts.len(), has_anchor);
        let remote = |p: &&SiftPartDesc| (p.ext_flags & SIFT_PART_EXT_REMOTE) != 0;
        Ok(EditedPartsOutcome {
            entry,
            expire_gens: dropped.iter().filter(remote).map(|p| p.part_gen).collect(),
            dropped,
            applied_updates,
            anchor,
            has_anchor,
            use_delta,
            set_cd_dir,
            least_gen: self.least_gen.unwrap_or(0),
        })
    }
}

/// Applies the Format 2.1 O(1) fast-add fold onto `entry` (`write_edited_parts` fast path).
pub fn apply_fast_add_fold(entry: &mut SiftPartitionEntry, add_parts: &[SiftPartDesc], has_anchor: bool) {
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

/// Builds a `SiftXlPartTailSet` WAL record from the current `PartTail` page buffer and
/// selective field updates (`update_in_place` in `tail.c`).
pub fn build_in_place_tail_xlog_rec(
    page: &[u8; BLCKSZ],
    blk: u32,
    part_id: u32,
    set_l0: bool,
    l0_head: u32,
    l0_pages: u32,
    l0_rows: u64,
    set_pd: bool,
    pd_head: u32,
    pd_pages: u32,
    pd_recs: u64,
    set_cd: bool,
    cd: Option<SiftColDeltaAnchor>,
    set_l0_bounds: bool,
    l0_bounds: Option<SiftL0Bounds>,
) -> Result<CXlPartTailSet, SiftError> {
    let cur: PartTailView = crate::part_tail::decode_part_tail_page(page, BlockNo::new(blk), part_id)?;
    let eff_l0 = if set_l0 { l0_head } else { cur.l0_head.as_u32() };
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
        pd_head: if set_pd { pd_head } else { cur.pd_head.as_u32() },
        pd_pages: if set_pd { pd_pages } else { cur.pd_pages },
        pd_recs: if set_pd { pd_recs } else { cur.pd_recs },
        col_delta: if set_cd { cd.unwrap_or_else(SiftColDeltaAnchor::none) } else { cur.col_delta },
        l0_bounds: eff_bounds,
    })
}

/// Checks whether two partition-directory snapshots have identical partition identity,
/// manifest generation, and tail pointers (`snapshot_entries_match` in `tail.c`).
pub fn snapshot_entries_match_slice(plan: &[SiftPartitionEntry], cur: &[SiftPartitionEntry]) -> bool {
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
    if snap_manifest_ver != 0 || in_recovery || part_gen == u64::MAX || part_gen == 0 || now.part_id != orig.part_id {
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

/// Evaluates whether a manifest `Change` affects only one partition entry and its retired
/// blocks so it may take the commit combiner fast path (`entry_only` in `combine.c`).
#[inline]
pub const fn combine_is_entry_only(
    has_owners: bool,
    set_scopes: bool,
    set_tier: bool,
    set_cd_dir: bool,
    set_part_tail: bool,
    set_ptal_v2: bool,
    d_partitions: i32,
    nstruct_release: i32,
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
