//! 4-level Copy-on-Write `PartDir` (`PDIR`) tree: point/range/packable reads,
//! route cursor cache, and bottom-up CoW tree construction & path updates.
//!
//! Mirrors `src/core/f2/manifest/{tree_io.c,manifest.c,part_edit.c}`.

use core::cmp::Ordering;
use std::collections::HashSet;

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons};
use sift_f2_wire::page::{BLCKSZ, PageReader, SiftPageType};
use sift_host::{BlockNo, BlockOwnerKind, Host, RelHandle, SiftError, check_interrupts};

use crate::bounds::{BoundBytes, bound_cmp, bound_contains, bound_overlaps};
use crate::io::{ChainWriter, decode_fixed_entries, read_checked_page, seal_entry_page};
use crate::meta::MetaPage;
use crate::wire::{
    SIFT_PACK_COUNT_BASE, SIFT_PACKED_MIN_BATCH, SIFT_PARTDIR_HDR_SIZE, SIFT_PARTDIR_INT_CAP,
    SIFT_PARTDIR_KEY_SIZE, SIFT_PARTDIR_LEAF_CAP, SIFT_PARTDIR_MAGIC, SIFT_PARTDIR_MAX_LEVEL,
    SIFT_PARTENTRY_SIZE, SiftPartDirKey, SiftPartDirPageData, SiftPartitionEntry,
};

/// Configurable `PartDir` capacities (defaults match exact Format 2 on-disk caps:
/// 42 leaf entries and 127 interior keys per 8 KiB page).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PartDirCaps {
    pub leaf_cap: usize,
    pub int_cap: usize,
}

impl Default for PartDirCaps {
    fn default() -> Self {
        Self {
            leaf_cap: SIFT_PARTDIR_LEAF_CAP,
            int_cap: SIFT_PARTDIR_INT_CAP,
        }
    }
}

impl PartDirCaps {
    pub fn clamped(leaf_cap: usize, int_cap: usize) -> Self {
        Self {
            leaf_cap: leaf_cap.clamp(2, SIFT_PARTDIR_LEAF_CAP),
            int_cap: int_cap.clamp(2, SIFT_PARTDIR_INT_CAP),
        }
    }
}

/// Decoded `PDIR` page (either level-0 leaf or level `1..=3` interior node).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PartDirPage {
    Leaf {
        hdr: SiftPartDirPageData,
        entries: Vec<SiftPartitionEntry>,
    },
    Interior {
        hdr: SiftPartDirPageData,
        keys: Vec<SiftPartDirKey>,
    },
}

impl PartDirPage {
    pub fn header(&self) -> &SiftPartDirPageData {
        match self {
            Self::Leaf { hdr, .. } | Self::Interior { hdr, .. } => hdr,
        }
    }
}

/// Result of a `PartDir` range or full directory read (`SiftManifestRead`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ManifestRead {
    pub entries: Vec<SiftPartitionEntry>,
    pub pages_read: usize,
    pub version: u64,
    pub path_hi: BlockNo,
}

/// Per-cursor route cache (`SiftManifestRoute`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ManifestRoute {
    pub entry: Option<SiftPartitionEntry>,
    pub version: u64,
}

impl ManifestRoute {
    pub fn reset(&mut self) {
        self.entry = None;
        self.version = 0;
    }

