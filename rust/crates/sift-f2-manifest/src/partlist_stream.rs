//! Streaming `PartList` reader, bounded delta-chain materializer, `SiftSourceCursor`
//! state machine, and `PartDir` reader/writer planners (`#![forbid(unsafe_code)]`),
//! replacing C state machines in `src/core/f2/manifest/{log,partlist,tree_io,manifest,part_edit}.c`.

use core::cmp::Ordering;
use core::ops::ControlFlow;
use std::collections::{HashMap, HashSet};

use sift_f2_wire::caps::{
    SIFT_COMPAT_COL_DELTA_DIR, SIFT_COMPAT_PACK_OWNERS, SIFT_COMPAT_PART_L1_COUNT, SIFT_COMPAT_PART_TAIL,
    SIFT_F2_FMT_2_3, SIFT_F21_LOG_MANIFEST, SIFT_F23_CDDIR_V2, SIFT_F23_PTAL_V2, SIFT_META_FLAG_L0_COUNT,
};
use sift_f2_wire::page::{BLCKSZ, PageReader, SiftPageType};
use sift_host::{BlockNo, SiftError};

use crate::bounds::{BoundBytes, bound_cmp, bound_inf, bound_overlaps};
use crate::partdir::{
    dir_pack_count_from_page, format_partdir_interior, format_partdir_leaf, int_search, leaf_search,
    validate_partdir_page_buf,
};
use crate::partlist::{decode_checkpoint_parts_from_page, decode_delta_hdr, decode_partlist_anchor};
use crate::wire::{
    SIFT_PACK_COUNT_BASE, SIFT_PACKED_MIN_BATCH, SIFT_PARTDESC_SIZE, SIFT_PARTDIR_HDR_SIZE, SIFT_PARTDIR_INT_CAP,
    SIFT_PARTDIR_KEY_SIZE, SIFT_PARTDIR_LEAF_CAP, SIFT_PARTDIR_MAGIC, SIFT_PARTENTRY_L1_SUMMARY, SIFT_PARTENTRY_SIZE,
    SIFT_PARTLIST_CAP, SIFT_PARTLIST_DELTA_HDR_SIZE, SIFT_PARTLIST_DELTA_MAX_DEPTH, SIFT_PARTLIST_FLAG_DELTA,
    SIFT_PARTLIST_FLAG_GRANULES, SIFT_PARTLIST_HDR_SIZE, SIFT_PARTLIST_MAGIC, SiftColDeltaAnchor, SiftColMetaPageData,
    SiftPartDesc, SiftPartDirKey, SiftPartDirPageData, SiftPartListDeltaHdr, SiftPartListPageData, SiftPartitionEntry,
};

/// Callback signature matching `sift_mf_read_image` (including standby recycled detection).
pub(crate) type PageReadFn<'a> =
    &'a mut dyn FnMut(BlockNo, SiftPageType, u32, u64, u32, &mut [u8; BLCKSZ]) -> Result<(), SiftError>;

/// The pages of the part lists and of the part directory of one relation. The public readers take their pages from one,
/// so that the errors they return can name the relation.
pub trait ListPages {
    /// Copies a page of the expected kind and owner into `page`.
    fn read(
        &mut self,
        blk: BlockNo,
        kind: SiftPageType,
        magic: u32,
        generation: u64,
        part_id: u32,
        page: &mut [u8; BLCKSZ],
    ) -> Result<(), SiftError>;

    /// Completes the error of a reader with the relation of these pages.
    fn named<T>(&self, found: Result<T, SiftError>) -> Result<T, SiftError>;
}

fn through<T>(
    pages: &mut impl ListPages,
    reader: impl FnOnce(PageReadFn<'_>) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let found = reader(&mut |blk, kind, magic, generation, part_id, page| {
        pages.read(blk, kind, magic, generation, part_id, page)
    });
    pages.named(found)
}

/// Gets the parts of a list one after another; `Break` ends the read.
pub type PartVisitFn<'a> = &'a mut dyn FnMut(&SiftPartDesc) -> Result<ControlFlow<()>, SiftError>;

/// The pages of a partition's `PartList` that a read went through, and what their headers say.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PartListPages {
    pub exhausted: bool,
    pub anchor: SiftColDeltaAnchor,
    pub blocks: Vec<BlockNo>,
    pub delta_depth: u16,
    pub pages_read: usize,
    pub descriptors_read: u64,
}

