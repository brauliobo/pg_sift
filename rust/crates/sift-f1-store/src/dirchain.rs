#![forbid(unsafe_code)]

//! Format 1 copy-on-write 1–3 level chained directory (`dir_substrate`).
//!
//! Mirrors `src/core/f1/dirchain/{dirchain.c,dirchain.h,memo.c}`:
//! - Flat directory on Block 1 up to `SIFT_DIR_FLAT_MAX` (128) entries.
//! - Once chained (`SIFT_DIR_CHAINED` in Block 1's `reserved` field), Block 1
//!   stores `version`, `nsegs = 0`, `reserved = SIFT_DIR_CHAINED`, and the 4-byte
//!   root `BlockNo` in place of `segs[0]`.
//! - Supports level-1 (`root -> leaves`) and level-2 (`root -> interior -> leaves`)
//!   trees holding up to `SIFT_DIR_WIDE_MAX` (32,768) entries.
//! - Partition lineage uniqueness validation and key-range pruned reads (`read_range`).
//! - `ChainBelowMode` (`Strict`, `Fallback`, `Defer`) for online shrink placement.

use sift_abi::format::SIFT_BOUND_BYTES;
use std::collections::{HashMap, HashSet};

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{
    BlockNo, ExtentRange, Host, MAX_GENERIC_XLOG_PAGES, RelHandle, SiftError, SiftPageValidator,
    XlogGuard, init_sift_page, set_page_used,
};

use crate::wire::{
    SIFT_CHAIN_LEAF_CAP, SIFT_CHAIN_LEAF_HDR_SIZE, SIFT_CHAIN_LEVELS_MAX, SIFT_CHAIN_REF_SIZE,
    SIFT_CHAIN_ROOT_CAP, SIFT_CHAIN_ROOT_HDR_SIZE, SIFT_DIR_CHAINED, SIFT_DIR_FLAT_MAX,
    SIFT_DIR_HDR_SIZE, SIFT_DIR_WIDE_MAX, SIFT_SEG_ENTRY_SIZE, SiftBound, SiftChainRef,
    SiftKeyRange, SiftPageType, SiftSegEntry, WireCursor, check_f1_page, corrupt_index,
    page_data_mut, page_payload, range_span,
};

/// Behavior when reusable free blocks below `chain_below` cannot hold a new chain.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum ChainBelowMode {
    #[default]
    Strict,
    Fallback,
    Defer,
}

/// Decoded Block 1 directory header (`SiftDirectoryData`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Block1Directory {
    Flat {
        version: u32,
        segs: Vec<SiftSegEntry>,
    },
    Chained {
        version: u32,
        root: BlockNo,
    },
}

