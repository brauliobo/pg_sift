//! Pure manifest edit validation, part-list drop/update application, and
//! partition split/merge transformations (`src/core/f2/manifest/{part_edit.c,split.c}`).

use core::cmp::Ordering;
use std::collections::HashMap;

use sift_host::{BlockNo, SiftError};

use crate::bounds::{BoundBytes, bound_cmp, bound_inf};
use crate::wire::{
    SIFT_PART_DESC_EXACT_MASK, SIFT_PART_DESC_MEMBER_BLOOM, SIFT_PART_EXT_REMOTE,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTITION_MERGE_BYTES, SiftPartDesc, SiftPartitionEntry,
};

/// Validates that `part` has a valid header/remote flag, non-zero gen, ordered key
/// bounds, and lies strictly inside partition `entry` (`sift_mf_check_added`).
pub fn check_part_in_partition(
    entry: &SiftPartitionEntry,
    part: &SiftPartDesc,
) -> Result<(), SiftError> {
    let valid_hdr =
        BlockNo::new(part.header_blk).is_valid() || (part.ext_flags & SIFT_PART_EXT_REMOTE) != 0;
    let ordered = bound_cmp(&part.key_lo, &part.key_hi) != Ordering::Greater;
    let in_lo = bound_cmp(&part.key_lo, &entry.key_lo) != Ordering::Less;
    let in_hi =
        bound_inf(&entry.key_hi) || bound_cmp(&part.key_hi, &entry.key_hi) == Ordering::Less;
    if !(valid_hdr && part.part_gen != 0 && ordered && in_lo && in_hi) {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "part {} does not lie inside partition {}",
                part.part_gen, entry.part_id
            ),
        });
    }
    Ok(())
}

/// Verifies CAS expectation before replacing `now` with an update (`part_edit.c:check_expected`).
pub fn check_expected_part(now: &SiftPartDesc, expect: &SiftPartDesc) -> Result<(), SiftError> {
    if now.header_blk != expect.header_blk
        || now.dv_blk != expect.dv_blk
        || now.dv_gen != expect.dv_gen
        || now.col_delta_blk != expect.col_delta_blk
    {
        return Err(SiftError::Invariant {
            msg: format!(
                "the update of part {} was prepared from a descriptor that is not the manifest's (header {}, expected {}; deletion vector {}, expected {})",
                now.part_gen, now.header_blk, expect.header_blk, now.dv_blk, expect.dv_blk
            ),
        });
    }
    Ok(())
}

/// Preserves sticky `SIFT_PART_DESC_EXACT_MASK` and `SIFT_PART_DESC_MEMBER_BLOOM`
/// summary metadata when an update descriptor does not explicitly recompute them.
pub fn merge_preserved_part_flags(prev: &SiftPartDesc, mut upd: SiftPartDesc) -> SiftPartDesc {
    if (upd.section_flags & SIFT_PART_DESC_EXACT_MASK) == 0
        && (prev.section_flags & SIFT_PART_DESC_EXACT_MASK) != 0
    {
        upd.section_flags |= SIFT_PART_DESC_EXACT_MASK;
        upd.variant_exact_mask = prev.variant_exact_mask;
    }
    if (upd.section_flags & SIFT_PART_DESC_MEMBER_BLOOM) == 0
        && (prev.section_flags & SIFT_PART_DESC_MEMBER_BLOOM) != 0
    {
        upd.section_flags |= SIFT_PART_DESC_MEMBER_BLOOM;
        upd.member_min = prev.member_min;
        upd.member_max = prev.member_max;
        upd.member_bloom = prev.member_bloom;
    }
    upd
}

/// Outcome of dropping `drop_gens` from a partition's part slice (`sift_mf_drop_parts`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DropPartsOutcome {
    pub kept: Vec<SiftPartDesc>,
    pub dropped: Vec<SiftPartDesc>,
    pub expired_remote: Vec<u64>,
}

/// Drops `drop_gens` from `parts`, preserving relative order of surviving parts
/// and collecting dropped descriptors + remote generations to expire (`sift_mf_drop_parts`).
pub fn drop_parts_from_slice(
    parts: &[SiftPartDesc],
    drop_gens: &[u64],
    part_id: u64,
) -> Result<DropPartsOutcome, SiftError> {
    if drop_gens.is_empty() {
        return Ok(DropPartsOutcome {
            kept: parts.to_vec(),
            dropped: Vec::new(),
            expired_remote: Vec::new(),
        });
    }
    let mut gen_idx: HashMap<u64, usize> = HashMap::with_capacity(parts.len());
    for (i, p) in parts.iter().enumerate() {
        gen_idx.insert(p.part_gen, i);
    }
    let mut gone = vec![false; parts.len()];
    let mut dropped = Vec::with_capacity(drop_gens.len());
    let mut expired_remote = Vec::new();
    for &g in drop_gens {
        let Some(&at) = gen_idx.get(&g) else {
            return Err(SiftError::InvalidParam {
                msg: format!("partition {part_id} has no part of generation {g}"),
            });
        };
        if gone[at] {
            return Err(SiftError::InvalidParam {
                msg: format!("partition {part_id} has no part of generation {g}"),
            });
        }
        gone[at] = true;
        dropped.push(parts[at]);
        if (parts[at].ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
            expired_remote.push(g);
        }
    }
    let mut kept = Vec::with_capacity(parts.len().saturating_sub(drop_gens.len()));
    for (i, &p) in parts.iter().enumerate() {
        if !gone[i] {
            kept.push(p);
        }
    }
    Ok(DropPartsOutcome {
        kept,
        dropped,
        expired_remote,
    })
}