    /// Routes `key` using cached partition bounds when valid, otherwise descends `PartDir`.
    pub fn route<H: Host>(
        &mut self,
        host: &H,
        rel: RelHandle,
        key: &BoundBytes,
    ) -> Result<SiftPartitionEntry, SiftError> {
        if let Some(e) = self.entry
            && bound_contains(&e.key_lo, &e.key_hi, key)
        {
            return Ok(e);
        }
        let meta = MetaPage::read(host, rel, None, false)?;
        let (entry, _) = find_key_at(host, rel, &meta, key)?;
        self.entry = Some(entry);
        self.version = meta.data.manifest_version;
        Ok(entry)
    }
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
pub fn sum_leaf_pack_count(entries: &[SiftPartitionEntry]) -> u32 {
    let mut total = 0u32;
    for e in entries {
        total = total.saturating_add(e.pack_count());
    }
    total
}

/// Computes `SiftPartDirPageData.pack_count - 1` sum over an interior node's child keys.
pub fn sum_int_pack_count(keys: &[SiftPartDirKey]) -> u32 {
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
pub fn format_partdir_interior(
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
pub fn read_partdir_page<H: Host>(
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

/// Point-lookup of the partition owning `key`, using Block 0 `MINL` inline summary
/// when present (zero extra disk reads) or descending `PartDir` (`find_key_ver`).
pub fn find_key_at<H: Host>(
    host: &H,
    rel: RelHandle,
    meta: &MetaPage,
    key: &BoundBytes,
) -> Result<(SiftPartitionEntry, usize), SiftError> {
    if let Some(inl) = &meta.inline_entries
        && !inl.is_empty()
    {
        let idx = leaf_search(inl, key);
        return Ok((inl[idx], 0));
    }
    let mut blk = BlockNo::new(meta.data.partdir_root_blk);
    let mut pages = 0usize;
    for level in (1..=meta.data.partdir_level as u16).rev() {
        check_interrupts(host)?;
        let node = read_partdir_page(host, rel, blk, level)?;
        pages += 1;
        let PartDirPage::Interior { keys, .. } = node else {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {}: expected interior PDIR node", blk.as_u32()),
                detail: String::new(),
            });
        };
        let idx = int_search(&keys, key);
        blk = BlockNo::new(keys[idx].child_blk);
    }
    let leaf = read_partdir_page(host, rel, blk, 0)?;
    pages += 1;
    let PartDirPage::Leaf { entries, .. } = leaf else {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {}: expected leaf PDIR node", blk.as_u32()),
            detail: String::new(),
        });
    };
    let idx = leaf_search(&entries, key);
    Ok((entries[idx], pages))
}