type DeltaSections = (Vec<u64>, Vec<SiftPartDesc>, Vec<SiftPartDesc>);

fn decode_delta_sections(payload: &[u8], dh: &SiftPartListDeltaHdr) -> Result<DeltaSections, SiftError> {
    let mut off = SIFT_PARTLIST_HDR_SIZE + SIFT_PARTLIST_DELTA_HDR_SIZE;
    let mut drops = Vec::with_capacity(usize::from(dh.ndrop));
    for _ in 0..dh.ndrop {
        drops.push(crate::le::u64_at(payload, off));
        off += 8;
    }
    let mut adds = Vec::with_capacity(usize::from(dh.nadd));
    for _ in 0..dh.nadd {
        adds.push(SiftPartDesc::decode(&payload[off..off + SIFT_PARTDESC_SIZE])?);
        off += SIFT_PARTDESC_SIZE;
    }
    let mut updates = Vec::with_capacity(usize::from(dh.nupdate));
    for _ in 0..dh.nupdate {
        updates.push(SiftPartDesc::decode(&payload[off..off + SIFT_PARTDESC_SIZE])?);
        off += SIFT_PARTDESC_SIZE;
    }
    Ok((drops, adds, updates))
}

/// Peeks the head `PLST` page of `entry` via `read_page` (`sift_mf_peek_head`).
pub fn peek_partlist_head_with(
    entry: &SiftPartitionEntry,
    pages: &mut impl ListPages,
) -> Result<(u16, SiftColDeltaAnchor, usize, u64), SiftError> {
    through(pages, |read_page| peek_partlist_head(entry, read_page))
}

fn peek_partlist_head(
    entry: &SiftPartitionEntry,
    read_page: PageReadFn<'_>,
) -> Result<(u16, SiftColDeltaAnchor, usize, u64), SiftError> {
    let head = BlockNo::new(entry.manifest_blk);
    if !head.is_valid() {
        return Ok((0, SiftColDeltaAnchor::none(), 0, 0));
    }
    let mut page = [0u8; BLCKSZ];
    read_page(head, SiftPageType::PartList, SIFT_PARTLIST_MAGIC, entry.manifest_gen, entry.part_id as u32, &mut page)?;
    let reader = PageReader::open(&page)?;
    let payload = reader.payload();
    let hdr = SiftPartListPageData::decode(payload)?;
    if hdr.part_id != entry.part_id || hdr.manifest_gen != entry.manifest_gen {
        return Err(SiftError::corrupt_index(format!(
            "Block {}: the head part list page of partition {} does not match the directory.",
            head.as_u32(),
            entry.part_id
        )));
    }
    let anchor = decode_partlist_anchor(&hdr, payload)?;
    let depth =
        if (hdr.flags & SIFT_PARTLIST_FLAG_DELTA) != 0 { decode_delta_hdr(&hdr, payload)?.delta_depth } else { 0 };
    Ok((depth, anchor, 1, u64::from(hdr.nparts)))
}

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
        return Err(SiftError::corrupt_index(format!(
            "The part list of partition {} loops at block {}.",
            entry.part_id,
            blk.as_u32()
        )));
    }
    read_page(blk, SiftPageType::PartList, SIFT_PARTLIST_MAGIC, generation, entry.part_id as u32, page)?;
    let payload = PageReader::open(page)?.payload();
    SiftPartListPageData::decode(payload)
}

/// Collects all `PLST` block numbers in `entry`'s chain (`partlist.c:retire_list`).
pub fn collect_partlist_blocks_with(
    entry: &SiftPartitionEntry,
    max_pages: usize,
    pages: &mut impl ListPages,
) -> Result<(Vec<BlockNo>, u64), SiftError> {
    through(pages, |read_page| collect_partlist_blocks(entry, max_pages, read_page))
}

