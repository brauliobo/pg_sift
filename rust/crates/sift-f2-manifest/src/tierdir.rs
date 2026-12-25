//! CoW B+tree `TierDir` (`TRDR` / `TRDI`, height `<= 4`, 84 refs/leaf, 338 keys/interior)
//! for cold-tiered `.siftpart` descriptors + TTL policy classification & planning.
//!
//! Mirrors `src/core/f2/tier.{h,c}`, `src/core/f2/manifest/tierdir.{h,c}`, and `src/col/f2/ttl.{h,c}`.

use std::collections::HashSet;

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons, xid_is_valid, xid_precedes};
use sift_f2_wire::page::{BLCKSZ, PageReader, SiftPageType};
use sift_host::{BlockNo, BlockOwnerKind, Host, RelHandle, SiftError, check_interrupts};

use crate::io::{
    ChainWriter, decode_fixed_entries, read_checked_page, seal_entry_page, validate_dir_root_count,
};
use crate::le;
use crate::wire::{
    SIFT_PART_EXT_EXPIRED, SIFT_PART_FLAG_ALL_VISIBLE, SIFT_TIER_DELETE_PENDING,
    SIFT_TIER_FLAGS_KNOWN, SIFT_TIER_MAX_REFS, SIFT_TIER_OBJ_V2, SIFT_TIERDIR_CAP,
    SIFT_TIERDIR_HDR_SIZE, SIFT_TIERDIR_INT_CAP, SIFT_TIERDIR_INT_MAGIC, SIFT_TIERDIR_KEY_SIZE,
    SIFT_TIERDIR_MAGIC, SIFT_TIERDIR_TREE_HEIGHT, SIFT_TIERDIR_VERSION, SIFT_TIERREF_SIZE,
    SiftColMetaPageData, SiftPartDesc, SiftTierDirIntPageData, SiftTierDirKey, SiftTierDirPageData,
    SiftTierPartRef, part_has_time,
};

/// Configurable `TierDir` B+tree node capacities (defaults match exact Format 2
/// on-disk capacities: 84 refs/leaf and 338 keys/interior).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TierDirCaps {
    pub leaf_cap: usize,
    pub int_cap: usize,
}

impl Default for TierDirCaps {
    fn default() -> Self {
        Self {
            leaf_cap: SIFT_TIERDIR_CAP,
            int_cap: SIFT_TIERDIR_INT_CAP,
        }
    }
}

impl TierDirCaps {
    pub fn clamped(leaf_cap: usize, int_cap: usize) -> Self {
        Self {
            leaf_cap: leaf_cap.clamp(2, SIFT_TIERDIR_CAP),
            int_cap: int_cap.clamp(2, SIFT_TIERDIR_INT_CAP),
        }
    }
}

/// Decoded `SIFT_PT_TIERDIR` page (leaf `TRDR` or interior `TRDI`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TierDirPage {
    Leaf {
        hdr: SiftTierDirPageData,
        refs: Vec<SiftTierPartRef>,
    },
    Interior {
        hdr: SiftTierDirIntPageData,
        keys: Vec<SiftTierDirKey>,
    },
}

/// Mutation operation applied to the CoW `TierDir` B+tree.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TierOp {
    Set(SiftTierPartRef),
    Drop(u64),
    Expire {
        part_gen: u64,
        now_us: i64,
        grace_us: i64,
    },
}

/// Result of reading the full `TierDir` B+tree.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TierDirRead {
    pub refs: Vec<SiftTierPartRef>,
    pub blocks: Vec<BlockNo>,
    pub pages_read: usize,
}

/// Result of a CoW `TierDir` B+tree update.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TierDirWriteResult {
    pub root_blk: BlockNo,
    pub ntier_parts: u32,
    pub tier_dir_gen: u64,
    pub has_v2: bool,
    pub new_blocks: Vec<BlockNo>,
    pub retired_blocks: Vec<BlockNo>,
}

