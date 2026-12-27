//! 4-level Copy-on-Write `PartDir` (`PDIR`) tree: point/range/packable reads,
//! route cursor cache, and bottom-up CoW tree construction & path updates.
//!
//! Mirrors `src/core/f2/manifest/{tree_io.c,manifest.c,part_edit.c}`.

use core::cmp::Ordering;
use std::collections::HashSet;

use sift_f2_wire::page::{BLCKSZ, PageReader, SiftPageType};
use sift_host::{BlockNo, Host, RelHandle, SiftError, check_interrupts};

use crate::bounds::{BoundBytes, bound_cmp};
use crate::io::{decode_fixed_entries, read_checked_page, seal_entry_page};
use crate::wire::{
    SIFT_PACK_COUNT_BASE, SIFT_PACKED_MIN_BATCH, SIFT_PARTDIR_HDR_SIZE, SIFT_PARTDIR_INT_CAP,
    SIFT_PARTDIR_KEY_SIZE, SIFT_PARTDIR_LEAF_CAP, SIFT_PARTDIR_MAGIC, SIFT_PARTDIR_MAX_LEVEL,
    SIFT_PARTENTRY_SIZE, SiftPartDirKey, SiftPartDirPageData, SiftPartitionEntry,
};

/// Decoded `PDIR` page (either level-0 leaf or level `1..=3` interior node).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PartDirPage {
    Leaf {
        hdr: SiftPartDirPageData,
        entries: Vec<SiftPartitionEntry>,
    },
    Interior {
        hdr: SiftPartDirPageData,
        keys: Vec<SiftPartDirKey>,
    },
}

impl PartDirPage {}

/// Result of a `PartDir` range or full directory read (`SiftManifestRead`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ManifestRead {
    pub entries: Vec<SiftPartitionEntry>,
    pub pages_read: usize,
    pub version: u64,
    pub path_hi: BlockNo,
}