impl Block1Directory {
    pub fn version(&self) -> u32 {
        match *self {
            Self::Flat { version, .. } | Self::Chained { version, .. } => version,
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        match self {
            Self::Flat { version, segs } => {
                if segs.len() > SIFT_DIR_FLAT_MAX {
                    return Err(SiftError::limit(
                        format!(
                            "flat directory holds {} entries (max {SIFT_DIR_FLAT_MAX})",
                            segs.len()
                        ),
                        "Promote directory to chained mode.",
                    ));
                }
                let mut out =
                    Vec::with_capacity(SIFT_DIR_HDR_SIZE + segs.len() * SIFT_SEG_ENTRY_SIZE);
                out.extend_from_slice(&version.to_le_bytes());
                out.extend_from_slice(&(segs.len() as u16).to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                for s in segs {
                    s.encode(&mut out);
                }
                Ok(out)
            }
            Self::Chained { version, root } => {
                let mut out = Vec::with_capacity(SIFT_DIR_HDR_SIZE + 4);
                out.extend_from_slice(&version.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&SIFT_DIR_CHAINED.to_le_bytes());
                out.extend_from_slice(&root.as_u32().to_le_bytes());
                Ok(out)
            }
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < SIFT_DIR_HDR_SIZE {
            return Err(corrupt_index("Block 1 directory truncated"));
        }
        let mut c = WireCursor::new(bytes);
        let version = c.read_u32()?;
        let nsegs = c.read_u16()? as usize;
        let reserved = c.read_u16()?;
        if (reserved & SIFT_DIR_CHAINED) != 0 {
            if nsegs != 0 || c.remaining() < 4 {
                return Err(corrupt_index("chained Block 1 directory malformed"));
            }
            let root = BlockNo::new(c.read_u32()?);
            if !root.is_valid() {
                return Err(corrupt_index("chained Block 1 has invalid root block"));
            }
            return Ok(Self::Chained { version, root });
        }
        if reserved != 0 || nsegs > SIFT_DIR_FLAT_MAX {
            return Err(corrupt_index(format!(
                "flat directory invalid reserved={reserved} nsegs={nsegs}"
            )));
        }
        let expected = SIFT_DIR_HDR_SIZE + nsegs * SIFT_SEG_ENTRY_SIZE;
        if bytes.len() != expected {
            return Err(corrupt_index(format!(
                "flat directory length {} != expected {expected}",
                bytes.len()
            )));
        }
        let segs = decode_entry_vec(&mut c, nsegs, SiftSegEntry::decode)?;
        Ok(Self::Flat { version, segs })
    }

    pub fn write_to_page(&self, page: &mut [u8; SIFT_RS_BLCKSZ]) -> Result<(), SiftError> {
        write_encoded_page(page, SiftPageType::Directory, 0, &self.encode()?)
    }
}

fn write_encoded_page(
    page: &mut [u8; SIFT_RS_BLCKSZ],
    page_type: SiftPageType,
    version: u64,
    bytes: &[u8],
) -> Result<(), SiftError> {
    init_sift_page(page, page_type as u16, 0, 0, version);
    page_data_mut(page)[..bytes.len()].copy_from_slice(bytes);
    set_page_used(page, bytes.len() as u16)
}

fn decode_entry_vec<T>(
    c: &mut WireCursor<'_>,
    count: usize,
    decode: fn(&mut WireCursor<'_>) -> Result<T, SiftError>,
) -> Result<Vec<T>, SiftError> {
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(decode(c)?);
    }
    Ok(out)
}

fn encode_u32_hdr_entries<T>(
    cap: usize,
    items: &[T],
    entry_size: usize,
    hdr: &[u32],
    encode_item: fn(&T, &mut Vec<u8>),
    limit_msg: impl FnOnce(usize) -> String,
    limit_hint: &str,
) -> Result<Vec<u8>, SiftError> {
    if items.len() > cap {
        return Err(SiftError::limit(limit_msg(items.len()), limit_hint));
    }
    let mut out = Vec::with_capacity(hdr.len() * 4 + items.len() * entry_size);
    for &word in hdr {
        out.extend_from_slice(&word.to_le_bytes());
    }
    for item in items {
        encode_item(item, &mut out);
    }
    Ok(out)
}

/// Decoded `SIFT_PT_DIRROOT` page (`SiftChainRootData`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChainRootPage {
    pub nsegs: u32,
    pub level: u32,
    pub refs: Vec<SiftChainRef>,
}

impl ChainRootPage {
    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        if self.level == 0 || self.level > SIFT_CHAIN_LEVELS_MAX {
            return Err(corrupt_index(format!(
                "invalid dirchain level {}",
                self.level
            )));
        }
        encode_u32_hdr_entries(
            SIFT_CHAIN_ROOT_CAP,
            &self.refs,
            SIFT_CHAIN_REF_SIZE,
            &[self.refs.len() as u32, self.nsegs, self.level, 0],
            SiftChainRef::encode,
            |n| format!("dirchain root has {n} refs (max {SIFT_CHAIN_ROOT_CAP})"),
            "Split references across interior level-2 nodes.",
        )
    }

    pub fn decode(
        bytes: &[u8],
        expected_level: Option<u32>,
        empty_ok: bool,
    ) -> Result<Self, SiftError> {
        if bytes.len() < SIFT_CHAIN_ROOT_HDR_SIZE {
            return Err(corrupt_index("dirchain root page truncated"));
        }
        let mut c = WireCursor::new(bytes);
        let nrefs = c.read_u32()? as usize;
        let nsegs = c.read_u32()?;
        let level = c.read_u32()?;
        let reserved = c.read_u32()?;
        if reserved != 0
            || level == 0
            || level > SIFT_CHAIN_LEVELS_MAX
            || expected_level.is_some_and(|exp| exp != level)
            || (nrefs == 0 && !empty_ok)
            || nrefs > SIFT_CHAIN_ROOT_CAP
            || nsegs as usize > SIFT_DIR_WIDE_MAX
            || bytes.len() != SIFT_CHAIN_ROOT_HDR_SIZE + nrefs * SIFT_CHAIN_REF_SIZE
        {
            return Err(corrupt_index(format!(
                "corrupt dirchain root (level={level}, nrefs={nrefs}, nsegs={nsegs}, bytes={})",
                bytes.len()
            )));
        }
        let refs = decode_entry_vec(&mut c, nrefs, SiftChainRef::decode)?;
        Ok(Self { nsegs, level, refs })
    }

    pub fn write_to_page(
        &self,
        page: &mut [u8; SIFT_RS_BLCKSZ],
        version: u64,
    ) -> Result<(), SiftError> {
        write_encoded_page(page, SiftPageType::DirRoot, version, &self.encode()?)
    }
}

/// Decoded `SIFT_PT_DIRLEAF` page (`SiftChainLeafData`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChainLeafPage {
    pub segs: Vec<SiftSegEntry>,
}