/// Validates a sorted slice of `SiftTierPartRef` (`sift_tier_refs_check`).
pub fn check_tier_refs(refs: &[SiftTierPartRef]) -> Result<(), SiftError> {
    for (i, r) in refs.iter().enumerate() {
        if r.part_gen == 0 {
            return Err(SiftError::CorruptIndex {
                msg: "Tier ref has zero part_gen.".to_owned(),
                detail: String::new(),
            });
        }
        if (r.flags & !SIFT_TIER_FLAGS_KNOWN) != 0 {
            return Err(SiftError::CorruptIndex {
                msg: format!("Tier ref {} has unknown flags 0x{:x}.", r.part_gen, r.flags),
                detail: String::new(),
            });
        }
        if r.byte_len == 0 || r.header_len == 0 {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Tier ref {} has zero byte_len ({}) or header_len ({}).",
                    r.part_gen, r.byte_len, r.header_len
                ),
                detail: String::new(),
            });
        }
        if i > 0 && refs[i - 1].part_gen >= r.part_gen {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Tier refs out of ascending part_gen order at {}.",
                    r.part_gen
                ),
                detail: String::new(),
            });
        }
    }
    Ok(())
}

/// Formats a sealed `TRDR` leaf page (`sift_tier_page_fill`).
pub fn format_tier_leaf(
    img: &mut [u8; BLCKSZ],
    generation: u64,
    manifest_version: u64,
    refs: &[SiftTierPartRef],
) -> Result<(), SiftError> {
    if refs.is_empty() || refs.len() > SIFT_TIERDIR_CAP {
        return Err(SiftError::InvalidParam {
            msg: format!("TierDir leaf count {} out of bounds", refs.len()),
        });
    }
    check_tier_refs(refs)?;
    let hdr = SiftTierDirPageData {
        magic: SIFT_TIERDIR_MAGIC,
        nentries: refs.len() as u16,
        version: SIFT_TIERDIR_VERSION,
        crc32c: 0,
        next_blk: BlockNo::INVALID.as_u32(),
        manifest_version,
        tier_dir_gen: generation,
    };
    seal_entry_page(
        img,
        SiftPageType::TierDir,
        generation,
        0,
        SIFT_TIERDIR_HDR_SIZE,
        SIFT_TIERREF_SIZE,
        refs,
        true,
        |b| hdr.encode(b),
        |r, b| r.encode(b),
    )
}

/// Formats a sealed `TRDI` interior page (`sift_tier_int_page_fill`).
pub fn format_tier_interior(
    img: &mut [u8; BLCKSZ],
    generation: u64,
    manifest_version: u64,
    level: u16,
    keys: &[SiftTierDirKey],
) -> Result<(), SiftError> {
    if level == 0
        || level > SIFT_TIERDIR_TREE_HEIGHT
        || keys.is_empty()
        || keys.len() > SIFT_TIERDIR_INT_CAP
    {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "TierDir interior level={level} nentries={} invalid",
                keys.len()
            ),
        });
    }
    let total: u32 = keys.iter().try_fold(0u32, |acc, k| {
        acc.checked_add(k.nrefs)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: "TierDir nrefs overflow".to_owned(),
            })
    })?;
    let hdr = SiftTierDirIntPageData {
        magic: SIFT_TIERDIR_INT_MAGIC,
        nentries: keys.len() as u16,
        level,
        crc32c: 0,
        nrefs: total,
        manifest_version,
        tier_dir_gen: generation,
    };
    seal_entry_page(
        img,
        SiftPageType::TierDir,
        generation,
        0,
        SIFT_TIERDIR_HDR_SIZE,
        SIFT_TIERDIR_KEY_SIZE,
        keys,
        true,
        |b| hdr.encode(b),
        |k, b| k.encode(b),
    )
}