/// Binary searches leaf entries for the last entry with `key_lo <= key` (`sift_mf_leaf_search`).
pub fn leaf_search(entries: &[SiftPartitionEntry], key: &BoundBytes) -> usize {
    let mut lo = 0usize;
    let mut hi = entries.len();
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if bound_cmp(&entries[mid].key_lo, key) != Ordering::Greater {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Binary searches interior keys for the last key with `key_lo <= key` (`sift_mf_int_search`).
pub fn int_search(keys: &[SiftPartDirKey], key: &BoundBytes) -> usize {
    let mut lo = 0usize;
    let mut hi = keys.len();
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if bound_cmp(&keys[mid].key_lo, key) != Ordering::Greater {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Computes `SiftPartDirPageData.pack_count - 1` sum over a leaf's entries.
pub(crate) fn sum_leaf_pack_count(entries: &[SiftPartitionEntry]) -> u32 {
    let mut total = 0u32;
    for e in entries {
        total = total.saturating_add(e.pack_count());
    }
    total
}

/// Computes `SiftPartDirPageData.pack_count - 1` sum over an interior node's child keys.
pub(crate) fn sum_int_pack_count(keys: &[SiftPartDirKey]) -> u32 {
    let mut total = 0u32;
    for k in keys {
        total = total.saturating_add(k.decoded_pack_count());
    }
    total
}

fn format_partdir_page<T>(
    img: &mut [u8; BLCKSZ],
    level: u16,
    version: u64,
    pack_count: u32,
    item_size: usize,
    items: &[T],
    encode_item: impl Fn(&T, &mut [u8]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let hdr = SiftPartDirPageData {
        magic: SIFT_PARTDIR_MAGIC,
        level,
        nentries: items.len() as u16,
        crc32c: 0,
        pack_count,
        manifest_version: version,
    };
    seal_entry_page(
        img,
        SiftPageType::PartDir,
        version,
        0,
        SIFT_PARTDIR_HDR_SIZE,
        item_size,
        items,
        true,
        |b| hdr.encode(b),
        encode_item,
    )
}

/// Builds a sealed `PDIR` leaf page image (`dir_init` + `dir_seal`).
pub fn format_partdir_leaf(
    img: &mut [u8; BLCKSZ],
    version: u64,
    entries: &[SiftPartitionEntry],
) -> Result<(), SiftError> {
    if entries.is_empty() || entries.len() > SIFT_PARTDIR_LEAF_CAP {
        return Err(SiftError::InvalidParam {
            msg: format!("invalid PartDir leaf entry count {}", entries.len()),
        });
    }
    format_partdir_page(
        img,
        0,
        version,
        sum_leaf_pack_count(entries).saturating_add(1),
        SIFT_PARTENTRY_SIZE,
        entries,
        |e, b| e.encode(b),
    )
}

/// Builds a sealed `PDIR` interior page image (`write_node`).
pub(crate) fn format_partdir_interior(
    img: &mut [u8; BLCKSZ],
    level: u16,
    version: u64,
    keys: &[SiftPartDirKey],
) -> Result<(), SiftError> {
    if level == 0
        || u32::from(level) > SIFT_PARTDIR_MAX_LEVEL
        || keys.is_empty()
        || keys.len() > SIFT_PARTDIR_INT_CAP
    {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "invalid PartDir interior level={level} nentries={}",
                keys.len()
            ),
        });
    }
    format_partdir_page(
        img,
        level,
        version,
        sum_int_pack_count(keys).saturating_add(1),
        SIFT_PARTDIR_KEY_SIZE,
        keys,
        |k, b| k.encode(b),
    )
}

/// Builds the initial empty level-0 `PartDir` root page (partition 1 covering `[0, inf)`).
pub fn build_initial_partdir_root(
    img: &mut [u8; BLCKSZ],
    tail_backed: bool,
) -> Result<SiftPartitionEntry, SiftError> {
    let entry = SiftPartitionEntry::empty(
        1,
        crate::bounds::ZERO_BOUND,
        crate::bounds::ZERO_BOUND,
        tail_backed,
    );
    format_partdir_leaf(img, 1, &[entry])?;
    Ok(entry)
}

/// Reads and validates a single `PDIR` page at `blk` expecting `expected_level` (`sift_mf_read_dir`).
pub(crate) fn read_partdir_page<H: Host>(
    host: &H,
    rel: RelHandle,
    blk: BlockNo,
    expected_level: u16,
) -> Result<PartDirPage, SiftError> {
    let page = read_checked_page(
        host,
        rel,
        blk,
        SiftPageType::PartDir,
        SIFT_PARTDIR_MAGIC,
        0,
        0,
    )?;
    let reader = PageReader::open(&page)?;
    let payload = reader.payload();
    let hdr = SiftPartDirPageData::decode(payload)?;
    let cap = if expected_level == 0 {
        SIFT_PARTDIR_LEAF_CAP
    } else {
        SIFT_PARTDIR_INT_CAP
    };
    let entry_size = if expected_level == 0 {
        SIFT_PARTENTRY_SIZE
    } else {
        SIFT_PARTDIR_KEY_SIZE
    };
    let n = usize::from(hdr.nentries);
    if hdr.level != expected_level
        || n == 0
        || n > cap
        || payload.len() != SIFT_PARTDIR_HDR_SIZE + n * entry_size
    {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {}: a partition directory page of level {} holds {} entries, expected level {expected_level}.",
                blk.as_u32(),
                hdr.level,
                hdr.nentries
            ),
            detail: String::new(),
        });
    }

    if expected_level == 0 {
        let entries = decode_fixed_entries(
            payload,
            SIFT_PARTDIR_HDR_SIZE,
            SIFT_PARTENTRY_SIZE,
            n,
            SiftPartitionEntry::decode,
        )?;
        check_partdir_pack_count(blk, hdr.pack_count, sum_leaf_pack_count(&entries))?;
        Ok(PartDirPage::Leaf { hdr, entries })
    } else {
        let keys = decode_fixed_entries(
            payload,
            SIFT_PARTDIR_HDR_SIZE,
            SIFT_PARTDIR_KEY_SIZE,
            n,
            SiftPartDirKey::decode,
        )?;
        check_partdir_pack_count(blk, hdr.pack_count, sum_int_pack_count(&keys))?;
        Ok(PartDirPage::Interior { hdr, keys })
    }
}