fn collect_partlist_blocks(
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
        let hdr = step_partlist_page(entry, blk, generation, &mut visited, blocks.len(), limit, &mut page, read_page)?;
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

/// What the delta pages newer than a part's own page say about it: its last version, or that it is gone.
type Fates = HashMap<u64, Option<SiftPartDesc>>;

fn unknown_part(part_id: u64, verb: &str, generation: u64) -> SiftError {
    SiftError::corrupt_index(format!("The delta manifest of partition {part_id} {verb} unknown part {generation}."))
}

fn latest(fates: &mut Fates, part: SiftPartDesc) -> Option<SiftPartDesc> {
    fates.remove(&part.part_gen).unwrap_or(Some(part))
}

/// Takes one delta page, newest page first; `added` gets the last version of the parts it adds, newest first.
fn absorb_delta(
    part_id: u64,
    (drops, adds, updates): DeltaSections,
    fates: &mut Fates,
    added: &mut Vec<SiftPartDesc>,
) -> Result<(), SiftError> {
    added.extend(adds.into_iter().rev().filter_map(|part| latest(fates, part)));
    for update in updates.into_iter().rev() {
        fates.entry(update.part_gen).or_insert(Some(update));
    }
    for generation in drops {
        match fates.insert(generation, None) {
            Some(Some(_)) => return Err(unknown_part(part_id, "updates", generation)),
            Some(None) => return Err(unknown_part(part_id, "drops", generation)),
            None => {}
        }
    }
    Ok(())
}

/// Visits the parts of a partition (checkpoint pages, then the parts its delta pages added) in list order.
///
/// Memory is bounded by the depth of the delta chain, not by the number of parts. The visitor may stop early;
/// the pages it did not need are then neither read nor checked.
pub fn visit_partlist_with(
    entry: &SiftPartitionEntry,
    rel_nblocks: u32,
    page_budget: Option<usize>,
    pages: &mut impl ListPages,
    visit: PartVisitFn<'_>,
) -> Result<PartListPages, SiftError> {
    through(pages, |read_page| visit_partlist(entry, rel_nblocks, page_budget, read_page, visit))
}

pub(crate) fn visit_partlist(
    entry: &SiftPartitionEntry,
    rel_nblocks: u32,
    mut page_budget: Option<usize>,
    read_page: PageReadFn<'_>,
    visit: PartVisitFn<'_>,
) -> Result<PartListPages, SiftError> {
    let mut out = PartListPages::default();
    if entry.nparts > i32::MAX as u32
        || (entry.nparts as usize > SIFT_PARTLIST_CAP * 64
            && (entry.nparts as usize) / SIFT_PARTLIST_CAP >= rel_nblocks as usize)
    {
        return Err(SiftError::corrupt_index(format!(
            "The directory says partition {} has {} parts, more than its part list pages can hold.",
            entry.part_id, entry.nparts
        )));
    }
    if let Some(budget) = page_budget
        && u64::from(entry.nparts) > (budget as u64).saturating_mul(SIFT_PARTLIST_CAP as u64)
    {
        out.exhausted = true;
        return Ok(out);
    }

    let mut blk = BlockNo::new(entry.manifest_blk);
    let mut expect_gen = entry.manifest_gen;
    let (mut fates, mut added) = (Fates::new(), Vec::new());
    let mut visited = HashSet::new();
    let (mut in_checkpoint, mut ndeltas, mut nlisted, mut nparts) = (false, 0usize, 0usize, 0u32);
    let mut give = |part: &SiftPartDesc| {
        nparts += 1;
        if nparts > entry.nparts { Ok(ControlFlow::Continue(())) } else { visit(part) }
    };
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
        let hdr =
            step_partlist_page(entry, blk, expect_gen, &mut visited, out.pages_read, limit, &mut page, read_page)?;
        out.pages_read += 1;
        let payload = PageReader::open(&page)?.payload();
        out.descriptors_read += u64::from(hdr.nparts);
        if hdr.part_id != entry.part_id || hdr.manifest_gen != expect_gen {
            return Err(SiftError::corrupt_index(format!(
                "Block {}: the part list of partition {} has mismatched header.",
                blk.as_u32(),
                entry.part_id
            )));
        }
        if out.pages_read == 1 {
            out.anchor = decode_partlist_anchor(&hdr, payload)?;
        }
        out.blocks.push(blk);
        if (hdr.flags & SIFT_PARTLIST_FLAG_DELTA) != 0 {
            if in_checkpoint || ndeltas >= SIFT_PARTLIST_DELTA_MAX_DEPTH + 4 {
                return Err(SiftError::corrupt_index(format!(
                    "The delta manifest chain of partition {} exceeds the maximum depth.",
                    entry.part_id
                )));
            }
            let dh = decode_delta_hdr(&hdr, payload)?;
            if ndeltas == 0 {
                out.delta_depth = dh.delta_depth;
            }
            ndeltas += 1;
            absorb_delta(entry.part_id, decode_delta_sections(payload, &dh)?, &mut fates, &mut added)?;
            expect_gen = dh.prev_gen;
        } else {
            in_checkpoint = true;
            if hdr.nparts == 0 {
                return Err(SiftError::corrupt_index(format!(
                    "Block {}: the checkpoint part list of partition {} is invalid.",
                    blk.as_u32(),
                    entry.part_id
                )));
            }
            let listed = decode_checkpoint_parts_from_page(&page)?;
            nlisted += listed.len();
            if ndeltas == 0 && nlisted > entry.nparts as usize {
                return Err(SiftError::corrupt_index(format!(
                    "Block {}: the part list of partition {} holds {} parts, the directory says {} in all.",
                    blk.as_u32(),
                    entry.part_id,
                    hdr.nparts,
                    entry.nparts
                )));
            }
            for part in listed.into_iter().filter_map(|part| latest(&mut fates, part)) {
                if give(&part)?.is_break() {
                    return Ok(out);
                }
            }
        }
        blk = BlockNo::new(hdr.next_blk);
    }
    if let Some((generation, fate)) = fates.into_iter().next() {
        return Err(unknown_part(entry.part_id, if fate.is_some() { "updates" } else { "drops" }, generation));
    }
    for part in added.iter().rev() {
        if give(part)?.is_break() {
            return Ok(out);
        }
    }
    if nparts != entry.nparts {
        return Err(SiftError::corrupt_index(format!(
            "The part list of partition {} holds {nparts} parts, the directory says {}.",
            entry.part_id, entry.nparts
        )));
    }
    Ok(out)
}