/// Reads and validates one `SIFT_PT_TIERDIR` page (`read_tier_page`).
pub fn read_tier_page<H: Host>(
    host: &H,
    rel: RelHandle,
    blk: BlockNo,
    expected_level: Option<u16>,
    max_gen: u64,
    is_root: bool,
    parent: Option<&SiftTierDirKey>,
) -> Result<TierDirPage, SiftError> {
    let page = read_checked_page(
        host,
        rel,
        blk,
        SiftPageType::TierDir,
        0,
        if is_root { max_gen } else { 0 },
        0,
    )?;
    let reader = PageReader::open(&page)?;
    let payload = reader.payload();
    if payload.len() < SIFT_TIERDIR_HDR_SIZE {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {}: tier directory page truncated.", blk.as_u32()),
            detail: String::new(),
        });
    }
    let opaque_gen = reader.opaque().generation;
    let magic = le::u32_at(payload, 0);

    if magic == SIFT_TIERDIR_MAGIC {
        let hdr = SiftTierDirPageData::decode(payload)?;
        if let Some(el) = expected_level
            && el != 0
        {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Block {}: expected interior tier directory level {el}, found leaf.",
                    blk.as_u32()
                ),
                detail: String::new(),
            });
        }
        let n = usize::from(hdr.nentries);
        if hdr.version != SIFT_TIERDIR_VERSION || hdr.next_blk != BlockNo::INVALID.as_u32() {
            return Err(SiftError::corrupt_index(format!(
                "Block {}: invalid tier directory leaf page.",
                blk.as_u32()
            )));
        }
        let refs = decode_tierdir_entries(
            blk,
            "leaf",
            payload,
            opaque_gen,
            hdr.tier_dir_gen,
            max_gen,
            is_root,
            n,
            SIFT_TIERDIR_CAP,
            SIFT_TIERREF_SIZE,
            SiftTierPartRef::decode,
        )?;
        check_tier_refs(&refs)?;
        check_tier_parent_bounds(
            blk,
            "leaf",
            parent,
            n as u32,
            refs[0].part_gen,
            refs[n - 1].part_gen,
        )?;
        Ok(TierDirPage::Leaf { hdr, refs })
    } else if magic == SIFT_TIERDIR_INT_MAGIC {
        let hdr = SiftTierDirIntPageData::decode(payload)?;
        if hdr.level == 0
            || hdr.level > SIFT_TIERDIR_TREE_HEIGHT
            || expected_level.is_some_and(|el| el != hdr.level)
        {
            return Err(SiftError::corrupt_index(format!(
                "Block {}: tier directory interior level {} is invalid.",
                blk.as_u32(),
                hdr.level
            )));
        }
        let n = usize::from(hdr.nentries);
        let keys = decode_tierdir_entries(
            blk,
            "interior",
            payload,
            opaque_gen,
            hdr.tier_dir_gen,
            max_gen,
            is_root,
            n,
            SIFT_TIERDIR_INT_CAP,
            SIFT_TIERDIR_KEY_SIZE,
            SiftTierDirKey::decode,
        )?;
        let mut sum = 0u32;
        for (i, k) in keys.iter().enumerate() {
            if k.nrefs == 0 || k.min_gen > k.max_gen || (i > 0 && keys[i - 1].max_gen >= k.min_gen)
            {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Block {}: tier directory interior keys are out of order.",
                        blk.as_u32()
                    ),
                    detail: String::new(),
                });
            }
            sum = sum
                .checked_add(k.nrefs)
                .ok_or_else(|| SiftError::CorruptIndex {
                    msg: format!("Block {}: tier directory nrefs overflow.", blk.as_u32()),
                    detail: String::new(),
                })?;
        }
        if sum != hdr.nrefs {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Block {}: tier directory interior counts {} refs, children sum to {sum}.",
                    blk.as_u32(),
                    hdr.nrefs
                ),
                detail: String::new(),
            });
        }
        check_tier_parent_bounds(
            blk,
            "interior",
            parent,
            hdr.nrefs,
            keys[0].min_gen,
            keys[n - 1].max_gen,
        )?;
        Ok(TierDirPage::Interior { hdr, keys })
    } else {
        Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {}: unknown tier directory page magic 0x{magic:08x}.",
                blk.as_u32()
            ),
            detail: String::new(),
        })
    }
}

fn tier_gen_valid(opaque_gen: u64, hdr_gen: u64, max_gen: u64, is_root: bool) -> bool {
    hdr_gen != 0
        && opaque_gen == hdr_gen
        && if is_root {
            hdr_gen == max_gen
        } else {
            hdr_gen <= max_gen
        }
}

fn check_tier_parent_bounds(
    blk: BlockNo,
    kind: &str,
    parent: Option<&SiftTierDirKey>,
    nrefs: u32,
    min_gen: u64,
    max_gen: u64,
) -> Result<(), SiftError> {
    if let Some(pk) = parent
        && (nrefs != pk.nrefs || min_gen != pk.min_gen || max_gen != pk.max_gen)
    {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {}: tier directory {kind} does not match parent key bounds.",
                blk.as_u32()
            ),
            detail: String::new(),
        });
    }
    Ok(())
}

