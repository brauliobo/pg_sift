//! Streaming `PartList` reader, bounded delta-chain materializer, `SiftSourceCursor`
//! state machine, and `PartDir` reader/writer planners (`#![forbid(unsafe_code)]`),
//! replacing C state machines in `src/core/f2/manifest/{log,partlist,tree_io,manifest,part_edit}.c`.

use core::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use sift_f2_wire::caps::{
    SIFT_COMPAT_COL_DELTA_DIR, SIFT_COMPAT_PACK_OWNERS, SIFT_COMPAT_PART_L1_COUNT,
    SIFT_COMPAT_PART_TAIL, SIFT_F2_FMT_2_3, SIFT_F21_LOG_MANIFEST, SIFT_F23_CDDIR_V2,
    SIFT_F23_PTAL_V2, SIFT_META_FLAG_L0_COUNT,
};
use sift_f2_wire::page::{BLCKSZ, PageReader, SiftPageType};
use sift_host::{BlockNo, SiftError};

use crate::bounds::{BoundBytes, bound_cmp, bound_inf, bound_overlaps};
use crate::partdir::{
    dir_pack_count_from_page, format_partdir_interior, format_partdir_leaf, int_search,
    leaf_search, validate_partdir_page_buf,
};
use crate::partlist::{
    decode_checkpoint_parts_from_page, decode_delta_hdr, decode_partlist_anchor,
};
use crate::wire::{
    SIFT_PACK_COUNT_BASE, SIFT_PACKED_MIN_BATCH, SIFT_PARTDESC_SIZE, SIFT_PARTDIR_HDR_SIZE,
    SIFT_PARTDIR_INT_CAP, SIFT_PARTDIR_KEY_SIZE, SIFT_PARTDIR_LEAF_CAP, SIFT_PARTDIR_MAGIC,
    SIFT_PARTENTRY_L1_SUMMARY, SIFT_PARTENTRY_SIZE, SIFT_PARTLIST_CAP,
    SIFT_PARTLIST_DELTA_HDR_SIZE, SIFT_PARTLIST_DELTA_MAX_DEPTH, SIFT_PARTLIST_FLAG_DELTA,
    SIFT_PARTLIST_FLAG_GRANULES, SIFT_PARTLIST_HDR_SIZE, SIFT_PARTLIST_MAGIC, SiftColDeltaAnchor,
    SiftColMetaPageData, SiftPartDesc, SiftPartDirKey, SiftPartDirPageData, SiftPartListDeltaHdr,
    SiftPartListPageData, SiftPartitionEntry,
};

/// Callback signature matching `sift_mf_read_image` (including standby recycled detection).
pub type PageReadFn<'a> = &'a mut dyn FnMut(
    BlockNo,
    SiftPageType,
    u32,
    u64,
    u32,
    &mut [u8; BLCKSZ],
) -> Result<(), SiftError>;

/// Result of reading a partition's `PartList` (checkpoint + optional delta chain).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BoundedPartListRead {
    pub exhausted: bool,
    pub parts: Vec<SiftPartDesc>,
    pub anchor: SiftColDeltaAnchor,
    pub blocks: Vec<BlockNo>,
    pub delta_depth: u16,
    pub pages_read: usize,
    pub descriptors_read: u64,
}

type DeltaSections = (Vec<u64>, Vec<SiftPartDesc>, Vec<SiftPartDesc>);

fn decode_delta_sections(
    payload: &[u8],
    dh: &SiftPartListDeltaHdr,
) -> Result<DeltaSections, SiftError> {
    let mut off = SIFT_PARTLIST_HDR_SIZE + SIFT_PARTLIST_DELTA_HDR_SIZE;
    let mut drops = Vec::with_capacity(usize::from(dh.ndrop));
    for _ in 0..dh.ndrop {
        drops.push(crate::le::u64_at(payload, off));
        off += 8;
    }
    let mut adds = Vec::with_capacity(usize::from(dh.nadd));
    for _ in 0..dh.nadd {
        adds.push(SiftPartDesc::decode(
            &payload[off..off + SIFT_PARTDESC_SIZE],
        )?);
        off += SIFT_PARTDESC_SIZE;
    }
    let mut updates = Vec::with_capacity(usize::from(dh.nupdate));
    for _ in 0..dh.nupdate {
        updates.push(SiftPartDesc::decode(
            &payload[off..off + SIFT_PARTDESC_SIZE],
        )?);
        off += SIFT_PARTDESC_SIZE;
    }
    Ok((drops, adds, updates))
}