impl ChainLeafPage {
    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        encode_u32_hdr_entries(
            SIFT_CHAIN_LEAF_CAP,
            &self.segs,
            SIFT_SEG_ENTRY_SIZE,
            &[self.segs.len() as u32, 0],
            SiftSegEntry::encode,
            |n| format!("dirchain leaf has {n} entries (max {SIFT_CHAIN_LEAF_CAP})"),
            "Split entries across multiple leaf pages.",
        )
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < SIFT_CHAIN_LEAF_HDR_SIZE {
            return Err(corrupt_index("dirchain leaf page truncated"));
        }
        let mut c = WireCursor::new(bytes);
        let n = c.read_u32()? as usize;
        let reserved = c.read_u32()?;
        if reserved != 0
            || n > SIFT_CHAIN_LEAF_CAP
            || bytes.len() != SIFT_CHAIN_LEAF_HDR_SIZE + n * SIFT_SEG_ENTRY_SIZE
        {
            return Err(corrupt_index(format!(
                "corrupt dirchain leaf (n={n}, bytes={})",
                bytes.len()
            )));
        }
        let segs = decode_entry_vec(&mut c, n, SiftSegEntry::decode)?;
        Ok(Self { segs })
    }

    pub fn write_to_page(
        &self,
        page: &mut [u8; SIFT_RS_BLCKSZ],
        version: u64,
    ) -> Result<(), SiftError> {
        write_encoded_page(page, SiftPageType::DirLeaf, version, &self.encode()?)
    }
}

/// Partition descriptor in directory order (`SiftDirPart`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DirPart {
    pub lineage: u64,
    pub first: u32,
    pub n: u32,
    pub lo: [u8; SIFT_BOUND_BYTES],
}

/// Interior node descriptor (`SiftDirInner`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DirInner {
    pub chain_ref: SiftChainRef,
    pub leaf0: u32,
}

/// Full parsed chain metadata (`SiftDirChain`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DirChain {
    pub root: BlockNo,
    pub nall: u32,
    pub level: u32,
    pub inner: Vec<DirInner>,
    pub leaves: Vec<SiftChainRef>,
    /// All physical blocks occupied by this chain (root first, deduplicated).
    pub blocks: Vec<BlockNo>,
}

impl DirChain {
    /// Extracts [`DirPart`] descriptors in directory order.
    pub fn parts(&self) -> Vec<DirPart> {
        let mut out = Vec::with_capacity(self.leaves.len());
        let mut first = 0u32;
        for r in &self.leaves {
            out.push(DirPart {
                lineage: r.lineage,
                first,
                n: u32::from(r.n),
                lo: r.lo,
            });
            first += u32::from(r.n);
        }
        out
    }
}