/// Reads the entire `TierDir` B+tree in ascending `part_gen` order (`read_tier_tree`).
pub fn read_tier_dir<H: Host>(
    host: &H,
    rel: RelHandle,
    meta: &SiftColMetaPageData,
) -> Result<TierDirRead, SiftError> {
    let root = BlockNo::new(meta.tier_dir_blk);
    if !validate_dir_root_count(
        root,
        meta.ntier_parts,
        SIFT_TIER_MAX_REFS,
        "parts in object storage",
        "tier directory",
    )? {
        return Ok(TierDirRead::default());
    }

    let mut out = TierDirRead {
        refs: Vec::with_capacity(meta.ntier_parts as usize),
        blocks: Vec::new(),
        pages_read: 0,
    };
    let mut visited = HashSet::new();
    walk_tier_rec(
        host,
        rel,
        root,
        None,
        meta.tier_dir_gen,
        true,
        None,
        meta.ntier_parts,
        &mut visited,
        &mut out,
    )?;
    if out.refs.len() != meta.ntier_parts as usize {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "The tier directory holds {} refs, the metapage says {}.",
                out.refs.len(),
                meta.ntier_parts
            ),
            detail: String::new(),
        });
    }
    check_tier_refs(&out.refs)?;
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn walk_tier_rec<H: Host>(
    host: &H,
    rel: RelHandle,
    blk: BlockNo,
    expected_level: Option<u16>,
    max_gen: u64,
    is_root: bool,
    parent: Option<&SiftTierDirKey>,
    limit: u32,
    visited: &mut HashSet<BlockNo>,
    out: &mut TierDirRead,
) -> Result<(), SiftError> {
    check_interrupts(host)?;
    if !visited.insert(blk) {
        return Err(SiftError::CorruptIndex {
            msg: format!("Cycle detected in TierDir at block {}.", blk.as_u32()),
            detail: String::new(),
        });
    }
    let page = read_tier_page(host, rel, blk, expected_level, max_gen, is_root, parent)?;
    out.pages_read += 1;
    out.blocks.push(blk);

    match page {
        TierDirPage::Leaf { refs, .. } => {
            if out.refs.len() + refs.len() > limit as usize {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Block {}: the tier directory holds more refs than the metapage counts ({limit}).",
                        blk.as_u32()
                    ),
                    detail: String::new(),
                });
            }
            out.refs.extend_from_slice(&refs);
        }
        TierDirPage::Interior { hdr, keys } => {
            for k in &keys {
                walk_tier_rec(
                    host,
                    rel,
                    BlockNo::new(k.child_blk),
                    Some(hdr.level - 1),
                    hdr.tier_dir_gen,
                    false,
                    Some(k),
                    limit,
                    visited,
                    out,
                )?;
            }
        }
    }
    Ok(())
}

/// O(log N) point lookup of `part_gen` in the `TierDir` CoW B+tree (`sift_manifest_find_tier`).
pub fn find_tier<H: Host>(
    host: &H,
    rel: RelHandle,
    meta: &SiftColMetaPageData,
    part_gen: u64,
) -> Result<(Option<SiftTierPartRef>, usize), SiftError> {
    let root = BlockNo::new(meta.tier_dir_blk);
    if !root.is_valid() || meta.ntier_parts == 0 {
        return Ok((None, 0));
    }
    let mut blk = root;
    let mut expected_level: Option<u16> = None;
    let mut max_gen = meta.tier_dir_gen;
    let mut is_root = true;
    let mut parent: Option<SiftTierDirKey> = None;
    let mut pages_read = 0usize;

    loop {
        check_interrupts(host)?;
        let page = read_tier_page(
            host,
            rel,
            blk,
            expected_level,
            max_gen,
            is_root,
            parent.as_ref(),
        )?;
        pages_read += 1;
        match page {
            TierDirPage::Leaf { refs, .. } => {
                let found = refs
                    .binary_search_by_key(&part_gen, |r| r.part_gen)
                    .ok()
                    .map(|idx| refs[idx]);
                return Ok((found, pages_read));
            }
            TierDirPage::Interior { hdr, keys } => {
                // Binary search for child containing part_gen in [min_gen..=max_gen].
                let idx = keys.partition_point(|k| k.max_gen < part_gen);
                if idx >= keys.len() || part_gen < keys[idx].min_gen {
                    return Ok((None, pages_read));
                }
                let child = keys[idx];
                blk = BlockNo::new(child.child_blk);
                expected_level = Some(hdr.level - 1);
                max_gen = hdr.tier_dir_gen;
                is_root = false;
                parent = Some(child);
            }
        }
    }
}