/// Delta summary entry mirroring `SiftSourceDelta` (`src/core/f2/ffi.h`).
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
        SourceDeltaInfo { generation, low, high, block: blk, drops: dh.ndrop, updates: dh.nupdate, adds: dh.nadd },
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
            return Err(SiftError::corrupt_index(format!("Block {blk} has an invalid checkpoint part list.")));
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
    pages: &mut impl ListPages,
) -> Result<(SiftPartitionEntry, usize), SiftError> {
    through(pages, |read_page| find_key_at(root_blk, root_level, key, read_page))
}

fn find_key_at(
    root_blk: BlockNo,
    root_level: u16,
    key: Option<&BoundBytes>,
    read_page: PageReadFn<'_>,
) -> Result<(SiftPartitionEntry, usize), SiftError> {
    let mut blk = root_blk;
    let mut pages = 0usize;
    let mut page = [0u8; BLCKSZ];
    for level in (1..=root_level).rev() {
        read_page(blk, SiftPageType::PartDir, SIFT_PARTDIR_MAGIC, 0, 0, &mut page)?;
        pages += 1;
        validate_partdir_page_buf(&page, blk, level)?;
        let keys = decode_dir_interior(&page)?;
        let idx = key.map_or(0, |k| int_search(&keys, k));
        blk = BlockNo::new(keys[idx].child_blk);
    }
    read_page(blk, SiftPageType::PartDir, SIFT_PARTDIR_MAGIC, 0, 0, &mut page)?;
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
    pages: &mut impl ListPages,
) -> Result<(Vec<SiftPartitionEntry>, usize, BlockNo), SiftError> {
    through(pages, |read_page| read_leaf_from(root_blk, root_level, lo, read_page))
}

fn read_leaf_from(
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
        read_page(blk, SiftPageType::PartDir, SIFT_PARTDIR_MAGIC, 0, 0, &mut page)?;
        pages += 1;
        validate_partdir_page_buf(&page, blk, level)?;
        let keys = decode_dir_interior(&page)?;
        blk = BlockNo::new(keys[int_search(&keys, lo)].child_blk);
    }
    path_hi = path_hi.max(blk.as_u32());
    read_page(blk, SiftPageType::PartDir, SIFT_PARTDIR_MAGIC, 0, 0, &mut page)?;
    pages += 1;
    validate_partdir_page_buf(&page, blk, 0)?;
    let entries = decode_dir_leaf(&page)?;
    let start = leaf_search(&entries, lo);
    Ok((entries[start..].to_vec(), pages, BlockNo::new(path_hi)))
}

/// Takes the `PartDir` entries one at a time, in key order.
pub type EntryVisitor<'a> = &'a mut dyn FnMut(&SiftPartitionEntry) -> Result<(), SiftError>;

