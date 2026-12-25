//! Partition split, empty pre-split, neighbour merge, and high-block rehoming
//! on [`ManifestEngine`].

use core::cmp::Ordering;

use sift_f2_fsm::{BlockLifecycleHooks, FsmHorizons};
use sift_host::{BlockNo, Host, SiftError};

use crate::bounds::{BoundBytes, ZERO_BOUND, bound_cmp, bound_inf};
use crate::meta::MetaPage;
use crate::part_tail::relocate_part_tail;
use crate::partdir::{build_partdir_tree, collect_all_partdir_blocks};
use crate::partlist::{fold_entry, read_partlist, write_partlist_checkpoint};
use crate::wire::{SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTITION_MERGE_BYTES, SiftPartitionEntry};

use super::{CommitResult, ManifestEngine};

impl<H: Host, L: BlockLifecycleHooks + Copy> ManifestEngine<'_, H, L> {
    fn read_partdir_snapshot(
        &self,
    ) -> Result<(MetaPage, Vec<BlockNo>, Vec<SiftPartitionEntry>), SiftError> {
        let meta = MetaPage::read(self.host, self.rel, None, true)?;
        let (old_dir_blocks, entries) = collect_all_partdir_blocks(
            self.host,
            self.rel,
            BlockNo::new(meta.data.partdir_root_blk),
            meta.data.partdir_level,
        )?;
        Ok((meta, old_dir_blocks, entries))
    }

    fn commit_partdir_rebuild(
        &self,
        new_version: u64,
        entries: Vec<SiftPartitionEntry>,
        old_dir_blocks: Vec<BlockNo>,
        mut retired: Vec<BlockNo>,
        horizons: &FsmHorizons,
    ) -> Result<CommitResult, SiftError> {
        let dir_write = build_partdir_tree(
            self.host,
            self.rel,
            &self.fsm,
            &self.lifecycle,
            horizons,
            &entries,
            new_version,
            self.dir_caps,
            old_dir_blocks,
        )?;
        retired.extend(dir_write.retired_blocks);
        let proof = self.publish_dir_swap(
            new_version,
            dir_write.root_blk,
            dir_write.root_level,
            entries,
        )?;
        self.retire_after_publish(&retired, &[], 0, horizons)?;
        Ok(CommitResult {
            manifest_version: new_version,
            scope_applied: true,
            retired_struct_blocks: retired,
            proof,
        })
    }

    /// Splits partition `(part_id, key_lo)` at `split_key`, creating a new empty
    /// partition `[split_key, key_hi)` (`sift_manifest_split`).
    pub fn split_partition(
        &self,
        part_id: u64,
        key_lo: &BoundBytes,
        split_key: &BoundBytes,
        horizons: &FsmHorizons,
    ) -> Result<(u64, CommitResult), SiftError> {
        let new_id = self.new_part_ids(1)?;
        let (meta_before, old_dir_blocks, mut entries) = self.read_partdir_snapshot()?;
        let new_version = meta_before.data.manifest_version + 1;
        let idx = entries
            .iter()
            .position(|e| e.part_id == part_id && &e.key_lo == key_lo)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: format!("partition {part_id} not found for split"),
            })?;
        let ent = entries[idx];
        if bound_cmp(split_key, &ent.key_lo) != Ordering::Greater
            || (!bound_inf(&ent.key_hi) && bound_cmp(split_key, &ent.key_hi) != Ordering::Less)
        {
            return Err(SiftError::InvalidParam {
                msg: format!("split key is not strictly inside partition {part_id}"),
            });
        }
        if self.entry_unsettled(&ent)? {
            return Err(SiftError::prereq(
                format!(
                    "partition {part_id} still holds a slab, pending deletes or a column delta chain"
                ),
                "Flush its slab, fold its deletes and its column deltas first: only partitions made of parts split.",
            ));
        }
        let pl = read_partlist(
            self.host,
            self.rel,
            &ent,
            meta_before.data.high_water.max(64) as usize,
        )?;
        for p in &pl.parts {
            if bound_cmp(&p.key_hi, split_key) != Ordering::Less {
                return Err(SiftError::prereq(
                    format!(
                        "part {} of partition {part_id} reaches the split key",
                        p.part_gen
                    ),
                    "Compact the partition so that no part spans the split key.",
                ));
            }
        }

        let mut retired = Vec::new();
        let mut left = ent;
        if left.is_tail_backed() {
            let tblk = left.disk_tail_blk();
            if tblk.is_valid() {
                retired.push(tblk);
                left.encode_tail(BlockNo::INVALID);
                left.flags &= !SIFT_PARTENTRY_HAS_COL_DELTA;
                left.refresh_hot_active();
            }
        }
        let right =
            SiftPartitionEntry::empty(new_id, *split_key, left.key_hi, left.is_tail_backed());
        left.key_hi = *split_key;
        entries[idx] = left;
        entries.insert(idx + 1, right);

        let commit =
            self.commit_partdir_rebuild(new_version, entries, old_dir_blocks, retired, horizons)?;
        Ok((new_id, commit))
    }

    /// Pre-splits a newly initialized manifest into `keys.len() + 1` empty partitions
    /// (`sift_manifest_split_empty`).
    pub fn split_empty(
        &self,
        keys: &[BoundBytes],
        horizons: &FsmHorizons,
    ) -> Result<(u64, CommitResult), SiftError> {
        if keys.is_empty() {
            return Err(SiftError::InvalidParam {
                msg: "split_empty requires at least one split key".to_owned(),
            });
        }
        let first_id = self.new_part_ids(keys.len() as u32)?;
        let (meta_before, old_dir_blocks, old_entries) = self.read_partdir_snapshot()?;
        let new_version = meta_before.data.manifest_version + 1;
        if old_entries.len() != 1 || old_entries[0].part_id != 1 || old_entries[0].nparts != 0 {
            return Err(SiftError::prereq(
                "split_empty requires a newly initialized single-partition manifest",
                "Use split_partition on populated manifests.",
            ));
        }
        let tail_backed = old_entries[0].is_tail_backed();
        let mut entries = Vec::with_capacity(keys.len() + 1);
        let mut prev_lo = ZERO_BOUND;
        for (i, &k) in keys.iter().enumerate() {
            if bound_cmp(&k, &prev_lo) != Ordering::Greater {
                return Err(SiftError::InvalidParam {
                    msg: "split_empty keys must be strictly ascending and non-zero".to_owned(),
                });
            }
            let pid = if i == 0 { 1 } else { first_id + (i as u64) - 1 };
            entries.push(SiftPartitionEntry::empty(pid, prev_lo, k, tail_backed));
            prev_lo = k;
        }
        entries.push(SiftPartitionEntry::empty(
            first_id + (keys.len() as u64) - 1,
            prev_lo,
            ZERO_BOUND,
            tail_backed,
        ));

        let commit = self.commit_partdir_rebuild(
            new_version,
            entries,
            old_dir_blocks,
            Vec::new(),
            horizons,
        )?;
        Ok((first_id, commit))
    }

    /// Merges two neighbouring settled partitions (`sift_manifest_merge`).
    pub fn merge_partitions(
        &self,
        keep_id: u64,
        drop_id: u64,
        horizons: &FsmHorizons,
    ) -> Result<CommitResult, SiftError> {
        let (meta_before, old_dir_blocks, mut entries) = self.read_partdir_snapshot()?;
        let new_version = meta_before.data.manifest_version + 1;
        let ki = entries
            .iter()
            .position(|e| e.part_id == keep_id)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: format!("keep partition {keep_id} not found"),
            })?;
        let di = entries
            .iter()
            .position(|e| e.part_id == drop_id)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: format!("drop partition {drop_id} not found"),
            })?;
        if ki.abs_diff(di) != 1 {
            return Err(SiftError::InvalidParam {
                msg: format!("partitions {keep_id} and {drop_id} are not neighbours"),
            });
        }
        if self.entry_unsettled(&entries[ki])? || self.entry_unsettled(&entries[di])? {
            return Err(SiftError::prereq(
                format!("partitions {keep_id} and {drop_id} still hold unsettled tails"),
                "Flush slabs and fold deletes/deltas before merging.",
            ));
        }
        if entries[di].nparts != 0
            && entries[ki]
                .total_bytes
                .saturating_add(entries[di].total_bytes)
                >= SIFT_PARTITION_MERGE_BYTES
        {
            return Err(SiftError::prereq(
                "combined partition bytes exceed SIFT_PARTITION_MERGE_BYTES",
                "Merge neighbours that together hold less than 48 MiB.",
            ));
        }

        let mut retired = Vec::new();
        for idx in [ki, di] {
            if entries[idx].is_tail_backed() {
                let tblk = entries[idx].disk_tail_blk();
                if tblk.is_valid() {
                    retired.push(tblk);
                    entries[idx].encode_tail(BlockNo::INVALID);
                    entries[idx].flags &= !SIFT_PARTENTRY_HAS_COL_DELTA;
                }
            }
        }

        let mut keep = entries[ki];
        let drop_ent = entries[di];
        if drop_ent.nparts != 0 {
            let (first, second) = if ki < di {
                (&keep, &drop_ent)
            } else {
                (&drop_ent, &keep)
            };
            let pl1 = read_partlist(
                self.host,
                self.rel,
                first,
                meta_before.data.high_water.max(64) as usize,
            )?;
            let pl2 = read_partlist(
                self.host,
                self.rel,
                second,
                meta_before.data.high_water.max(64) as usize,
            )?;
            retired.extend(pl1.blocks);
            retired.extend(pl2.blocks);
            let mut combined = pl1.parts;
            combined.extend(pl2.parts);
            let new_gen = self.new_gen(1)?;
            let (head_blk, _) = write_partlist_checkpoint(
                self.host,
                self.rel,
                &self.fsm,
                &self.lifecycle,
                horizons,
                keep.part_id,
                new_gen,
                &combined,
                None,
            )?;
            fold_entry(&mut keep, &combined);
            keep.manifest_blk = head_blk.as_u32();
            keep.manifest_gen = if head_blk.is_valid() { new_gen } else { 0 };
        }
        if di == ki + 1 {
            keep.key_hi = drop_ent.key_hi;
        } else {
            keep.key_lo = drop_ent.key_lo;
        }
        entries[ki] = keep;
        entries.remove(di);

        self.commit_partdir_rebuild(new_version, entries, old_dir_blocks, retired, horizons)
    }

    /// Rehomes `PartDir`, `PartList`, and `PartTail` pages at or above `cutoff_blk`
    /// down into lower metadata slabs via CoW + structural retirement (`tail_rehome.c`).
    pub fn rehome_manifest_above(
        &self,
        cutoff_blk: BlockNo,
        horizons: &FsmHorizons,
    ) -> Result<Option<CommitResult>, SiftError> {
        let (meta_before, old_dir_blocks, mut entries) = self.read_partdir_snapshot()?;
        let dir_high = old_dir_blocks
            .iter()
            .any(|b| b.as_u32() >= cutoff_blk.as_u32());
        let mut any_moved = dir_high;
        let mut retired = Vec::new();

        for ent in &mut entries {
            // Rehome high PartList chain.
            if BlockNo::new(ent.manifest_blk).is_valid() {
                let pl = read_partlist(
                    self.host,
                    self.rel,
                    ent,
                    meta_before.data.high_water.max(64) as usize,
                )?;
                if pl.blocks.iter().any(|b| b.as_u32() >= cutoff_blk.as_u32()) {
                    let pl_gen = self.new_gen(1)?;
                    let anchor_opt = if !ent.is_tail_backed() && pl.anchor.has_chain() {
                        Some(&pl.anchor)
                    } else {
                        None
                    };
                    let (new_head, _) = write_partlist_checkpoint(
                        self.host,
                        self.rel,
                        &self.fsm,
                        &self.lifecycle,
                        horizons,
                        ent.part_id,
                        pl_gen,
                        &pl.parts,
                        anchor_opt,
                    )?;
                    retired.extend(pl.blocks);
                    ent.manifest_blk = new_head.as_u32();
                    ent.manifest_gen = pl_gen;
                    any_moved = true;
                }
            }
            // Rehome high PartTail page.
            if ent.is_tail_backed() {
                let tblk = ent.disk_tail_blk();
                if tblk.is_valid() && tblk.as_u32() >= cutoff_blk.as_u32() {
                    let tgen = self.new_gen(1)?;
                    let new_tblk = relocate_part_tail(
                        self.host,
                        self.rel,
                        &self.fsm,
                        &self.lifecycle,
                        horizons,
                        tblk,
                        ent.part_id as u32,
                        tgen,
                    )?;
                    retired.push(tblk);
                    ent.encode_tail(new_tblk);
                    any_moved = true;
                }
            }
        }

        if !any_moved {
            return Ok(None);
        }

        let new_version = meta_before.data.manifest_version + 1;
        Ok(Some(self.commit_partdir_rebuild(
            new_version,
            entries,
            old_dir_blocks,
            retired,
            horizons,
        )?))
    }
}