/// O(K log N) batch lookup of `part_gens` in `TierDir`.
pub fn find_tier_batch<H: Host>(
    host: &H,
    rel: RelHandle,
    meta: &SiftColMetaPageData,
    part_gens: &[u64],
) -> Result<(Vec<Option<SiftTierPartRef>>, usize), SiftError> {
    let mut results = Vec::with_capacity(part_gens.len());
    let mut total_pages = 0usize;
    for &part_gen in part_gens {
        let (found, pages) = find_tier(host, rel, meta, part_gen)?;
        total_pages += pages;
        results.push(found);
    }
    Ok((results, total_pages))
}

/// Applies a batch of [`TierOp`]s to the `TierDir` CoW B+tree, building new
/// balanced CoW pages and returning retired old blocks (supports height 0..=4).
#[allow(clippy::too_many_arguments)]
pub fn apply_tier_ops<H: Host, L: BlockLifecycleHooks>(
    host: &H,
    rel: RelHandle,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    meta: &SiftColMetaPageData,
    ops: &[TierOp],
    new_gen: u64,
    new_version: u64,
    caps: TierDirCaps,
) -> Result<TierDirWriteResult, SiftError> {
    let cur = read_tier_dir(host, rel, meta)?;
    let mut map: std::collections::BTreeMap<u64, SiftTierPartRef> =
        cur.refs.into_iter().map(|r| (r.part_gen, r)).collect();

    let mut has_v2 = false;
    for &op in ops {
        match op {
            TierOp::Set(r) => {
                if (r.flags & SIFT_TIER_OBJ_V2) != 0 {
                    has_v2 = true;
                }
                map.insert(r.part_gen, r);
            }
            TierOp::Drop(part_gen) => {
                map.remove(&part_gen);
            }
            TierOp::Expire {
                part_gen,
                now_us,
                grace_us,
            } => {
                if let Some(existing) = map.get_mut(&part_gen) {
                    *existing = expire_tier_ref(existing, now_us, grace_us);
                }
            }
        }
    }

    let refs: Vec<SiftTierPartRef> = map.into_values().collect();
    if refs.iter().any(|r| (r.flags & SIFT_TIER_OBJ_V2) != 0) {
        has_v2 = true;
    }
    if refs.is_empty() {
        return Ok(TierDirWriteResult {
            root_blk: BlockNo::INVALID,
            ntier_parts: 0,
            tier_dir_gen: 0,
            has_v2: false,
            new_blocks: Vec::new(),
            retired_blocks: cur.blocks,
        });
    }
    check_tier_refs(&refs)?;

    let writer = ChainWriter::new(host, rel);
    let mut new_blocks = Vec::new();

    // Level 0 leaves.
    let (mut cur_keys, written) = writer.write_tree_level(
        fsm,
        lifecycle,
        horizons,
        &refs,
        caps.leaf_cap,
        BlockOwnerKind::Manifest,
        new_gen,
        |img, slice| format_tier_leaf(img, new_gen, new_version, slice),
        |blk, slice| SiftTierDirKey {
            min_gen: slice[0].part_gen,
            max_gen: slice[slice.len() - 1].part_gen,
            child_blk: blk.as_u32(),
            nrefs: slice.len() as u32,
        },
    )?;
    new_blocks.extend(written);

    // Interior levels 1..=SIFT_TIERDIR_TREE_HEIGHT.
    let mut level: u16 = 0;
    while cur_keys.len() > 1 {
        level += 1;
        if level > SIFT_TIERDIR_TREE_HEIGHT {
            return Err(SiftError::limit(
                "TierDir B+tree exceeds maximum height 4",
                "Reduce tiered part count via compaction.",
            ));
        }
        let (next_keys, written) = writer.write_tree_level(
            fsm,
            lifecycle,
            horizons,
            &cur_keys,
            caps.int_cap,
            BlockOwnerKind::Manifest,
            new_gen,
            |img, slice| format_tier_interior(img, new_gen, new_version, level, slice),
            |blk, slice| SiftTierDirKey {
                min_gen: slice[0].min_gen,
                max_gen: slice[slice.len() - 1].max_gen,
                child_blk: blk.as_u32(),
                nrefs: slice.iter().map(|k| k.nrefs).sum(),
            },
        )?;
        new_blocks.extend(written);
        cur_keys = next_keys;
    }

    Ok(TierDirWriteResult {
        root_blk: BlockNo::new(cur_keys[0].child_blk),
        ntier_parts: refs.len() as u32,
        tier_dir_gen: new_gen,
        has_v2,
        new_blocks,
        retired_blocks: cur.blocks,
    })
}