/// Peeks the head `PLST` page of `entry` via `read_page` (`sift_mf_peek_head`).
pub fn peek_partlist_head_with(
    entry: &SiftPartitionEntry,
    read_page: PageReadFn<'_>,
) -> Result<(u16, SiftColDeltaAnchor, usize, u64), SiftError> {
    let head = BlockNo::new(entry.manifest_blk);
    if !head.is_valid() {
        return Ok((0, SiftColDeltaAnchor::none(), 0, 0));
    }
    let mut page = [0u8; BLCKSZ];
    read_page(
        head,
        SiftPageType::PartList,
        SIFT_PARTLIST_MAGIC,
        entry.manifest_gen,
        entry.part_id as u32,
        &mut page,
    )?;
    let reader = PageReader::open(&page)?;
    let payload = reader.payload();
    let hdr = SiftPartListPageData::decode(payload)?;
    if hdr.part_id != entry.part_id || hdr.manifest_gen != entry.manifest_gen {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {}: the head part list page of partition {} does not match the directory.",
                head.as_u32(),
                entry.part_id
            ),
            detail: String::new(),
        });
    }
    let anchor = decode_partlist_anchor(&hdr, payload)?;
    let depth = if (hdr.flags & SIFT_PARTLIST_FLAG_DELTA) != 0 {
        decode_delta_hdr(&hdr, payload)?.delta_depth
    } else {
        0
    };
    Ok((depth, anchor, 1, u64::from(hdr.nparts)))
}

#[allow(clippy::too_many_arguments)]
fn step_partlist_page(
    entry: &SiftPartitionEntry,
    blk: BlockNo,
    generation: u64,
    visited: &mut HashSet<BlockNo>,
    seen_pages: usize,
    limit: usize,
    page: &mut [u8; BLCKSZ],
    read_page: PageReadFn<'_>,
) -> Result<SiftPartListPageData, SiftError> {
    if !visited.insert(blk) || seen_pages >= limit {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The part list of partition {} loops at block {}.",
                entry.part_id,
                blk.as_u32()
            ),
            detail: String::new(),
        });
    }
    read_page(
        blk,
        SiftPageType::PartList,
        SIFT_PARTLIST_MAGIC,
        generation,
        entry.part_id as u32,
        page,
    )?;
    let payload = PageReader::open(page)?.payload();
    SiftPartListPageData::decode(payload)
}

/// Collects all `PLST` block numbers in `entry`'s chain (`partlist.c:retire_list`).
pub fn collect_partlist_blocks_with(
    entry: &SiftPartitionEntry,
    max_pages: usize,
    read_page: PageReadFn<'_>,
) -> Result<(Vec<BlockNo>, u64), SiftError> {
    let mut blocks = Vec::new();
    let mut visited = HashSet::new();
    let mut blk = BlockNo::new(entry.manifest_blk);
    let mut generation = entry.manifest_gen;
    let mut descriptors = 0u64;
    let mut page = [0u8; BLCKSZ];
    let limit = max_pages.max(SIFT_PARTLIST_DELTA_MAX_DEPTH + 16);
    while blk.is_valid() {
        let hdr = step_partlist_page(
            entry,
            blk,
            generation,
            &mut visited,
            blocks.len(),
            limit,
            &mut page,
            read_page,
        )?;
        let payload = PageReader::open(&page)?.payload();
        descriptors += u64::from(hdr.nparts);
        if (hdr.flags & SIFT_PARTLIST_FLAG_DELTA) != 0 {
            generation = decode_delta_hdr(&hdr, payload)?.prev_gen;
        }
        blocks.push(blk);
        blk = BlockNo::new(hdr.next_blk);
    }
    Ok((blocks, descriptors))
}