/// Per-backend chain memo cache (`DirChainMemo` in `src/core/f1/dirchain/memo.c`).
#[derive(Clone, Debug, Default)]
pub struct DirChainMemo {
    version: u64,
    root: BlockNo,
    segs: Vec<SiftSegEntry>,
    chain: DirChain,
    valid: bool,
}

impl DirChainMemo {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn invalidate(&mut self) {
        self.valid = false;
        self.segs.clear();
        self.chain = DirChain::default();
    }

    pub fn get(&self, root: BlockNo, version: u64) -> Option<(&[SiftSegEntry], &DirChain)> {
        if self.valid && self.root == root && self.version == version {
            Some((&self.segs, &self.chain))
        } else {
            None
        }
    }

    pub fn put(&mut self, root: BlockNo, version: u64, segs: Vec<SiftSegEntry>, chain: DirChain) {
        self.root = root;
        self.version = version;
        self.segs = segs;
        self.chain = chain;
        self.valid = true;
    }
}

/// Capacity overrides for testing multi-level chains with small entry counts.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ChainCaps {
    pub flat_max: usize,
    pub leaf_cap: usize,
    pub root_cap: usize,
}

impl Default for ChainCaps {
    fn default() -> Self {
        Self {
            flat_max: SIFT_DIR_FLAT_MAX,
            leaf_cap: SIFT_CHAIN_LEAF_CAP,
            root_cap: SIFT_CHAIN_ROOT_CAP,
        }
    }
}

fn bound_is_zero(lo: &[u8; SIFT_BOUND_BYTES]) -> bool {
    lo.iter().all(|&b| b == 0)
}

fn unpack_ref_bounds(refs: &[SiftChainRef]) -> Result<Vec<SiftBound>, SiftError> {
    let mut out = Vec::with_capacity(refs.len());
    for (i, r) in refs.iter().enumerate() {
        let b = SiftBound::unpack(&r.lo)
            .ok_or_else(|| corrupt_index(format!("directory reference {i} has malformed bound")))?;
        out.push(b);
    }
    Ok(out)
}