/// Hands every `PartDir` entry overlapping `[lo, hi)` (optionally filtered to packable) to `visit`
/// while verifying interior pack-count invariants (`tree_io.c:sift_mf_collect_range`).
/// Returns how many pages it read.
pub fn visit_range_with(
    blk: BlockNo,
    level: u16,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
    pack_only: bool,
    pages: &mut impl ListPages,
    visit: EntryVisitor<'_>,
) -> Result<usize, SiftError> {
    through(pages, |read_page| visit_range(blk, level, lo, hi, pack_only, read_page, visit))
}

fn visit_range(
    blk: BlockNo,
    level: u16,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
    pack_only: bool,
    read_page: PageReadFn<'_>,
    visit: EntryVisitor<'_>,
) -> Result<usize, SiftError> {
    let mut pages = 0usize;
    let _ = visit_range_rec(blk, level, lo, hi, pack_only, read_page, visit, &mut pages)?;
    Ok(pages)
}

fn visit_range_rec(
    blk: BlockNo,
    level: u16,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
    pack_only: bool,
    read_page: PageReadFn<'_>,
    visit: EntryVisitor<'_>,
    pages: &mut usize,
) -> Result<u32, SiftError> {
    let mut page = [0u8; BLCKSZ];
    read_page(blk, SiftPageType::PartDir, SIFT_PARTDIR_MAGIC, 0, 0, &mut page)?;
    *pages += 1;
    validate_partdir_page_buf(&page, blk, level)?;
    let reader = PageReader::open(&page)?;
    let hdr = SiftPartDirPageData::decode(reader.payload())?;
    let count = if hdr.pack_count == 0 { dir_pack_count_from_page(&page)? } else { hdr.pack_count - 1 };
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
                visit(e)?;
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
                let child_count =
                    visit_range_rec(BlockNo::new(k.child_blk), level - 1, lo, hi, pack_only, read_page, visit, pages)?;
                if k.pack_count >= SIFT_PACK_COUNT_BASE
                    && k.decoded_pack_count() != child_count.min(SIFT_PACKED_MIN_BATCH)
                {
                    return Err(SiftError::corrupt_index(format!(
                        "Block {}: the packing candidate count for partition directory block {} does not match its entries.",
                        blk.as_u32(),
                        k.child_blk
                    )));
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
    pages: &mut impl ListPages,
) -> Result<(bool, usize), SiftError> {
    through(pages, |read_page| pack_due(compat_flags, root_blk, root_level, read_page))
}

fn pack_due(
    compat_flags: u64,
    root_blk: BlockNo,
    root_level: u16,
    read_page: PageReadFn<'_>,
) -> Result<(bool, usize), SiftError> {
    if (compat_flags & SIFT_COMPAT_PACK_OWNERS) == 0 {
        return Ok((false, 0));
    }
    let mut page = [0u8; BLCKSZ];
    read_page(root_blk, SiftPageType::PartDir, SIFT_PARTDIR_MAGIC, 0, 0, &mut page)?;
    validate_partdir_page_buf(&page, root_blk, root_level)?;
    let reader = PageReader::open(&page)?;
    let hdr = SiftPartDirPageData::decode(reader.payload())?;
    let count = if hdr.pack_count == 0 { dir_pack_count_from_page(&page)? } else { hdr.pack_count - 1 };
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
pub(crate) fn summarize_interior_keys(blk: BlockNo, keys: &[SiftPartDirKey]) -> SiftPartDirKey {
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
        && ents.iter().any(|e| (e.flags & SIFT_PARTENTRY_L1_SUMMARY) != 0)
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
            return Err(SiftError::invariant("the commit moves the key of the parts without a cut"));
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

fn decode_dir_leaf(page: &[u8; BLCKSZ]) -> Result<Vec<SiftPartitionEntry>, SiftError> {
    let payload = PageReader::open(page)?.payload();
    let hdr = SiftPartDirPageData::decode(payload)?;
    let n = usize::from(hdr.nentries).min(SIFT_PARTDIR_LEAF_CAP);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let off = SIFT_PARTDIR_HDR_SIZE + i * SIFT_PARTENTRY_SIZE;
        out.push(SiftPartitionEntry::decode(&payload[off..off + SIFT_PARTENTRY_SIZE])?);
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
        out.push(SiftPartDirKey::decode(&payload[off..off + SIFT_PARTDIR_KEY_SIZE])?);
    }
    Ok(out)
}