/// Reads and materializes a partition's `PartList` (checkpoint + optional delta chain)
/// with optional page budget (`sift_mf_read_parts` + `sift_mf_read_delta_chain`).
pub fn read_partlist_with(
    entry: &SiftPartitionEntry,
    rel_nblocks: u32,
    mut page_budget: Option<usize>,
    read_page: PageReadFn<'_>,
) -> Result<BoundedPartListRead, SiftError> {
    let mut out = BoundedPartListRead::default();
    if entry.nparts > i32::MAX as u32
        || (entry.nparts as usize > SIFT_PARTLIST_CAP * 64
            && (entry.nparts as usize) / SIFT_PARTLIST_CAP >= rel_nblocks as usize)
    {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The directory says partition {} has {} parts, more than its part list pages can hold.",
                entry.part_id, entry.nparts
            ),
            detail: String::new(),
        });
    }
    if let Some(budget) = page_budget
        && u64::from(entry.nparts) > (budget as u64).saturating_mul(SIFT_PARTLIST_CAP as u64)
    {
        out.exhausted = true;
        return Ok(out);
    }

    let mut blk = BlockNo::new(entry.manifest_blk);
    let mut expect_gen = entry.manifest_gen;
    let mut deltas: Vec<(Vec<u64>, Vec<SiftPartDesc>, Vec<SiftPartDesc>)> = Vec::new();
    let mut parts: Vec<SiftPartDesc> = Vec::with_capacity((entry.nparts as usize).min(4096));
    let mut visited = HashSet::new();
    let mut in_checkpoint = false;
    let mut page = [0u8; BLCKSZ];
    let limit = (rel_nblocks as usize).max(SIFT_PARTLIST_DELTA_MAX_DEPTH + 16);

    while blk.is_valid() {
        if let Some(rem) = page_budget.as_mut() {
            if *rem == 0 {
                out.exhausted = true;
                return Ok(out);
            }
            *rem -= 1;
        }
        let hdr = step_partlist_page(
            entry,
            blk,
            expect_gen,
            &mut visited,
            out.pages_read,
            limit,
            &mut page,
            read_page,
        )?;
        out.pages_read += 1;
        let payload = PageReader::open(&page)?.payload();
        out.descriptors_read += u64::from(hdr.nparts);
        if hdr.part_id != entry.part_id || hdr.manifest_gen != expect_gen {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Block {}: the part list of partition {} has mismatched header.",
                    blk.as_u32(),
                    entry.part_id
                ),
                detail: String::new(),
            });
        }
        if out.pages_read == 1 {
            out.anchor = decode_partlist_anchor(&hdr, payload)?;
        }
        let is_delta = (hdr.flags & SIFT_PARTLIST_FLAG_DELTA) != 0;
        if is_delta {
            if in_checkpoint || deltas.len() >= SIFT_PARTLIST_DELTA_MAX_DEPTH + 4 {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "The delta manifest chain of partition {} exceeds the maximum depth.",
                        entry.part_id
                    ),
                    detail: String::new(),
                });
            }
            let dh = decode_delta_hdr(&hdr, payload)?;
            if deltas.is_empty() {
                out.delta_depth = dh.delta_depth;
            }
            deltas.push(decode_delta_sections(payload, &dh)?);
            out.blocks.push(blk);
            expect_gen = dh.prev_gen;
            blk = BlockNo::new(hdr.next_blk);
        } else {
            in_checkpoint = true;
            if hdr.nparts == 0 {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Block {}: the checkpoint part list of partition {} is invalid.",
                        blk.as_u32(),
                        entry.part_id
                    ),
                    detail: String::new(),
                });
            }
            let page_parts = decode_checkpoint_parts_from_page(&page)?;
            if deltas.is_empty() && parts.len() + page_parts.len() > entry.nparts as usize {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Block {}: the part list of partition {} holds {} parts, the directory says {} in all.",
                        blk.as_u32(),
                        entry.part_id,
                        hdr.nparts,
                        entry.nparts
                    ),
                    detail: String::new(),
                });
            }
            parts.extend_from_slice(&page_parts);
            out.blocks.push(blk);
            blk = BlockNo::new(hdr.next_blk);
        }
    }

    if !deltas.is_empty() {
        let mut dead = vec![false; parts.len()];
        let mut gen_idx: HashMap<u64, usize> = HashMap::with_capacity(parts.len());
        for (i, p) in parts.iter().enumerate() {
            gen_idx.insert(p.part_gen, i);
        }
        for (drops, adds, updates) in deltas.into_iter().rev() {
            for g in drops {
                let Some(&at) = gen_idx.get(&g) else {
                    return Err(SiftError::CorruptIndex {
                        msg: format!(
                            "The delta manifest of partition {} drops unknown part {g}.",
                            entry.part_id
                        ),
                        detail: String::new(),
                    });
                };
                if dead[at] {
                    return Err(SiftError::CorruptIndex {
                        msg: format!(
                            "The delta manifest of partition {} drops unknown part {g}.",
                            entry.part_id
                        ),
                        detail: String::new(),
                    });
                }
                dead[at] = true;
            }
            for u in updates {
                let Some(&at) = gen_idx.get(&u.part_gen) else {
                    return Err(SiftError::CorruptIndex {
                        msg: format!(
                            "The delta manifest of partition {} updates unknown part {}.",
                            entry.part_id, u.part_gen
                        ),
                        detail: String::new(),
                    });
                };
                if dead[at] {
                    return Err(SiftError::CorruptIndex {
                        msg: format!(
                            "The delta manifest of partition {} updates unknown part {}.",
                            entry.part_id, u.part_gen
                        ),
                        detail: String::new(),
                    });
                }
                parts[at] = u;
            }
            for a in adds {
                let idx = parts.len();
                parts.push(a);
                dead.push(false);
                gen_idx.insert(a.part_gen, idx);
            }
        }
        let mut kept = Vec::with_capacity(entry.nparts as usize);
        for (i, p) in parts.into_iter().enumerate() {
            if !dead[i] {
                kept.push(p);
            }
        }
        parts = kept;
    }

    if parts.len() != entry.nparts as usize {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The part list of partition {} holds {} parts, the directory says {}.",
                entry.part_id,
                parts.len(),
                entry.nparts
            ),
            detail: String::new(),
        });
    }
    out.parts = parts;
    Ok(out)
}