/// Reads an entire chained directory (or only the partitions matching `keys`).
pub fn dirchain_read<H: Host>(
    host: &H,
    rel: RelHandle,
    root: BlockNo,
    version: u64,
    keys: Option<&SiftKeyRange>,
) -> Result<(Vec<SiftSegEntry>, DirChain), SiftError> {
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(rel, root.as_u32(), &mut raw)?;
    let _ = check_f1_page(root, &raw, SiftPageType::DirRoot, version)?;
    let root_page = ChainRootPage::decode(page_payload(&raw)?, None, true)?;
    if root_page.level > 1 && root_page.refs.is_empty() {
        return Err(corrupt_index("level-2 dirchain root cannot be empty"));
    }

    let mut chain = DirChain {
        root,
        nall: root_page.nsegs,
        level: root_page.level,
        inner: Vec::new(),
        leaves: Vec::new(),
        blocks: vec![root],
    };

    let leaf_refs: Vec<SiftChainRef> = if root_page.level == 1 {
        let sum: u64 = root_page.refs.iter().map(|r| u64::from(r.n)).sum();
        if sum != u64::from(root_page.nsegs) {
            return Err(corrupt_index(format!(
                "dirchain root {} says {} entries, refs sum to {sum}",
                root.as_u32(),
                root_page.nsegs
            )));
        }
        root_page.refs
    } else {
        let sum: u64 = root_page.refs.iter().map(|r| u64::from(r.n)).sum();
        if sum != u64::from(root_page.nsegs) {
            return Err(corrupt_index(format!(
                "level-2 dirchain root {} says {} entries, interior refs sum to {sum}",
                root.as_u32(),
                root_page.nsegs
            )));
        }
        let z = root_page
            .refs
            .iter()
            .take_while(|r| bound_is_zero(&r.lo))
            .count();
        let (pages_from, pages_to) = if let Some(kr) = keys {
            let bounds = unpack_ref_bounds(&root_page.refs[z..])?;
            let (f, t) = range_span(&bounds, &kr.keys, kr.shared);
            (z + f, z + t)
        } else {
            (0, root_page.refs.len())
        };

        let mut collected = Vec::new();
        for (idx, inner_ref) in root_page.refs.iter().enumerate() {
            if idx >= z && (idx < pages_from || idx >= pages_to) {
                continue;
            }
            if inner_ref.lineage != 0 {
                return Err(corrupt_index(format!(
                    "dirchain interior ref {idx} has non-zero lineage {}",
                    inner_ref.lineage
                )));
            }
            let inner_blk = BlockNo::new(inner_ref.blk);
            host.read_page(rel, inner_blk.as_u32(), &mut raw)?;
            let _ = check_f1_page(inner_blk, &raw, SiftPageType::DirRoot, inner_ref.generation)?;
            let ir = ChainRootPage::decode(page_payload(&raw)?, Some(1), false)?;
            let below: u64 = ir.refs.iter().map(|r| u64::from(r.n)).sum();
            if below != u64::from(ir.nsegs) || ir.nsegs != u32::from(inner_ref.n) {
                return Err(corrupt_index(format!(
                    "interior node {} entry count mismatch",
                    inner_blk.as_u32()
                )));
            }
            chain.blocks.push(inner_blk);
            chain.inner.push(DirInner {
                chain_ref: *inner_ref,
                leaf0: collected.len() as u32,
            });
            collected.extend_from_slice(&ir.refs);
        }
        collected
    };

    // Validate partition ordering and lineage uniqueness.
    let mut seen_lineages = HashSet::new();
    let mut in_partitions = false;
    let mut prev_bound: Option<SiftBound> = None;
    let mut part_start = leaf_refs.len();
    for (i, r) in leaf_refs.iter().enumerate() {
        if r.lineage == 0 {
            if in_partitions || !bound_is_zero(&r.lo) {
                return Err(corrupt_index(format!(
                    "non-partition leaf ref {i} appears after partitions or has non-zero bound"
                )));
            }
        } else {
            if !in_partitions {
                in_partitions = true;
                part_start = i;
            }
            if !seen_lineages.insert(r.lineage) {
                return Err(corrupt_index(format!(
                    "dirchain root {} lists duplicate lineage {}",
                    root.as_u32(),
                    r.lineage
                )));
            }
            let b = SiftBound::unpack(&r.lo)
                .ok_or_else(|| corrupt_index(format!("leaf ref {i} has malformed bound")))?;
            if let Some(prev) = prev_bound
                && b < prev
            {
                return Err(corrupt_index(format!(
                    "partition bounds out of order at leaf ref {i}"
                )));
            }
            prev_bound = Some(b);
        }
    }

    // Apply key-range pruning to partition leaves while always keeping non-partition leaves.
    let (part_from, part_to) = if let Some(kr) = keys {
        let part_bounds = unpack_ref_bounds(&leaf_refs[part_start..])?;
        let (f, t) = range_span(&part_bounds, &kr.keys, kr.shared);
        (part_start + f, part_start + t)
    } else {
        (part_start, leaf_refs.len())
    };

    let mut segs = Vec::new();
    let mut leaf_cache: HashMap<u32, ChainLeafPage> = HashMap::new();
    let mut seen_blocks: HashSet<u32> = chain.blocks.iter().map(|b| b.as_u32()).collect();

    for (i, r) in leaf_refs.iter().enumerate() {
        if i >= part_start && (i < part_from || i >= part_to) {
            continue;
        }
        let leaf_blk = BlockNo::new(r.blk);
        let leaf = if let Some(cached) = leaf_cache.get(&r.blk) {
            cached
        } else {
            host.read_page(rel, r.blk, &mut raw)?;
            let _ = check_f1_page(leaf_blk, &raw, SiftPageType::DirLeaf, r.generation)?;
            let decoded = ChainLeafPage::decode(page_payload(&raw)?)?;
            if seen_blocks.insert(r.blk) {
                chain.blocks.push(leaf_blk);
            }
            leaf_cache.insert(r.blk, decoded);
            &leaf_cache[&r.blk]
        };
        let at = usize::from(r.at);
        let cnt = usize::from(r.n);
        if at + cnt > leaf.segs.len() {
            return Err(corrupt_index(format!(
                "dirchain leaf {} slice {at}..{} exceeds leaf entry count {}",
                r.blk,
                at + cnt,
                leaf.segs.len()
            )));
        }
        segs.extend_from_slice(&leaf.segs[at..at + cnt]);
        chain.leaves.push(*r);
    }

    Ok((segs, chain))
}