fn check_partdir_pack_count(blk: BlockNo, hdr_pack: u32, sum: u32) -> Result<(), SiftError> {
    if hdr_pack != 0 && hdr_pack != sum.saturating_add(1) {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {}: the packing candidate count of the partition directory page does not match its entries.",
                blk.as_u32()
            ),
            detail: String::new(),
        });
    }
    Ok(())
}

/// Collects every `PDIR` block number in the tree (pre-order) and verifies child
/// fence/time/pack-count summaries against parents.
pub(crate) fn collect_all_partdir_blocks<H: Host>(
    host: &H,
    rel: RelHandle,
    root_blk: BlockNo,
    root_level: u32,
) -> Result<(Vec<BlockNo>, Vec<SiftPartitionEntry>), SiftError> {
    if root_level > SIFT_PARTDIR_MAX_LEVEL {
        return Err(SiftError::CorruptIndex {
            msg: format!("PartDir level {root_level} exceeds max {SIFT_PARTDIR_MAX_LEVEL}."),
            detail: String::new(),
        });
    }
    let mut visited = HashSet::new();
    let mut blocks = Vec::new();
    let mut entries = Vec::new();
    walk_partdir_checked(
        host,
        rel,
        root_blk,
        root_level as u16,
        None,
        None,
        &mut visited,
        &mut blocks,
        &mut entries,
    )?;
    Ok((blocks, entries))
}

#[allow(clippy::too_many_arguments)]
fn walk_partdir_checked<H: Host>(
    host: &H,
    rel: RelHandle,
    blk: BlockNo,
    level: u16,
    parent_blk: Option<BlockNo>,
    parent_key: Option<&SiftPartDirKey>,
    visited: &mut HashSet<BlockNo>,
    blocks: &mut Vec<BlockNo>,
    entries_out: &mut Vec<SiftPartitionEntry>,
) -> Result<(), SiftError> {
    check_interrupts(host)?;
    if !visited.insert(blk) {
        return Err(SiftError::CorruptIndex {
            msg: format!("Cycle detected in PartDir at block {}.", blk.as_u32()),
            detail: String::new(),
        });
    }
    blocks.push(blk);
    let page = read_partdir_page(host, rel, blk, level)?;

    match page {
        PartDirPage::Leaf { hdr, entries } => {
            check_partdir_node_fences(
                blk,
                "leaf",
                "entry",
                hdr.pack_count,
                parent_blk,
                parent_key,
                &entries,
                |e| &e.key_lo,
            )?;
            entries_out.extend_from_slice(&entries);
        }
        PartDirPage::Interior { hdr, keys } => {
            check_partdir_node_fences(
                blk,
                "interior",
                "slot",
                hdr.pack_count,
                parent_blk,
                parent_key,
                &keys,
                |k| &k.key_lo,
            )?;
            for k in &keys {
                walk_partdir_checked(
                    host,
                    rel,
                    BlockNo::new(k.child_blk),
                    level - 1,
                    Some(blk),
                    Some(k),
                    visited,
                    blocks,
                    entries_out,
                )?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn check_partdir_node_fences<T, F>(
    blk: BlockNo,
    kind: &str,
    item_kind: &str,
    hdr_pack_count: u32,
    parent_blk: Option<BlockNo>,
    parent_key: Option<&SiftPartDirKey>,
    items: &[T],
    key_lo: F,
) -> Result<(), SiftError>
where
    F: Fn(&T) -> &BoundBytes,
{
    if let Some(pk) = parent_key {
        if bound_cmp(key_lo(&items[0]), &pk.key_lo) != Ordering::Equal {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Block {}: PartDir {kind} key_lo disagrees with parent key.",
                    blk.as_u32()
                ),
                detail: String::new(),
            });
        }
        let node_pack = hdr_pack_count.saturating_sub(1);
        if pk.pack_count >= SIFT_PACK_COUNT_BASE
            && pk.decoded_pack_count() != node_pack.min(SIFT_PACKED_MIN_BATCH)
        {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Block {}: the packing candidate count for partition directory block {} does not match its entries.",
                    parent_blk.unwrap_or(blk).as_u32(),
                    blk.as_u32()
                ),
                detail: String::new(),
            });
        }
    }
    for i in 1..items.len() {
        if bound_cmp(key_lo(&items[i - 1]), key_lo(&items[i])) != Ordering::Less {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Block {}: PartDir {kind} fences are out of order at {item_kind} {i}.",
                    blk.as_u32()
                ),
                detail: String::new(),
            });
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// CoW PartDir tree builder / incremental path rewriter
// ---------------------------------------------------------------------------