/// One applied part update (`prev -> updated`) returned for packed-owner bookkeeping.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AppliedPartUpdate {
    pub prev: SiftPartDesc,
    pub updated: SiftPartDesc,
}

/// Applies `updates` (with optional CAS `expects`) in-place onto `parts`
/// (`sift_mf_apply_updates` in `part_edit.c`).
pub fn apply_part_updates_in_place(
    ent: &SiftPartitionEntry,
    parts: &mut [SiftPartDesc],
    updates: &[SiftPartDesc],
    expects: Option<&[SiftPartDesc]>,
) -> Result<Vec<AppliedPartUpdate>, SiftError> {
    if updates.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(exp) = expects
        && exp.len() != updates.len()
    {
        return Err(SiftError::InvalidParam {
            msg: "expect_parts length must match update_parts length".to_owned(),
        });
    }
    let mut gen_idx: HashMap<u64, usize> = HashMap::with_capacity(parts.len());
    for (i, p) in parts.iter().enumerate() {
        gen_idx.insert(p.part_gen, i);
    }
    let mut applied = Vec::with_capacity(updates.len());
    for (i, upd_in) in updates.iter().enumerate() {
        let Some(&at) = gen_idx.get(&upd_in.part_gen) else {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "partition {} has no part of generation {} to update",
                    ent.part_id, upd_in.part_gen
                ),
            });
        };
        check_part_in_partition(ent, upd_in)?;
        if let Some(exp) = expects {
            check_expected_part(&parts[at], &exp[i])?;
        }
        let prev = parts[at];
        let upd = merge_preserved_part_flags(&prev, *upd_in);
        parts[at] = upd;
        applied.push(AppliedPartUpdate { prev, updated: upd });
    }
    Ok(applied)
}

/// Validates a partition split key against `ent` and its `parts`, mutates `ent`
/// into the left partition, and returns `(right_entry, retired_tail_blk)` (`split.c:build_split`).
pub fn split_partition_entry(
    ent: &mut SiftPartitionEntry,
    split_key: &BoundBytes,
    new_id: u64,
    parts: &[SiftPartDesc],
) -> Result<(SiftPartitionEntry, Option<BlockNo>), SiftError> {
    if bound_cmp(split_key, &ent.key_lo) != Ordering::Greater
        || (!bound_inf(&ent.key_hi) && bound_cmp(split_key, &ent.key_hi) != Ordering::Less)
    {
        return Err(SiftError::InvalidParam {
            msg: format!("the split key is not inside partition {}", ent.part_id),
        });
    }
    for p in parts {
        if bound_cmp(&p.key_hi, split_key) != Ordering::Less {
            return Err(SiftError::prereq(
                format!(
                    "part {} of partition {} reaches the split key",
                    p.part_gen, ent.part_id
                ),
                "Compact the partition so that no part spans the split key.",
            ));
        }
    }
    let mut retired_tail = None;
    if ent.is_tail_backed() {
        let tblk = ent.disk_tail_blk();
        if tblk.is_valid() {
            retired_tail = Some(tblk);
            ent.encode_tail(BlockNo::INVALID);
            ent.flags &= !SIFT_PARTENTRY_HAS_COL_DELTA;
            ent.refresh_hot_active();
        }
    }
    let mut neu = *ent;
    neu.part_id = new_id;
    neu.key_lo = *split_key;
    neu.manifest_blk = BlockNo::INVALID.as_u32();
    neu.l0_slab_blk = BlockNo::INVALID.as_u32();
    neu.pend_del_blk = BlockNo::INVALID.as_u32();
    neu.flags &= !SIFT_PARTENTRY_HAS_COL_DELTA;
    if ent.is_tail_backed() {
        neu.encode_tail(BlockNo::INVALID);
    }
    neu.manifest_gen = 0;
    neu.reset_no_parts();
    ent.key_hi = *split_key;
    Ok((neu, retired_tail))
}

/// Validates and widens `keep`'s key bounds to absorb neighbour `drop_ent` (`split.c:build_merge`).
pub fn merge_partition_bounds(
    keep: &mut SiftPartitionEntry,
    drop_ent: &SiftPartitionEntry,
    drop_is_right: bool,
) -> Result<(), SiftError> {
    if drop_ent.nparts != 0
        && keep.total_bytes.saturating_add(drop_ent.total_bytes) >= SIFT_PARTITION_MERGE_BYTES
    {
        return Err(SiftError::prereq(
            format!(
                "partitions {} and {} hold {} bytes together, past the {} a merge may join",
                keep.part_id,
                drop_ent.part_id,
                keep.total_bytes.saturating_add(drop_ent.total_bytes),
                SIFT_PARTITION_MERGE_BYTES
            ),
            "Merge neighbours that together hold less than the limit.",
        ));
    }
    if drop_is_right && keep.key_hi == drop_ent.key_lo {
        keep.key_hi = drop_ent.key_hi;
        Ok(())
    } else if !drop_is_right && drop_ent.key_hi == keep.key_lo {
        keep.key_lo = drop_ent.key_lo;
        Ok(())
    } else {
        Err(SiftError::InvalidParam {
            msg: format!(
                "partitions {} and {} are not neighbours",
                keep.part_id, drop_ent.part_id
            ),
        })
    }
}