// ---------------------------------------------------------------------------
// TTL Policy Classification & Planning (`src/col/f2/ttl.{h,c}`)
// ---------------------------------------------------------------------------

/// Retention verdict for one part against a TTL cutoff (`SiftTtlVerdict`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TtlVerdict {
    Keep,
    Partial,
    Expired,
    NoBounds,
}

/// TTL maintenance plan produced by [`plan_ttl`] (`SiftTtlPlan`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TtlPlan {
    pub drop_gens: Vec<u64>,
    pub mark_gens: Vec<u64>,
    pub unmark_gens: Vec<u64>,
    pub npartial: usize,
    pub nkeep: usize,
}

/// Marks a tiered ref as delete-pending with grace deadline (`sift_tier_ref_expire`).
#[inline]
pub const fn expire_tier_ref(
    ref_: &SiftTierPartRef,
    now_us: i64,
    grace_us: i64,
) -> SiftTierPartRef {
    let mut out = *ref_;
    out.flags |= SIFT_TIER_DELETE_PENDING;
    out.expires_at = now_us.saturating_add(grace_us);
    out
}

/// Classifies `d` against `cutoff` on time column `slot` (`0` or `1`) (`sift_ttl_classify`).
pub const fn classify_ttl(d: &SiftPartDesc, slot: usize, cutoff: i64) -> TtlVerdict {
    if slot >= 2 || !part_has_time(d, slot) {
        return TtlVerdict::NoBounds;
    }
    if d.time_max[slot] < cutoff {
        TtlVerdict::Expired
    } else if d.time_min[slot] >= cutoff {
        TtlVerdict::Keep
    } else {
        TtlVerdict::Partial
    }
}

/// Returns `true` when `d`'s inserters are settled before `horizon`.
#[inline]
pub const fn part_is_settled(d: &SiftPartDesc, horizon: u64) -> bool {
    let all_vis = (d.flags & (SIFT_PART_FLAG_ALL_VISIBLE as u16)) != 0;
    all_vis || !xid_is_valid(d.max_xid) || xid_precedes(d.max_xid, horizon)
}

/// Builds a TTL drop/mark/unmark plan over `parts` (`sift_ttl_plan`).
pub fn plan_ttl(parts: &[SiftPartDesc], slot: usize, cutoff: i64, horizon: u64) -> TtlPlan {
    let mut plan = TtlPlan::default();
    for p in parts {
        let was_marked = (p.ext_flags & SIFT_PART_EXT_EXPIRED) != 0;
        match classify_ttl(p, slot, cutoff) {
            TtlVerdict::Expired => {
                if part_is_settled(p, horizon) {
                    plan.drop_gens.push(p.part_gen);
                } else if !was_marked {
                    plan.mark_gens.push(p.part_gen);
                }
            }
            TtlVerdict::Partial => {
                plan.npartial += 1;
                if was_marked {
                    plan.unmark_gens.push(p.part_gen);
                }
            }
            TtlVerdict::Keep | TtlVerdict::NoBounds => {
                plan.nkeep += 1;
                if was_marked {
                    plan.unmark_gens.push(p.part_gen);
                }
            }
        }
    }
    plan
}

/// Returns `part_gen`s of settled partial parts that cross `cutoff` (`sift_ttl_cut_gens`).
pub fn ttl_cut_gens(parts: &[SiftPartDesc], slot: usize, cutoff: i64, horizon: u64) -> Vec<u64> {
    parts
        .iter()
        .filter(|p| {
            classify_ttl(p, slot, cutoff) == TtlVerdict::Partial && part_is_settled(p, horizon)
        })
        .map(|p| p.part_gen)
        .collect()
}

