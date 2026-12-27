//! Unified Format 2 reachable-block walker (`BlockWalk`) visiting every
//! block owned by Block 0, FSM, `PartDir`, `PartList`, `PartTail`, Parts,
//! `ScopeDir`, `TierDir`, `PackOwners`, `ColDelta`/`ColDeltaDir`, and `KeyJournal`.
//!
//! Mirrors `src/core/f2/block_walk.{h,c}`.

/// Sorts and deduplicates block numbers in-place, returning the unique count (`block_walk.c:flush_packed`).
pub fn dedup_sorted_blocks(blks: &mut [u32]) -> usize {
    blks.sort_unstable();
    let mut uniq: Vec<u32> = blks.to_vec();
    uniq.dedup();
    blks[..uniq.len()].copy_from_slice(&uniq);
    uniq.len()
}

/// Marks bits in `pool_seen` for any blocks in `[start, start + nblocks)` that
/// overlap `[pool_lo, pool_lo + pool_span)` (`block_walk.c:emit_one`).
#[inline]
pub fn mark_pool_seen(pool_lo: u32, pool_span: u32, start: u32, nblocks: u32, pool_seen: &mut u32) {
    let lo = u64::from(start).max(u64::from(pool_lo));
    let hi = (u64::from(start) + u64::from(nblocks)).min(u64::from(pool_lo) + u64::from(pool_span));
    for b in lo..hi {
        *pool_seen |= 1u32 << (b - u64::from(pool_lo));
    }
}

/// Computes lost metadata pool blocks below `high_water` (`block_walk.c:emit_lost_pool`).
pub fn lost_pool_blocks(
    pool_lo: u32,
    pool_mask: u32,
    pool_seen: u32,
    pool_span: u32,
    high_water: u32,
) -> Vec<u32> {
    let mut out = Vec::new();
    let missing = pool_mask & !pool_seen;
    if missing == 0 {
        return out;
    }
    for i in 0..pool_span {
        if (missing & (1u32 << i)) != 0 {
            let b = u64::from(pool_lo) + u64::from(i);
            if b < u64::from(high_water) {
                out.push(b as u32);
            }
        }
    }
    out
}

/// C `enum SiftF2BlockKind` human-readable label (`block_walk.c:BLOCK_LABELS`).
pub const fn c_block_kind_label(kind: u32) -> &'static str {
    match kind {
        0 => "metapage",
        1 => "directory page",
        2 | 17 => "list page",
        3 => "partition tail page",
        4 => "part",
        5 => "packed part page",
        6 => "deletion vector",
        7 => "micro-slab page",
        8 => "pending delete page",
        9 => "column delta page",
        10 | 11 => "scope",
        12 | 13 => "projection",
        14 => "key journal page",
        15 => "wide value",
        16 => "tier directory",
        18 => "free slab",
        19 => "free block",
        20 => "metadata page of a lost pool",
        21 => "retired structural page",
        _ => "unknown",
    }
}

/// C `enum SiftF2BlockKind` extent name (`block_walk.c:EXTENT_NAMES`).
pub const fn c_block_kind_extent_name(kind: u32) -> &'static str {
    match kind {
        0 => "meta",
        1 => "partdir",
        2 => "partlist",
        3 => "part_tail",
        4 => "part",
        5 => "packed",
        6 => "delvec",
        7 => "slab",
        8 => "pend_del",
        9 => "col_delta",
        10 => "scope_dir",
        11 => "scope",
        12 => "proj_dir",
        13 => "proj_part",
        14 => "journal",
        15 => "wide",
        16 => "tier_dir",
        17 => "fsm_list",
        18 => "free_slab",
        19 => "free_extent",
        20 => "meta_pool",
        21 => "struct_pending",
        _ => "unknown",
    }
}

/// Validates a `PartDir` page during `block_walk` (`block_walk.c:walk_dir_page`).
/// Returns `Ok(())` or the exact C walk-failure diagnostic string.
pub fn validate_walk_dir_page(
    page: &[u8; sift_f2_wire::page::BLCKSZ],
    level: u32,
) -> Result<usize, &'static str> {
    use crate::wire::{
        SIFT_PARTDIR_HDR_SIZE, SIFT_PARTDIR_INT_CAP, SIFT_PARTDIR_KEY_SIZE, SIFT_PARTDIR_LEAF_CAP,
        SIFT_PARTENTRY_SIZE, SiftPartDirPageData,
    };
    let Ok(reader) = sift_f2_wire::page::PageReader::open(page) else {
        return Err("a page of the directory of the partitions names more entries than it holds");
    };
    let payload = reader.payload();
    let Ok(hdr) = SiftPartDirPageData::decode(payload) else {
        return Err("a page of the directory of the partitions names more entries than it holds");
    };
    if u32::from(hdr.level) != level || hdr.nentries == 0 {
        return Err("a page of the directory of the partitions is not the level it was named as");
    }
    let (cap, esz) = if level == 0 {
        (SIFT_PARTDIR_LEAF_CAP, SIFT_PARTENTRY_SIZE)
    } else {
        (SIFT_PARTDIR_INT_CAP, SIFT_PARTDIR_KEY_SIZE)
    };
    if usize::from(hdr.nentries) > cap
        || payload.len() < SIFT_PARTDIR_HDR_SIZE + usize::from(hdr.nentries) * esz
    {
        return Err("a page of the directory of the partitions names more entries than it holds");
    }
    Ok(usize::from(hdr.nentries))
}