/// Delta summary entry mirroring `SiftSourceDelta` (`src/core/f2/manifest/source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SourceDeltaInfo {
    pub generation: u64,
    pub low: u64,
    pub high: u64,
    pub block: u32,
    pub drops: u16,
    pub updates: u16,
    pub adds: u16,
}

/// Summarizes a `PLST` delta page header into a [`SourceDeltaInfo`] (`log.c:source_delta`).
pub fn summarize_source_delta(
    blk: u32,
    generation: u64,
    page: &[u8; BLCKSZ],
) -> Result<(SourceDeltaInfo, u32, u64), SiftError> {
    let reader = PageReader::open(page)?;
    let payload = reader.payload();
    let hdr = SiftPartListPageData::decode(payload)?;
    let dh = decode_delta_hdr(&hdr, payload)?;
    let (drops, _, updates) = decode_delta_sections(payload, &dh)?;
    let mut low = u64::MAX;
    let mut high = 0u64;
    for g in drops {
        low = low.min(g);
        high = high.max(g);
    }
    for u in updates {
        low = low.min(u.part_gen);
        high = high.max(u.part_gen);
    }
    Ok((
        SourceDeltaInfo {
            generation,
            low,
            high,
            block: blk,
            drops: dh.ndrop,
            updates: dh.nupdate,
            adds: dh.nadd,
        },
        hdr.next_blk,
        dh.prev_gen,
    ))
}

/// Applies one newer delta page's drops and updates onto a window of `SiftPartDesc`s
/// in-place (`log.c:source_edit`). Returns the surviving count.
pub fn apply_source_delta_edit(
    delta_page: &[u8; BLCKSZ],
    edit: &mut SourceDeltaInfo,
    window: &mut [SiftPartDesc],
) -> Result<usize, SiftError> {
    let reader = PageReader::open(delta_page)?;
    let payload = reader.payload();
    let hdr = SiftPartListPageData::decode(payload)?;
    let dh = decode_delta_hdr(&hdr, payload)?;
    let (drops, _, updates) = decode_delta_sections(payload, &dh)?;
    let mut kept = 0usize;
    for i in 0..window.len() {
        let mut d = window[i];
        if drops.contains(&d.part_gen) {
            edit.drops = edit.drops.saturating_sub(1);
            continue;
        }
        for u in &updates {
            if u.part_gen == d.part_gen {
                d = *u;
                edit.updates = edit.updates.saturating_sub(1);
            }
        }
        window[kept] = d;
        kept += 1;
    }
    Ok(kept)
}