/// Computes `sift_mf_dir_pack_count` directly from an 8 KiB `PDIR` page buffer.
pub fn dir_pack_count_from_page(page: &[u8; BLCKSZ]) -> Result<u32, SiftError> {
    let reader = PageReader::open(page)?;
    let payload = reader.payload();
    let hdr = SiftPartDirPageData::decode(payload)?;
    let n = usize::from(hdr.nentries);
    if hdr.level == 0 {
        let entries: Vec<SiftPartitionEntry> = decode_fixed_entries(
            payload,
            SIFT_PARTDIR_HDR_SIZE,
            SIFT_PARTENTRY_SIZE,
            n,
            SiftPartitionEntry::decode,
        )?;
        Ok(sum_leaf_pack_count(&entries))
    } else {
        let keys: Vec<SiftPartDirKey> = decode_fixed_entries(
            payload,
            SIFT_PARTDIR_HDR_SIZE,
            SIFT_PARTDIR_KEY_SIZE,
            n,
            SiftPartDirKey::decode,
        )?;
        Ok(sum_int_pack_count(&keys))
    }
}

/// Validates an already-checksummed 8 KiB `PDIR` page buffer (`sift_mf_read_dir` in `tree_io.c`).
pub fn validate_partdir_page_buf(
    page: &[u8; BLCKSZ],
    blk: BlockNo,
    level: u16,
) -> Result<(), SiftError> {
    let reader = PageReader::open(page)?;
    let payload = reader.payload();
    let hdr = SiftPartDirPageData::decode(payload)?;
    let cap = if level == 0 {
        SIFT_PARTDIR_LEAF_CAP
    } else {
        SIFT_PARTDIR_INT_CAP
    };
    let entry_size = if level == 0 {
        SIFT_PARTENTRY_SIZE
    } else {
        SIFT_PARTDIR_KEY_SIZE
    };
    if hdr.level != level
        || hdr.nentries == 0
        || usize::from(hdr.nentries) > cap
        || payload.len() != SIFT_PARTDIR_HDR_SIZE + usize::from(hdr.nentries) * entry_size
    {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {}: a partition directory page of level {} holds {} entries, expected level {}.",
                blk.as_u32(),
                hdr.level,
                hdr.nentries,
                level
            ),
            detail: String::new(),
        });
    }
    if hdr.pack_count != 0 {
        let sum = dir_pack_count_from_page(page)?;
        if hdr.pack_count != sum.saturating_add(1) {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Block {}: the packing candidate count of the partition directory page does not match its entries.",
                    blk.as_u32()
                ),
                detail: String::new(),
            });
        }
    }
    Ok(())
}

/// Sorts and deduplicates dirty leaf indices in-place, returning the distinct count
/// (`combine.c:dirty_leaves`).
pub fn dedup_sorted_leaves(leaves: &mut [i32]) -> usize {
    leaves.sort_unstable();
    let mut prev: Option<i32> = None;
    let mut out = 0usize;
    for i in 0..leaves.len() {
        let v = leaves[i];
        if prev != Some(v) {
            leaves[out] = v;
            out += 1;
            prev = Some(v);
        }
    }
    out
}