/// Range-pruned read of partitions overlapping `[qlo, qhi)` (`sift_manifest_read_range`).
/// Uses Block 0 `MINL` inline summary when available (zero extra page reads) unless `force_tree` is true.
pub fn read_range<H: Host>(
    host: &H,
    rel: RelHandle,
    meta: &MetaPage,
    qlo: Option<&BoundBytes>,
    qhi: Option<&BoundBytes>,
    pack_only: bool,
    force_tree: bool,
) -> Result<ManifestRead, SiftError> {
    let mut out = ManifestRead {
        entries: Vec::new(),
        pages_read: 0,
        version: meta.data.manifest_version,
        path_hi: BlockNo::new(0),
    };
    if !force_tree && let Some(inl) = &meta.inline_entries {
        for e in inl {
            if (!pack_only || e.pack_count() > 0) && bound_overlaps(&e.key_lo, &e.key_hi, qlo, qhi)
            {
                out.entries.push(*e);
            }
        }
        return Ok(out);
    }

    let mut visited = HashSet::new();
    collect_range_rec(
        host,
        rel,
        BlockNo::new(meta.data.partdir_root_blk),
        meta.data.partdir_level as u16,
        qlo,
        qhi,
        pack_only,
        &mut visited,
        &mut out,
    )?;
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn collect_range_rec<H: Host>(
    host: &H,
    rel: RelHandle,
    blk: BlockNo,
    level: u16,
    qlo: Option<&BoundBytes>,
    qhi: Option<&BoundBytes>,
    pack_only: bool,
    visited: &mut HashSet<BlockNo>,
    out: &mut ManifestRead,
) -> Result<(), SiftError> {
    check_interrupts(host)?;
    if !visited.insert(blk) {
        return Err(SiftError::CorruptIndex {
            msg: format!("Cycle detected in PartDir at block {}.", blk.as_u32()),
            detail: String::new(),
        });
    }
    if blk.as_u32() > out.path_hi.as_u32() {
        out.path_hi = blk;
    }
    let page = read_partdir_page(host, rel, blk, level)?;
    out.pages_read += 1;

    match page {
        PartDirPage::Leaf { entries, .. } => {
            for (i, e) in entries.iter().enumerate() {
                if i > 0 && bound_cmp(&entries[i - 1].key_lo, &e.key_lo) != Ordering::Less {
                    return Err(SiftError::CorruptIndex {
                        msg: format!(
                            "Block {}: PartDir leaf fences are out of order at entry {i}.",
                            blk.as_u32()
                        ),
                        detail: String::new(),
                    });
                }
                if (!pack_only || e.pack_count() > 0)
                    && bound_overlaps(&e.key_lo, &e.key_hi, qlo, qhi)
                {
                    out.entries.push(*e);
                }
            }
        }
        PartDirPage::Interior { keys, .. } => {
            let n = keys.len();
            for i in 0..n {
                if i > 0 && bound_cmp(&keys[i - 1].key_lo, &keys[i].key_lo) != Ordering::Less {
                    return Err(SiftError::CorruptIndex {
                        msg: format!(
                            "Block {}: PartDir interior fences are out of order at slot {i}.",
                            blk.as_u32()
                        ),
                        detail: String::new(),
                    });
                }
                if pack_only && keys[i].decoded_pack_count() == 0 {
                    continue;
                }
                let child_hi = if i + 1 < n {
                    keys[i + 1].key_lo
                } else {
                    crate::bounds::ZERO_BOUND
                };
                if bound_overlaps(&keys[i].key_lo, &child_hi, qlo, qhi) {
                    collect_range_rec(
                        host,
                        rel,
                        BlockNo::new(keys[i].child_blk),
                        level - 1,
                        qlo,
                        qhi,
                        pack_only,
                        visited,
                        out,
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// Collects every `PDIR` block number in the tree (pre-order) and verifies child
/// fence/time/pack-count summaries against parents.
pub fn collect_all_partdir_blocks<H: Host>(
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

/// Summarizes a leaf's entries into a parent `SiftPartDirKey`.
pub fn summarize_leaf_key(blk: BlockNo, entries: &[SiftPartitionEntry]) -> SiftPartDirKey {
    let mut key = SiftPartDirKey {
        child_blk: blk.as_u32(),
        pack_count: SIFT_PACK_COUNT_BASE,
        key_lo: entries[0].key_lo,
        time0_min: i64::MAX,
        time0_max: i64::MIN,
    };
    let mut pack = 0u32;
    for e in entries {
        if !e.bounds_time0() {
            key.time0_min = i64::MIN;
            key.time0_max = i64::MAX;
        } else if e.time_min[0] <= e.time_max[0] {
            key.time0_min = key.time0_min.min(e.time_min[0]);
            key.time0_max = key.time0_max.max(e.time_max[0]);
        }
        pack = pack
            .saturating_add(e.pack_count())
            .min(SIFT_PACKED_MIN_BATCH);
    }
    key.pack_count = SIFT_PACK_COUNT_BASE + pack;
    key
}

/// Summarizes an interior node's keys into a parent `SiftPartDirKey`.
pub fn summarize_int_key(blk: BlockNo, keys: &[SiftPartDirKey]) -> SiftPartDirKey {
    let mut key = SiftPartDirKey {
        child_blk: blk.as_u32(),
        pack_count: SIFT_PACK_COUNT_BASE,
        key_lo: keys[0].key_lo,
        time0_min: i64::MAX,
        time0_max: i64::MIN,
    };
    let mut pack = 0u32;
    for k in keys {
        if k.time0_min <= k.time0_max {
            key.time0_min = key.time0_min.min(k.time0_min);
            key.time0_max = key.time0_max.max(k.time0_max);
        }
        pack = pack
            .saturating_add(k.decoded_pack_count())
            .min(SIFT_PACKED_MIN_BATCH);
    }
    key.pack_count = SIFT_PACK_COUNT_BASE + pack;
    key
}

/// Result of a CoW `PartDir` write or update.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PartDirWriteResult {
    pub root_blk: BlockNo,
    pub root_level: u32,
    pub new_blocks: Vec<BlockNo>,
    pub retired_blocks: Vec<BlockNo>,
}

/// Builds a balanced multi-level CoW `PartDir` tree (levels `0..=3`) from a complete
/// sorted slice of partition entries. Used on split/merge/rehome or when tree shape changes.
#[allow(clippy::too_many_arguments)]
pub fn build_partdir_tree<H: Host, L: BlockLifecycleHooks>(
    host: &H,
    rel: RelHandle,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    entries: &[SiftPartitionEntry],
    new_version: u64,
    caps: PartDirCaps,
    retired_old: Vec<BlockNo>,
) -> Result<PartDirWriteResult, SiftError> {
    if entries.is_empty() {
        return Err(SiftError::InvalidParam {
            msg: "PartDir cannot be empty".to_owned(),
        });
    }
    let writer = ChainWriter::new(host, rel);
    let mut new_blocks = Vec::new();

    // Level 0: balanced leaf chunks.
    let (mut cur_keys, written) = writer.write_tree_level(
        fsm,
        lifecycle,
        horizons,
        entries,
        caps.leaf_cap,
        BlockOwnerKind::Manifest,
        new_version,
        |img, slice| format_partdir_leaf(img, new_version, slice),
        summarize_leaf_key,
    )?;
    new_blocks.extend(written);

    // Interior levels 1..=3 until a single root node remains.
    let mut level: u16 = 0;
    while cur_keys.len() > 1 {
        level += 1;
        if u32::from(level) > SIFT_PARTDIR_MAX_LEVEL {
            return Err(SiftError::limit(
                format!(
                    "partition directory exceeds maximum height {}",
                    SIFT_PARTDIR_MAX_LEVEL + 1
                ),
                "Merge partitions before adding more.",
            ));
        }
        let (next_keys, written) = writer.write_tree_level(
            fsm,
            lifecycle,
            horizons,
            &cur_keys,
            caps.int_cap,
            BlockOwnerKind::Manifest,
            new_version,
            |img, slice| format_partdir_interior(img, level, new_version, slice),
            summarize_int_key,
        )?;
        new_blocks.extend(written);
        cur_keys = next_keys;
    }

    Ok(PartDirWriteResult {
        root_blk: BlockNo::new(cur_keys[0].child_blk),
        root_level: u32::from(level),
        new_blocks,
        retired_blocks: retired_old,
    })
}

/// CoW path-only update of a single existing partition entry (same partition count & fences).
/// Copies only the `O(height)` pages from root to the target leaf, sharing all sibling subtrees.
#[allow(clippy::too_many_arguments)]
pub fn cow_update_single_entry<H: Host, L: BlockLifecycleHooks>(
    host: &H,
    rel: RelHandle,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    root_blk: BlockNo,
    root_level: u32,
    new_version: u64,
    updated: &SiftPartitionEntry,
) -> Result<PartDirWriteResult, SiftError> {
    // 1. Descend from root to target leaf, recording the path.
    let mut path_nodes: Vec<(BlockNo, u16, Vec<SiftPartDirKey>, usize)> =
        Vec::with_capacity(root_level as usize);
    let mut blk = root_blk;
    for level in (1..=root_level as u16).rev() {
        let PartDirPage::Interior { keys, .. } = read_partdir_page(host, rel, blk, level)? else {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {}: expected interior PDIR node", blk.as_u32()),
                detail: String::new(),
            });
        };
        let idx = int_search(&keys, &updated.key_lo);
        let child = BlockNo::new(keys[idx].child_blk);
        path_nodes.push((blk, level, keys, idx));
        blk = child;
    }
    let PartDirPage::Leaf { mut entries, .. } = read_partdir_page(host, rel, blk, 0)? else {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {}: expected leaf PDIR node", blk.as_u32()),
            detail: String::new(),
        });
    };
    let leaf_idx = leaf_search(&entries, &updated.key_lo);
    if entries[leaf_idx].part_id != updated.part_id || entries[leaf_idx].key_lo != updated.key_lo {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "partition {} not found at expected key_lo during CoW path update",
                updated.part_id
            ),
        });
    }
    entries[leaf_idx] = *updated;

    // 2. Rewrite leaf and interior nodes along the path bottom-up.
    let mut retired = Vec::with_capacity(path_nodes.len() + 1);
    let mut to_write = Vec::with_capacity(path_nodes.len() + 1);

    let new_leaf_ext = fsm.alloc_meta_page(horizons)?;
    let new_leaf_blk = new_leaf_ext.start();
    let mut leaf_img = [0u8; BLCKSZ];
    format_partdir_leaf(&mut leaf_img, new_version, &entries)?;
    let mut child_key = summarize_leaf_key(new_leaf_blk, &entries);
    retired.push(blk);
    to_write.push((new_leaf_ext, leaf_img));

    for (old_blk, level, mut keys, idx) in path_nodes.into_iter().rev() {
        keys[idx] = child_key;
        let new_node_ext = fsm.alloc_meta_page(horizons)?;
        let new_node_blk = new_node_ext.start();
        let mut node_img = [0u8; BLCKSZ];
        format_partdir_interior(&mut node_img, level, new_version, &keys)?;
        child_key = summarize_int_key(new_node_blk, &keys);
        retired.push(old_blk);
        to_write.push((new_node_ext, node_img));
    }

    let writer = ChainWriter::new(host, rel);
    let new_blocks = writer.write_and_promote_pages(
        lifecycle,
        to_write,
        BlockOwnerKind::Manifest,
        new_version,
    )?;
    Ok(PartDirWriteResult {
        root_blk: BlockNo::new(child_key.child_blk),
        root_level,
        new_blocks,
        retired_blocks: retired,
    })
}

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