/// Extracts a slice of up to `max_parts` descriptors starting at `offset` from a `PLST`
/// page (either checkpoint or delta additions), returning `(parts, total_count_on_page, next_blk, low_gen, high_gen)`.
pub fn extract_source_window(
    page: &[u8; BLCKSZ],
    blk: u32,
    is_checkpoint_phase: bool,
    offset: usize,
    max_parts: usize,
) -> Result<(Vec<SiftPartDesc>, usize, u32, u64, u64), SiftError> {
    let reader = PageReader::open(page)?;
    let payload = reader.payload();
    let hdr = SiftPartListPageData::decode(payload)?;
    let (all_parts, next_blk) = if (hdr.flags & SIFT_PARTLIST_FLAG_DELTA) != 0 {
        let dh = decode_delta_hdr(&hdr, payload)?;
        let (_, adds, _) = decode_delta_sections(payload, &dh)?;
        (adds, hdr.next_blk)
    } else {
        if (hdr.flags & SIFT_PARTLIST_FLAG_GRANULES) == 0 {
            return Err(SiftError::unsupported(
                "legacy 224-byte part descriptors are retired",
                "REINDEX the index to rebuild it in Format 2.3.",
            ));
        }
        if !is_checkpoint_phase || hdr.nparts == 0 {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blk} has an invalid checkpoint part list."),
                detail: String::new(),
            });
        }
        (decode_checkpoint_parts_from_page(page)?, hdr.next_blk)
    };
    let total = all_parts.len();
    let end = (offset + max_parts).min(total);
    let mut out = Vec::with_capacity(end.saturating_sub(offset));
    let mut low = u64::MAX;
    let mut high = 0u64;
    for p in &all_parts[offset..end] {
        low = low.min(p.part_gen);
        high = high.max(p.part_gen);
        out.push(*p);
    }
    Ok((out, total, next_blk, low, high))
}

/// Descends `PartDir` to locate the entry covering `key` (`tree_io.c:sift_mf_find_key_at`).
/// Returns `(entry, pages_read)`.
pub fn find_key_at_with(
    root_blk: BlockNo,
    root_level: u16,
    key: Option<&BoundBytes>,
    read_page: PageReadFn<'_>,
) -> Result<(SiftPartitionEntry, usize), SiftError> {
    let mut blk = root_blk;
    let mut pages = 0usize;
    let mut page = [0u8; BLCKSZ];
    for level in (1..=root_level).rev() {
        read_page(
            blk,
            SiftPageType::PartDir,
            SIFT_PARTDIR_MAGIC,
            0,
            0,
            &mut page,
        )?;
        pages += 1;
        validate_partdir_page_buf(&page, blk, level)?;
        let keys = decode_dir_interior(&page)?;
        let idx = key.map_or(0, |k| int_search(&keys, k));
        blk = BlockNo::new(keys[idx].child_blk);
    }
    read_page(
        blk,
        SiftPageType::PartDir,
        SIFT_PARTDIR_MAGIC,
        0,
        0,
        &mut page,
    )?;
    pages += 1;
    validate_partdir_page_buf(&page, blk, 0)?;
    let entries = decode_dir_leaf(&page)?;
    let idx = key.map_or(0, |k| leaf_search(&entries, k));
    Ok((entries[idx], pages))
}