/// Output of a copy-on-write [`dirchain_write`] operation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirChainWriteResult {
    pub root: BlockNo,
    pub new_blocks: Vec<BlockNo>,
    pub retired_blocks: Vec<BlockNo>,
    pub deferred: bool,
}

/// Copy-on-write writer for a 1–3 level chained directory.
///
/// Reuses unmodified leaves from `old` when their entries match byte-for-byte and
/// lie below `chain_below` (if non-zero), allocates fresh blocks via `alloc_block`,
/// WAL-logs all newly written leaves and root/interior pages via `XlogGuard`, and
/// returns the new root block plus any retired old blocks for safexid-gated release.
#[allow(clippy::too_many_arguments)]
pub fn dirchain_write<H: Host, F>(
    host: &H,
    rel: RelHandle,
    version: u64,
    old: Option<(&DirChain, &[SiftSegEntry])>,
    segs: &[SiftSegEntry],
    parts: &[DirPart],
    caps: ChainCaps,
    chain_below: u32,
    below_mode: ChainBelowMode,
    mut alloc_block: F,
) -> Result<DirChainWriteResult, SiftError>
where
    F: FnMut(Option<u32>) -> Result<Option<BlockNo>, SiftError>,
{
    if segs.len() > SIFT_DIR_WIDE_MAX {
        return Err(SiftError::limit(
            format!(
                "directory has {} entries (max {SIFT_DIR_WIDE_MAX})",
                segs.len()
            ),
            "Merge segments before adding more directory entries.",
        ));
    }

    let effective_parts: Vec<DirPart> = if parts.is_empty() {
        let mut out = Vec::new();
        let mut off = 0usize;
        while off < segs.len() {
            let take = (segs.len() - off).min(caps.leaf_cap);
            out.push(DirPart {
                lineage: 0,
                first: off as u32,
                n: take as u32,
                lo: [0u8; SIFT_BOUND_BYTES],
            });
            off += take;
        }
        out
    } else {
        parts.to_vec()
    };

    // Build lookup of reusable old leaf slices (single-part leaves that stayed identical).
    let mut old_by_slice: HashMap<
        (u64, [u8; SIFT_BOUND_BYTES]),
        (SiftChainRef, Vec<SiftSegEntry>),
    > = HashMap::new();
    let mut old_blocks_set: HashSet<u32> = HashSet::new();
    if let Some((old_chain, old_segs)) = old {
        for &b in &old_chain.blocks {
            old_blocks_set.insert(b.as_u32());
        }
        let mut cursor = 0usize;
        for r in &old_chain.leaves {
            let cnt = usize::from(r.n);
            if cursor + cnt <= old_segs.len() && (chain_below == 0 || r.blk < chain_below) {
                old_by_slice.insert(
                    (r.lineage, r.lo),
                    (*r, old_segs[cursor..cursor + cnt].to_vec()),
                );
            }
            cursor += cnt;
        }
    }

    let mut leaf_refs: Vec<SiftChainRef> = Vec::with_capacity(effective_parts.len());
    let mut pages_to_write: Vec<(BlockNo, [u8; SIFT_RS_BLCKSZ])> = Vec::new();
    let mut new_blocks: Vec<BlockNo> = Vec::new();
    let mut kept_old_blocks: HashSet<u32> = HashSet::new();

    let alloc_one = |alloc_block: &mut F,
                     new_blocks: &mut Vec<BlockNo>|
     -> Result<Option<BlockNo>, SiftError> {
        let limit = if chain_below > 0 {
            Some(chain_below)
        } else {
            None
        };
        match alloc_block(limit)? {
            Some(blk) => {
                new_blocks.push(blk);
                Ok(Some(blk))
            }
            None => match below_mode {
                ChainBelowMode::Strict => Err(SiftError::prereq(
                    format!("no free block available below {chain_below} for dirchain"),
                    "Run VACUUM or free space below the shrink target.",
                )),
                ChainBelowMode::Defer => Ok(None),
                ChainBelowMode::Fallback => match alloc_block(None)? {
                    Some(blk) => {
                        new_blocks.push(blk);
                        Ok(Some(blk))
                    }
                    None => Err(SiftError::limit(
                        "allocator exhausted while writing dirchain",
                        "Free disk blocks before retrying.",
                    )),
                },
            },
        }
    };

    // Pack new/modified parts into leaf pages while reusing unchanged single-part leaves.
    let mut pending_segs: Vec<SiftSegEntry> = Vec::new();
    let mut pending_meta: Vec<(usize, u16, u16, u64, [u8; SIFT_BOUND_BYTES])> = Vec::new();

    let flush_pending = |pending_segs: &mut Vec<SiftSegEntry>,
                         pending_meta: &mut Vec<(usize, u16, u16, u64, [u8; SIFT_BOUND_BYTES])>,
                         leaf_refs: &mut Vec<SiftChainRef>,
                         pages_to_write: &mut Vec<(BlockNo, [u8; SIFT_RS_BLCKSZ])>,
                         new_blocks: &mut Vec<BlockNo>,
                         alloc_block: &mut F|
     -> Result<bool, SiftError> {
        if pending_meta.is_empty() {
            return Ok(true);
        }
        let Some(blk) = alloc_one(alloc_block, new_blocks)? else {
            return Ok(false);
        };
        let leaf = ChainLeafPage {
            segs: core::mem::take(pending_segs),
        };
        let mut page = [0u8; SIFT_RS_BLCKSZ];
        leaf.write_to_page(&mut page, version)?;
        pages_to_write.push((blk, page));
        for (slot_idx, n, at, lineage, lo) in pending_meta.drain(..) {
            leaf_refs[slot_idx] = SiftChainRef {
                blk: blk.as_u32(),
                n,
                at,
                generation: version,
                lineage,
                lo,
            };
        }
        Ok(true)
    };

    for part in &effective_parts {
        let start = part.first as usize;
        let end = start + part.n as usize;
        if end > segs.len() || part.n as usize > caps.leaf_cap {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "dirchain part {}..{} exceeds segs({}) or leaf_cap({})",
                    start,
                    end,
                    segs.len(),
                    caps.leaf_cap
                ),
            });
        }
        let slice = &segs[start..end];
        let slot_idx = leaf_refs.len();
        leaf_refs.push(SiftChainRef::default());

        if part.lineage != 0
            && let Some((old_ref, old_slice)) = old_by_slice.get(&(part.lineage, part.lo))
            && old_slice.as_slice() == slice
        {
            leaf_refs[slot_idx] = *old_ref;
            kept_old_blocks.insert(old_ref.blk);
            continue;
        }

        if !pending_segs.is_empty()
            && pending_segs.len() + slice.len() > caps.leaf_cap
            && !flush_pending(
                &mut pending_segs,
                &mut pending_meta,
                &mut leaf_refs,
                &mut pages_to_write,
                &mut new_blocks,
                &mut alloc_block,
            )?
        {
            return Ok(deferred_dirchain_result(new_blocks));
        }
        let at = pending_segs.len() as u16;
        pending_segs.extend_from_slice(slice);
        pending_meta.push((slot_idx, slice.len() as u16, at, part.lineage, part.lo));
    }

    if !flush_pending(
        &mut pending_segs,
        &mut pending_meta,
        &mut leaf_refs,
        &mut pages_to_write,
        &mut new_blocks,
        &mut alloc_block,
    )? {
        return Ok(deferred_dirchain_result(new_blocks));
    }

    let mut stage_root = |nsegs: u32,
                          level: u32,
                          refs: Vec<SiftChainRef>,
                          pages: &mut Vec<(BlockNo, [u8; SIFT_RS_BLCKSZ])>,
                          blocks: &mut Vec<BlockNo>|
     -> Result<Option<BlockNo>, SiftError> {
        let Some(blk) = alloc_one(&mut alloc_block, blocks)? else {
            return Ok(None);
        };
        let mut page = [0u8; SIFT_RS_BLCKSZ];
        ChainRootPage { nsegs, level, refs }.write_to_page(&mut page, version)?;
        pages.push((blk, page));
        Ok(Some(blk))
    };

    // Build root (level 1 if leaf_refs fits in root_cap, else level 2 with interior pages).
    let root_blk = if leaf_refs.len() <= caps.root_cap {
        let Some(blk) = stage_root(
            segs.len() as u32,
            1,
            leaf_refs,
            &mut pages_to_write,
            &mut new_blocks,
        )?
        else {
            return Ok(deferred_dirchain_result(new_blocks));
        };
        blk
    } else {
        let mut top_refs = Vec::new();
        for chunk in leaf_refs.chunks(caps.root_cap) {
            let n_below: u32 = chunk.iter().map(|r| u32::from(r.n)).sum();
            let Some(iblk) = stage_root(
                n_below,
                1,
                chunk.to_vec(),
                &mut pages_to_write,
                &mut new_blocks,
            )?
            else {
                return Ok(deferred_dirchain_result(new_blocks));
            };
            top_refs.push(SiftChainRef {
                blk: iblk.as_u32(),
                n: n_below as u16,
                at: 0,
                generation: version,
                lineage: 0,
                lo: chunk[0].lo,
            });
        }
        if top_refs.len() > caps.root_cap {
            return Err(SiftError::limit(
                format!(
                    "dirchain needs {} interior pages (max {})",
                    top_refs.len(),
                    caps.root_cap
                ),
                "Merge segments to reduce directory fanout.",
            ));
        }
        let Some(rblk) = stage_root(
            segs.len() as u32,
            2,
            top_refs,
            &mut pages_to_write,
            &mut new_blocks,
        )?
        else {
            return Ok(deferred_dirchain_result(new_blocks));
        };
        rblk
    };

    // WAL-log all newly constructed pages in batches of MAX_GENERIC_XLOG_PAGES (P1).
    for batch in pages_to_write.chunks(MAX_GENERIC_XLOG_PAGES) {
        let mut tx = XlogGuard::start(host, rel)?;
        for (blk, page) in batch {
            let slot = tx.register_full_page(*blk, page)?;
            let _ = slot;
        }
        let _proof = tx.commit(&SiftPageValidator)?;
    }

    let mut retired_blocks: Vec<BlockNo> = old_blocks_set
        .into_iter()
        .filter(|b| !kept_old_blocks.contains(b))
        .map(BlockNo::new)
        .collect();
    retired_blocks.sort_unstable();

    Ok(DirChainWriteResult {
        root: root_blk,
        new_blocks,
        retired_blocks,
        deferred: false,
    })
}

/// Converts a sorted slice of individual blocks into minimal contiguous [`ExtentRange`]s.
pub fn blocks_to_extents(blocks: &[BlockNo]) -> Result<Vec<ExtentRange>, SiftError> {
    if blocks.is_empty() {
        return Ok(Vec::new());
    }
    let mut sorted = blocks.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut out = Vec::new();
    let mut start = sorted[0];
    let mut len = 1u32;
    for &b in &sorted[1..] {
        if start.as_u32() + len == b.as_u32() {
            len += 1;
        } else {
            out.push(ExtentRange::new(start, len)?);
            start = b;
            len = 1;
        }
    }
    out.push(ExtentRange::new(start, len)?);
    Ok(out)
}

fn deferred_dirchain_result(new_blocks: Vec<BlockNo>) -> DirChainWriteResult {
    DirChainWriteResult {
        root: BlockNo::INVALID,
        new_blocks,
        retired_blocks: Vec::new(),
        deferred: true,
    }
}