/// Returns `part_gen`s of delete-pending tiered refs whose grace period has elapsed (`sift_ttl_due_deletes`).
pub fn ttl_due_deletes(refs: &[SiftTierPartRef], now_us: i64) -> Vec<u64> {
    refs.iter()
        .filter(|r| (r.flags & SIFT_TIER_DELETE_PENDING) != 0 && r.expires_at <= now_us)
        .map(|r| r.part_gen)
        .collect()
}

/// Computes remote-part delete grace period in microseconds (`sift_tier_grace_us`).
#[inline]
pub const fn tier_grace_us(max_standby_streaming_delay_ms: i32) -> i64 {
    let day = crate::wire::SIFT_TIER_DELETE_GRACE_US * 24;
    if max_standby_streaming_delay_ms < 0 {
        day * 7
    } else {
        let delay_us = (max_standby_streaming_delay_ms as i64) * 1000;
        if delay_us > day { delay_us } else { day }
    }
}

/// Binary searches interior `TierDir` keys for the last key with `min_gen <= pgen`.
pub fn tier_int_route(keys: &[SiftTierDirKey], pgen: u64) -> usize {
    let mut lo = 0usize;
    let mut hi = keys.len();
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if keys[mid].min_gen <= pgen {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Merges sorted `(part_gen, is_drop, tref)` operations into a leaf's sorted refs,
/// returning `(merged_refs, changed)` (`manifest_tierdir.rs:merge_leaf_ops`).
pub fn merge_tier_leaf_ops(
    refs: &[SiftTierPartRef],
    ops: &[(u64, bool, SiftTierPartRef)],
) -> (Vec<SiftTierPartRef>, bool) {
    let mut dst = Vec::with_capacity(refs.len() + ops.len());
    let mut ci = 0usize;
    let mut oi = 0usize;
    while ci < refs.len() || oi < ops.len() {
        if oi == ops.len() || (ci < refs.len() && refs[ci].part_gen < ops[oi].0) {
            dst.push(refs[ci]);
            ci += 1;
        } else if ci < refs.len() && refs[ci].part_gen == ops[oi].0 {
            if !ops[oi].1 {
                dst.push(ops[oi].2);
            }
            ci += 1;
            oi += 1;
        } else {
            dst.push(ops[oi].2);
            oi += 1;
        }
    }
    let changed = dst.as_slice() != refs;
    (dst, changed)
}

/// Updates Block 0 `compat_flags` and `format_minor` for tiered part presence (`sift_mf_apply_tier`).
#[inline]
pub fn apply_tier_compat_flags(
    compat_flags: &mut u64,
    format_minor: &mut u16,
    ntier: u32,
    has_v2: bool,
) {
    use sift_f2_wire::caps::{
        SIFT_COMPAT_REMOTE_PARTS, SIFT_F2_FMT_2_4, SIFT_F24_REMOTE_OBJECT_V2,
    };
    if ntier > 0 {
        *compat_flags |= SIFT_COMPAT_REMOTE_PARTS;
        if has_v2 {
            *compat_flags |= SIFT_F24_REMOTE_OBJECT_V2;
            if *format_minor < SIFT_F2_FMT_2_4 {
                *format_minor = SIFT_F2_FMT_2_4;
            }
        }
    } else {
        *compat_flags &= !(SIFT_COMPAT_REMOTE_PARTS | SIFT_F24_REMOTE_OBJECT_V2);
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_tierdir_entries<T>(
    blk: BlockNo,
    kind: &str,
    payload: &[u8],
    opaque_gen: u64,
    dir_gen: u64,
    max_gen: u64,
    is_root: bool,
    n: usize,
    cap: usize,
    stride: usize,
    decode: impl Fn(&[u8]) -> Result<T, SiftError>,
) -> Result<Vec<T>, SiftError> {
    if !tier_gen_valid(opaque_gen, dir_gen, max_gen, is_root)
        || n == 0
        || n > cap
        || payload.len() != SIFT_TIERDIR_HDR_SIZE + n * stride
    {
        return Err(SiftError::corrupt_index(format!(
            "Block {}: invalid tier directory {kind} page.",
            blk.as_u32()
        )));
    }
    decode_fixed_entries(payload, SIFT_TIERDIR_HDR_SIZE, stride, n, decode)
}