/// Reads the leaf holding `lo` from `lo` onward (`tree_io.c:read_leaf_from`).
/// Returns `(entries, pages_read, path_hi)`.
pub fn read_leaf_from_with(
    root_blk: BlockNo,
    root_level: u16,
    lo: &BoundBytes,
    read_page: PageReadFn<'_>,
) -> Result<(Vec<SiftPartitionEntry>, usize, BlockNo), SiftError> {
    let mut blk = root_blk;
    let mut pages = 0usize;
    let mut path_hi = 0u32;
    let mut page = [0u8; BLCKSZ];
    for level in (1..=root_level).rev() {
        path_hi = path_hi.max(blk.as_u32());
        read_page(
            blk,
            SiftPageType::PartDir,
            SIFT_PARTDIR_MAGIC,
            0,
            0,
            &mut page,
        )?;
        pages += 1;
        validate_partdir_page_buf(&page, blk, level)?;
        let keys = decode_dir_interior(&page)?;
        blk = BlockNo::new(keys[int_search(&keys, lo)].child_blk);
    }
    path_hi = path_hi.max(blk.as_u32());
    read_page(
        blk,
        SiftPageType::PartDir,
        SIFT_PARTDIR_MAGIC,
        0,
        0,
        &mut page,
    )?;
    pages += 1;
    validate_partdir_page_buf(&page, blk, 0)?;
    let entries = decode_dir_leaf(&page)?;
    let start = leaf_search(&entries, lo);
    Ok((entries[start..].to_vec(), pages, BlockNo::new(path_hi)))
}

/// Collects all `PartDir` entries overlapping `[lo, hi)` (optionally filtered to packable)
/// while verifying interior pack-count invariants (`tree_io.c:sift_mf_collect_range`).
pub fn collect_range_with(
    blk: BlockNo,
    level: u16,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
    pack_only: bool,
    read_page: PageReadFn<'_>,
) -> Result<(Vec<SiftPartitionEntry>, usize), SiftError> {
    let mut out = Vec::new();
    let mut pages = 0usize;
    let _ = collect_range_rec(
        blk, level, lo, hi, pack_only, read_page, &mut out, &mut pages,
    )?;
    Ok((out, pages))
}

#[allow(clippy::too_many_arguments)]
fn collect_range_rec(
    blk: BlockNo,
    level: u16,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
    pack_only: bool,
    read_page: PageReadFn<'_>,
    out: &mut Vec<SiftPartitionEntry>,
    pages: &mut usize,
) -> Result<u32, SiftError> {
    let mut page = [0u8; BLCKSZ];
    read_page(
        blk,
        SiftPageType::PartDir,
        SIFT_PARTDIR_MAGIC,
        0,
        0,
        &mut page,
    )?;
    *pages += 1;
    validate_partdir_page_buf(&page, blk, level)?;
    let reader = PageReader::open(&page)?;
    let hdr = SiftPartDirPageData::decode(reader.payload())?;
    let count = if hdr.pack_count == 0 {
        dir_pack_count_from_page(&page)?
    } else {
        hdr.pack_count - 1
    };
    if level == 0 {
        let entries = decode_dir_leaf(&page)?;
        let start = lo.map_or(0, |k| leaf_search(&entries, k));
        for e in &entries[start..] {
            if let Some(h) = hi
                && !bound_inf(h)
                && bound_cmp(&e.key_lo, h) != Ordering::Less
            {
                break;
            }
            if (!pack_only || e.pack_count() > 0) && bound_overlaps(&e.key_lo, &e.key_hi, lo, hi) {
                out.push(*e);
            }
        }
    } else {
        let keys = decode_dir_interior(&page)?;
        let start = lo.map_or(0, |k| int_search(&keys, k));
        for k in &keys[start..] {
            if let Some(h) = hi
                && !bound_inf(h)
                && bound_cmp(&k.key_lo, h) != Ordering::Less
            {
                break;
            }
            if !pack_only || k.decoded_pack_count() > 0 {
                let child_count = collect_range_rec(
                    BlockNo::new(k.child_blk),
                    level - 1,
                    lo,
                    hi,
                    pack_only,
                    read_page,
                    out,
                    pages,
                )?;
                if k.pack_count >= SIFT_PACK_COUNT_BASE
                    && k.decoded_pack_count() != child_count.min(SIFT_PACKED_MIN_BATCH)
                {
                    return Err(SiftError::CorruptIndex {
                        msg: format!(
                            "Block {}: the packing candidate count for partition directory block {} does not match its entries.",
                            blk.as_u32(),
                            k.child_blk
                        ),
                        detail: String::new(),
                    });
                }
            }
        }
    }
    Ok(count)
}

/// Checks whether packing is due from the root `PDIR` page (`tree_io.c:sift_manifest_pack_due`).
pub fn pack_due_with(
    compat_flags: u64,
    root_blk: BlockNo,
    root_level: u16,
    read_page: PageReadFn<'_>,
) -> Result<(bool, usize), SiftError> {
    if (compat_flags & SIFT_COMPAT_PACK_OWNERS) == 0 {
        return Ok((false, 0));
    }
    let mut page = [0u8; BLCKSZ];
    read_page(
        root_blk,
        SiftPageType::PartDir,
        SIFT_PARTDIR_MAGIC,
        0,
        0,
        &mut page,
    )?;
    validate_partdir_page_buf(&page, root_blk, root_level)?;
    let reader = PageReader::open(&page)?;
    let hdr = SiftPartDirPageData::decode(reader.payload())?;
    let count = if hdr.pack_count == 0 {
        dir_pack_count_from_page(&page)?
    } else {
        hdr.pack_count - 1
    };
    Ok((count >= SIFT_PACKED_MIN_BATCH, 1))
}

/// Formats a leaf page image and computes its parent `SiftPartDirKey` (`manifest.c:write_leaves`).
pub fn format_and_summarize_leaf(
    img: &mut [u8; BLCKSZ],
    blk: BlockNo,
    version: u64,
    entries: &[SiftPartitionEntry],
) -> Result<SiftPartDirKey, SiftError> {
    format_partdir_leaf(img, version, entries)?;
    let mut key = SiftPartDirKey {
        child_blk: blk.as_u32(),
        pack_count: SIFT_PACK_COUNT_BASE,
        key_lo: entries[0].key_lo,
        time0_min: i64::MAX,
        time0_max: i64::MIN,
    };
    for e in entries {
        if !e.bounds_time0() {
            key.time0_min = i64::MIN;
            key.time0_max = i64::MAX;
        } else {
            key.time0_min = key.time0_min.min(e.time_min[0]);
            key.time0_max = key.time0_max.max(e.time_max[0]);
        }
        key.pack_count = key.pack_count.saturating_add(e.pack_count());
    }
    Ok(key)
}

/// Formats an interior page image and computes its parent `SiftPartDirKey` (`manifest.c:write_node` + `node_ref`).
pub fn format_and_summarize_interior(
    img: &mut [u8; BLCKSZ],
    blk: BlockNo,
    level: u16,
    version: u64,
    keys: &[SiftPartDirKey],
) -> Result<SiftPartDirKey, SiftError> {
    format_partdir_interior(img, level, version, keys)?;
    Ok(summarize_interior_keys(blk, keys))
}

/// Summarizes a slice of child `SiftPartDirKey`s into their parent key (`manifest.c:node_ref`).
pub fn summarize_interior_keys(blk: BlockNo, keys: &[SiftPartDirKey]) -> SiftPartDirKey {
    let mut out = SiftPartDirKey {
        child_blk: blk.as_u32(),
        pack_count: SIFT_PACK_COUNT_BASE,
        key_lo: keys[0].key_lo,
        time0_min: i64::MAX,
        time0_max: i64::MIN,
    };
    for k in keys {
        out.pack_count = out.pack_count.saturating_add(k.decoded_pack_count());
        out.time0_min = out.time0_min.min(k.time0_min);
        out.time0_max = out.time0_max.max(k.time0_max);
    }
    out
}

/// Stamps all change deltas, flags, scope/tier/cd_dir/ptal bits, and key-order
/// metadata onto Block 0 `SiftColMetaPageData` (`part_edit.c:sift_mf_stamp_change`).
#[allow(clippy::too_many_arguments)]
pub fn stamp_manifest_meta_change(
    m: &mut SiftColMetaPageData,
    ents: &[SiftPartitionEntry],
    d_partitions: i64,
    d_rows: i64,
    d_dead: i64,
    d_bytes: i64,
    d_l0: i64,
    set_scopes: bool,
    scope_dir_blk: u32,
    nscopes: u32,
    scope_dir_gen: u64,
    set_cd_dir: bool,
    set_part_tail: bool,
    set_ptal_v2: bool,
    is_f21: bool,
    key_sig: u32,
    key_mixed: bool,
    key_cut: u64,
    key_lists: i32,
    key_least_gen: u64,
) -> Result<(), SiftError> {
    if (m.common.compat_flags & SIFT_COMPAT_PART_L1_COUNT) == 0
        && ents
            .iter()
            .any(|e| (e.flags & SIFT_PARTENTRY_L1_SUMMARY) != 0)
    {
        m.common.compat_flags |= SIFT_COMPAT_PART_L1_COUNT;
    }
    m.npartitions = m.npartitions.wrapping_add(d_partitions as u32);
    m.total_rows = m.total_rows.wrapping_add(d_rows as u64);
    m.total_dead = m.total_dead.wrapping_add(d_dead as u64);
    m.total_bytes = m.total_bytes.wrapping_add(d_bytes as u64);
    if (m.state_flags & SIFT_META_FLAG_L0_COUNT) != 0 {
        m.total_l0 = m.total_l0.wrapping_add(d_l0 as u64);
    }
    if set_scopes {
        m.scope_dir_blk = scope_dir_blk;
        m.nscopes = nscopes;
        m.scope_dir_gen = scope_dir_gen;
    }
    if set_cd_dir {
        m.common.compat_flags |= SIFT_COMPAT_COL_DELTA_DIR;
        if m.common.format_minor >= SIFT_F2_FMT_2_3 {
            m.common.compat_flags |= SIFT_F23_CDDIR_V2;
        }
    }
    if set_part_tail {
        m.common.compat_flags |= SIFT_COMPAT_PART_TAIL;
    }
    if set_ptal_v2 && m.common.format_minor >= SIFT_F2_FMT_2_3 {
        m.common.compat_flags |= SIFT_F23_PTAL_V2;
    }
    if is_f21 {
        m.common.compat_flags |= SIFT_F21_LOG_MANIFEST;
    }
    let moves = key_sig != 0 && (m.active_key_order_hash != key_sig || key_mixed);
    if moves {
        if key_cut == 0 && !(m.active_key_order_hash == 0 && !key_mixed) {
            return Err(SiftError::Invariant {
                msg: "the commit moves the key of the parts without a cut".to_owned(),
            });
        }
        m.key_order_change_gen = key_cut;
        m.active_key_order_hash = key_sig;
    } else if m.key_order_change_gen != 0
        && key_lists == (m.npartitions as i32)
        && key_least_gen >= m.key_order_change_gen
    {
        m.key_order_change_gen = 0;
    }
    Ok(())
}

/// Computes the minimum `part_gen` across `parts`, or `u64::MAX` if empty (`part_edit.c:sift_mf_least_gen`).
pub fn least_part_gen(parts: &[SiftPartDesc]) -> u64 {
    parts.iter().map(|p| p.part_gen).min().unwrap_or(u64::MAX)
}

/// Canonicalizes 0..=2 partition lock IDs into ascending unique order (`manifest.c:ordered_part_ids`).
pub fn ordered_part_ids(lock_ids: &[u64]) -> Vec<u64> {
    match lock_ids {
        [] => Vec::new(),
        [a] => vec![*a],
        [a, b, ..] => {
            let lo = (*a).min(*b);
            let hi = (*a).max(*b);
            if lo == hi { vec![lo] } else { vec![lo, hi] }
        }
    }
}

fn decode_dir_leaf(page: &[u8; BLCKSZ]) -> Result<Vec<SiftPartitionEntry>, SiftError> {
    let payload = PageReader::open(page)?.payload();
    let hdr = SiftPartDirPageData::decode(payload)?;
    let n = usize::from(hdr.nentries).min(SIFT_PARTDIR_LEAF_CAP);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let off = SIFT_PARTDIR_HDR_SIZE + i * SIFT_PARTENTRY_SIZE;
        out.push(SiftPartitionEntry::decode(
            &payload[off..off + SIFT_PARTENTRY_SIZE],
        )?);
    }
    Ok(out)
}

fn decode_dir_interior(page: &[u8; BLCKSZ]) -> Result<Vec<SiftPartDirKey>, SiftError> {
    let payload = PageReader::open(page)?.payload();
    let hdr = SiftPartDirPageData::decode(payload)?;
    let n = usize::from(hdr.nentries).min(SIFT_PARTDIR_INT_CAP);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let off = SIFT_PARTDIR_HDR_SIZE + i * SIFT_PARTDIR_KEY_SIZE;
        out.push(SiftPartDirKey::decode(
            &payload[off..off + SIFT_PARTDIR_KEY_SIZE],
        )?);
    }
    Ok(out)
}
