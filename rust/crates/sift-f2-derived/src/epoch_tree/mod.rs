//! CoW `EpochTree` (`PGE3`, Format 2.5 bit 59) and legacy epoch chains (`PGE1`/`PGE2`)
//! matching `src/col/f2/derived/ledger_epochs.c`.
//!
//! Eliminates the `rc18-1` multi-partition `EpochTree` corruption bug by construction
//! (Blueprint Section 3.2): EVERY layout fence, binary search, range scan, and leaf
//! monotonicity validator operates strictly on `EpochKey { part_id: u32, src_gen: u64 }`
//! and `SortedEpochs<'_>`, making single-`src_gen` ordering errors a compile-time error.

pub mod read;

pub use read::{
    EpochTreeReadResult, lookup_epoch_tree, read_epoch_chain, read_epoch_tree,
    scan_epoch_tree_range, write_epoch_chain,
};

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons};
use sift_f2_wire::epoch_wire::{
    EPOCH_CAP, EPOCH_TREE_BRANCH_CAP, EPOCH_TREE_FLAG_LZ4, EPOCH_TREE_HDR, EPOCH_TREE_LEAF_CAP,
    EPOCH_TREE_LEVELS, EPOCH_TREE_LZ4_CAP, EPOCH_TREE_MAGIC, EPOCH_TREE_PAYLOAD, EpochBranchEntry,
    EpochKey, EpochTreePageHdr, SiftDerivedEpoch, SiftDerivedWatermark, SortedEpochs,
};
use sift_f2_wire::page::{BLCKSZ, MAX_GENERIC_XLOG_PAGES, PageWriter, SiftPageType};
use sift_host::{
    AllocatedExtent, BlockOwnerKind, CommitProof, Host, RelHandle, ShadowDisk, SiftError,
    SiftPageValidator, XlogGuard,
};

use crate::record::INVALID_BLOCK_NUMBER;
use crate::v4_leaf::Lz4Codec;

/// Block allocation and promotion hook for writing CoW derived pages via WAL.
pub trait DerivedBlockAlloc {
    /// Allocates one metadata page block (transitioned to `AllocatedUncommitted`
    /// on `ShadowDisk`).
    fn alloc_meta_block(&self) -> Result<AllocatedExtent, SiftError>;

    /// Promotes newly written blocks after a WAL `CommitProof` is minted.
    fn promote_committed(
        &self,
        extents: Vec<AllocatedExtent>,
        proof: &CommitProof,
        generation: u64,
    );
}

/// Default `DerivedBlockAlloc` backed directly by [`ShadowDisk`] with full O(1)
/// block lifecycle enforcement (`AllocatedUncommitted -> Live { Derived, gen }`).
#[derive(Debug)]
pub struct ShadowDerivedAlloc<'a> {
    disk: &'a ShadowDisk,
}

impl<'a> ShadowDerivedAlloc<'a> {
    pub const fn new(disk: &'a ShadowDisk) -> Self {
        Self { disk }
    }
}

impl DerivedBlockAlloc for ShadowDerivedAlloc<'_> {
    fn alloc_meta_block(&self) -> Result<AllocatedExtent, SiftError> {
        self.disk.alloc_extent(1)
    }

    fn promote_committed(
        &self,
        extents: Vec<AllocatedExtent>,
        proof: &CommitProof,
        generation: u64,
    ) {
        for ext in extents {
            let _ = self
                .disk
                .promote_to_live(ext, proof, BlockOwnerKind::Derived, generation);
        }
    }
}

/// `DerivedBlockAlloc` backed by [`FsmEngine`] for production metadata slab
/// allocation and lifecycle promotion.
#[derive(Debug)]
pub struct FsmDerivedAlloc<'a, H: Host, L: BlockLifecycleHooks> {
    fsm: &'a FsmEngine<'a, H, L>,
    horizons: FsmHorizons,
}

impl<'a, H: Host, L: BlockLifecycleHooks> FsmDerivedAlloc<'a, H, L> {
    pub const fn new(fsm: &'a FsmEngine<'a, H, L>, horizons: FsmHorizons) -> Self {
        Self { fsm, horizons }
    }
}

impl<H: Host, L: BlockLifecycleHooks> DerivedBlockAlloc for FsmDerivedAlloc<'_, H, L> {
    fn alloc_meta_block(&self) -> Result<AllocatedExtent, SiftError> {
        self.fsm.alloc_meta_page(&self.horizons)
    }

    fn promote_committed(
        &self,
        extents: Vec<AllocatedExtent>,
        proof: &CommitProof,
        _generation: u64,
    ) {
        for ext in extents {
            let _ = ext.into_committed(proof);
        }
    }
}

/// Computes the exact level counts and offsets for a balanced tree of `leaves`
/// leaves with branching factor `fan` up to `max_levels` (`sift_derived_tree_shape_levels`).
pub fn tree_shape_levels(
    fan: usize,
    max_levels: usize,
    leaves: usize,
) -> Result<(Vec<usize>, Vec<usize>, usize, usize), SiftError> {
    if leaves == 0 || fan < 2 {
        return Err(SiftError::InvalidParam {
            msg: format!("invalid tree shape leaves={leaves} fan={fan}"),
        });
    }
    let mut count = vec![0usize; max_levels];
    let mut offset = vec![0usize; max_levels];
    count[0] = leaves;
    let mut levels = 1usize;
    let mut npages = leaves;
    while count[levels - 1] > 1 {
        if levels >= max_levels {
            return Err(SiftError::limit(
                format!("derived directory exceeds max depth {max_levels} for {leaves} leaves"),
                "Increase fanout or compact source partitions.",
            ));
        }
        offset[levels] = npages;
        count[levels] = count[levels - 1].div_ceil(fan);
        npages += count[levels];
        levels += 1;
    }
    Ok((count, offset, levels, npages))
}

/// Number of `PGE1`/`PGE2` chain pages needed for `n` epochs.
#[inline]
pub const fn epoch_chain_pages(n: u32) -> usize {
    if n == 0 {
        0
    } else {
        (n as usize).div_ceil(EPOCH_CAP)
    }
}

/// Upper bound on CoW `EpochTree` (`PGE3`) pages for `n` epochs.
pub fn epoch_tree_max_pages(n: u32) -> usize {
    if n == 0 {
        return 0;
    }
    let leaves = 2 * ((n as usize).div_ceil(EPOCH_TREE_LEAF_CAP)).max(1);
    let mut total = leaves;
    let mut cur = leaves;
    while cur > 1 {
        cur = cur.div_ceil(EPOCH_TREE_BRANCH_CAP);
        total += cur;
    }
    total
}

/// Byte size of inline epochs inside a directory root page (0 if stored out-of-line).
#[inline]
pub const fn inline_epoch_bytes(mark: &SiftDerivedWatermark) -> usize {
    if mark.head != INVALID_BLOCK_NUMBER {
        0
    } else {
        (mark.count as usize) * SiftDerivedEpoch::WIRE_SIZE
    }
}

/// Metadata returned when writing an `EpochTree` (`PGE3`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EpochTreeWriteResult {
    pub root_blk: u32,
    pub levels: u16,
    pub npages: u32,
    pub digest: u64,
    pub pages: Vec<u32>,
    pub leaf_end: Vec<usize>,
    pub reused_pages: usize,
}

/// Previous `EpochTree` state passed to enable CoW leaf & branch page reuse.
#[derive(Debug)]
pub struct PriorEpochTree<'a> {
    pub epochs: SortedEpochs<'a>,
    pub levels: u16,
    pub leaf_end: &'a [usize],
    pub pages: &'a [u32],
}

#[derive(Clone, Debug)]
struct EpochShape {
    levels: usize,
    npages: usize,
    count: Vec<usize>,
    offset: Vec<usize>,
    end: Vec<usize>,
    prior: Vec<Option<usize>>,
}

impl EpochShape {
    fn from_leaves(end: Vec<usize>, prior: Vec<Option<usize>>) -> Result<Self, SiftError> {
        let leaves = end.len();
        let (count, offset, levels, npages) =
            tree_shape_levels(EPOCH_TREE_BRANCH_CAP, EPOCH_TREE_LEVELS, leaves)?;
        Ok(Self {
            levels,
            npages,
            count,
            offset,
            end,
            prior,
        })
    }

    #[inline]
    fn leaf_start(&self, at: usize) -> usize {
        if at == 0 { 0 } else { self.end[at - 1] }
    }

    #[inline]
    fn entry_count(&self, level: usize, at: usize) -> usize {
        if level == 0 {
            self.end[at] - self.leaf_start(at)
        } else {
            EPOCH_TREE_BRANCH_CAP.min(self.count[level - 1] - at * EPOCH_TREE_BRANCH_CAP)
        }
    }
}

fn encode_epochs_raw(epochs: &[SiftDerivedEpoch]) -> Result<Vec<u8>, SiftError> {
    let mut raw = vec![0u8; epochs.len() * SiftDerivedEpoch::WIRE_SIZE];
    for (i, e) in epochs.iter().enumerate() {
        let off = i * SiftDerivedEpoch::WIRE_SIZE;
        e.encode(&mut raw[off..off + SiftDerivedEpoch::WIRE_SIZE])?;
    }
    Ok(raw)
}

fn epoch_leaf_fits<C: Lz4Codec + ?Sized>(
    codec: &C,
    epochs: &[SiftDerivedEpoch],
    start: usize,
    count: usize,
    allow_lz4: bool,
) -> bool {
    if count <= EPOCH_TREE_LEAF_CAP {
        return true;
    }
    if !allow_lz4 || count > EPOCH_TREE_LZ4_CAP {
        return false;
    }
    let Ok(raw) = encode_epochs_raw(&epochs[start..start + count]) else {
        return false;
    };
    let mut cbuf = vec![0u8; EPOCH_TREE_PAYLOAD];
    matches!(codec.lz4_compress(&raw, &mut cbuf), Ok(clen) if clen > 0 && clen <= EPOCH_TREE_PAYLOAD)
}

fn epoch_layout_commit<C: Lz4Codec + ?Sized>(
    codec: &C,
    epochs: &[SiftDerivedEpoch],
    bound: usize,
    matched_prior: Option<usize>,
    allow_lz4: bool,
    end: &mut Vec<usize>,
    prior: &mut Vec<Option<usize>>,
) {
    if !end.is_empty() {
        let prev_start = if end.len() == 1 {
            0
        } else {
            end[end.len() - 2]
        };
        if epoch_leaf_fits(codec, epochs, prev_start, bound - prev_start, allow_lz4) {
            if let Some(last) = end.last_mut() {
                *last = bound;
            }
            if let Some(last_p) = prior.last_mut() {
                *last_p = None;
            }
            return;
        }
    }
    end.push(bound);
    prior.push(matched_prior);
}

/// Fence-preserving CoW layout using strongly-typed [`EpochKey`] comparisons
/// so multi-partition fences never regress to single-`src_gen` comparisons.
fn layout_epoch_tree<C: Lz4Codec + ?Sized>(
    codec: &C,
    epochs: SortedEpochs<'_>,
    old: Option<&PriorEpochTree<'_>>,
    allow_lz4: bool,
) -> Result<EpochShape, SiftError> {
    let slice = epochs.as_slice();
    let nitems = slice.len();
    if epoch_leaf_fits(codec, slice, 0, nitems, allow_lz4) {
        let matched = old
            .filter(|o| o.levels == 1 && o.leaf_end.len() == 1)
            .map(|_| 0usize);
        return EpochShape::from_leaves(vec![nitems], vec![matched]);
    }

    let mut end: Vec<usize> = Vec::new();
    let mut prior: Vec<Option<usize>> = Vec::new();
    let mut start = 0usize;
    let mut next_old = 0usize;
    let mut matched: Option<usize> = None;

    let old_leaf_starts: Vec<usize> = match old {
        Some(o) if !o.epochs.is_empty() && !o.leaf_end.is_empty() => (0..o.leaf_end.len())
            .map(|idx| if idx == 0 { 0 } else { o.leaf_end[idx - 1] })
            .collect(),
        _ => Vec::new(),
    };
    let mut fence: Option<EpochKey> = old.and_then(|o| {
        if !old_leaf_starts.is_empty() {
            o.epochs.get(old_leaf_starts[0]).map(SiftDerivedEpoch::key)
        } else {
            None
        }
    });

    for (i, item) in slice.iter().enumerate() {
        let item_key: EpochKey = item.key();
        let mut equal: Option<usize> = None;
        if let Some(o) = old {
            while let Some(f_key) = fence {
                if item_key < f_key {
                    break;
                }
                if item_key == f_key {
                    equal = Some(next_old);
                }
                next_old += 1;
                fence = if next_old < old_leaf_starts.len() {
                    o.epochs
                        .get(old_leaf_starts[next_old])
                        .map(SiftDerivedEpoch::key)
                } else {
                    None
                };
            }
        }
        if i > start
            && (equal.is_some() || !epoch_leaf_fits(codec, slice, start, i - start + 1, allow_lz4))
        {
            epoch_layout_commit(codec, slice, i, matched, allow_lz4, &mut end, &mut prior);
            start = i;
        }
        if start == i {
            matched = equal;
        }
    }
    epoch_layout_commit(
        codec, slice, nitems, matched, allow_lz4, &mut end, &mut prior,
    );
    EpochShape::from_leaves(end, prior)
}

/// Flushes a batch of full-image pages (splitting automatically into WAL
/// transactions of at most `MAX_GENERIC_XLOG_PAGES == 4` pages each).
pub(crate) fn commit_full_pages<H: Host, A: DerivedBlockAlloc>(
    host: &H,
    rel: RelHandle,
    alloc: &A,
    generation: u64,
    pages: &mut Vec<(AllocatedExtent, Box<[u8; BLCKSZ]>)>,
) -> Result<(), SiftError> {
    let validator = SiftPageValidator;
    let mut iter = pages.drain(..);
    loop {
        let mut chunk_ext: Vec<AllocatedExtent> = Vec::with_capacity(MAX_GENERIC_XLOG_PAGES);
        let mut chunk_pages: Vec<Box<[u8; BLCKSZ]>> = Vec::with_capacity(MAX_GENERIC_XLOG_PAGES);
        for _ in 0..MAX_GENERIC_XLOG_PAGES {
            if let Some((ext, img)) = iter.next() {
                chunk_ext.push(ext);
                chunk_pages.push(img);
            } else {
                break;
            }
        }
        if chunk_ext.is_empty() {
            break;
        }
        let mut tx = XlogGuard::start(host, rel)?;
        for (ext, img) in chunk_ext.iter().zip(chunk_pages.iter()) {
            let _ = tx.register_full_page(ext.range().start, img)?;
        }
        let proof = tx.commit(&validator)?;
        alloc.promote_committed(chunk_ext, &proof, generation);
    }
    Ok(())
}

/// Builds a Format 2.5 CoW `EpochTree` (`PGE3`) with optional page reuse from
/// `prior` and optional `below` block ceiling (for tail relocation).
#[allow(clippy::too_many_arguments)]
pub fn write_epoch_tree<H: Host, C: Lz4Codec + ?Sized, A: DerivedBlockAlloc>(
    host: &H,
    codec: &C,
    rel: RelHandle,
    alloc: &A,
    epochs: SortedEpochs<'_>,
    prior: Option<&PriorEpochTree<'_>>,
    generation: u64,
    below: Option<u32>,
    allow_lz4: bool,
) -> Result<EpochTreeWriteResult, SiftError> {
    if epochs.is_empty() {
        return Ok(EpochTreeWriteResult {
            root_blk: INVALID_BLOCK_NUMBER,
            levels: 0,
            npages: 0,
            digest: 0,
            pages: Vec::new(),
            leaf_end: Vec::new(),
            reused_pages: 0,
        });
    }

    let shape = layout_epoch_tree(codec, epochs, prior, allow_lz4)?;
    let old_shape = match prior {
        Some(p) if p.levels > 0 && !p.leaf_end.is_empty() && !p.pages.is_empty() => Some(
            EpochShape::from_leaves(p.leaf_end.to_vec(), vec![None; p.leaf_end.len()])?,
        ),
        _ => None,
    };

    let mut pages = vec![INVALID_BLOCK_NUMBER; shape.npages];
    let mut seps = vec![EpochBranchEntry::default(); shape.npages];
    let mut reused_pages = 0usize;
    let slice = epochs.as_slice();

    for level in 0..shape.levels {
        let mut pending: Vec<(AllocatedExtent, Box<[u8; BLCKSZ]>)> = Vec::new();
        for at in 0..shape.count[level] {
            let slot = shape.offset[level] + at;
            let n = shape.entry_count(level, at);

            if level == 0 {
                let start = shape.leaf_start(at);
                let leaf_slice = &slice[start..start + n];
                let can_reuse = match (prior, &old_shape, shape.prior[at]) {
                    (Some(p), Some(os), Some(was))
                        if was < os.count[0] && n == os.entry_count(0, was) =>
                    {
                        let ob = p.pages[os.offset[0] + was];
                        let old_start = os.leaf_start(was);
                        let below_ok = below.is_none_or(|b| ob < b);
                        if below_ok && p.epochs.as_slice()[old_start..old_start + n] == *leaf_slice
                        {
                            Some(ob)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };

                let max_src_gen = leaf_slice[n - 1].src_gen;
                let (blk, sep) = emit_or_reuse_epoch_node(
                    alloc,
                    can_reuse,
                    max_src_gen,
                    n as u32,
                    &mut reused_pages,
                    &mut pending,
                    || build_epoch_tree_leaf_page(codec, generation, leaf_slice, allow_lz4),
                )?;
                pages[slot] = blk;
                seps[slot] = sep;
            } else {
                let ch_base = shape.offset[level - 1] + at * EPOCH_TREE_BRANCH_CAP;
                let children = &seps[ch_base..ch_base + n];
                let total: u32 = children.iter().map(|c| c.subtree_count).sum();

                let can_reuse = match (prior, &old_shape) {
                    (Some(p), Some(os))
                        if level < os.levels
                            && at < os.count[level]
                            && n == os.entry_count(level, at) =>
                    {
                        let ob = p.pages[os.offset[level] + at];
                        let old_ch_base = os.offset[level - 1] + at * EPOCH_TREE_BRANCH_CAP;
                        let below_ok = below.is_none_or(|b| ob < b);
                        if below_ok
                            && pages[ch_base..ch_base + n] == p.pages[old_ch_base..old_ch_base + n]
                        {
                            Some(ob)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };

                let max_src_gen = children[n - 1].max_src_gen;
                let (blk, sep) = emit_or_reuse_epoch_node(
                    alloc,
                    can_reuse,
                    max_src_gen,
                    total,
                    &mut reused_pages,
                    &mut pending,
                    || build_epoch_tree_branch_page(generation, level as u16, children),
                )?;
                pages[slot] = blk;
                seps[slot] = sep;
            }

            if pending.len() == MAX_GENERIC_XLOG_PAGES {
                commit_full_pages(host, rel, alloc, generation, &mut pending)?;
            }
        }
        commit_full_pages(host, rel, alloc, generation, &mut pending)?;
    }

    Ok(EpochTreeWriteResult {
        root_blk: pages[shape.npages - 1],
        levels: shape.levels as u16,
        npages: shape.npages as u32,
        digest: epochs.digest(),
        pages,
        leaf_end: shape.end,
        reused_pages,
    })
}

fn build_epoch_tree_leaf_page<C: Lz4Codec + ?Sized>(
    codec: &C,
    generation: u64,
    items: &[SiftDerivedEpoch],
    allow_lz4: bool,
) -> Result<Box<[u8; BLCKSZ]>, SiftError> {
    let mut img = Box::new([0u8; BLCKSZ]);
    let mut pw = PageWriter::init(&mut img, SiftPageType::DerivedLink, generation, 0);
    let raw = encode_epochs_raw(items)?;
    let (flags, body): (u16, Vec<u8>) = if items.len() > EPOCH_TREE_LEAF_CAP {
        if !allow_lz4 {
            return Err(SiftError::Invariant {
                msg: "EpochTree leaf exceeds raw capacity without LZ4".to_owned(),
            });
        }
        let mut cbuf = vec![0u8; EPOCH_TREE_PAYLOAD];
        let clen = codec.lz4_compress(&raw, &mut cbuf)?;
        if clen == 0 || clen > EPOCH_TREE_PAYLOAD {
            return Err(SiftError::Invariant {
                msg: "planned LZ4 EpochTree leaf did not fit".to_owned(),
            });
        }
        cbuf.truncate(clen);
        (EPOCH_TREE_FLAG_LZ4, cbuf)
    } else {
        (0, raw)
    };
    let hdr = EpochTreePageHdr {
        magic: EPOCH_TREE_MAGIC,
        level: 0,
        n: items.len() as u16,
        crc32c: 0,
        flags,
        reserved: 0,
    };
    let mut hdr_bytes = [0u8; EpochTreePageHdr::WIRE_SIZE];
    hdr.encode(&mut hdr_bytes)?;
    pw.write_payload_at(0, &hdr_bytes)?;
    pw.write_payload_at(EPOCH_TREE_HDR, &body)?;
    pw.set_used(EPOCH_TREE_HDR + body.len())?;
    pw.seal()?;
    Ok(img)
}

fn build_epoch_tree_branch_page(
    generation: u64,
    level: u16,
    children: &[EpochBranchEntry],
) -> Result<Box<[u8; BLCKSZ]>, SiftError> {
    let mut img = Box::new([0u8; BLCKSZ]);
    let mut pw = PageWriter::init(&mut img, SiftPageType::DerivedLink, generation, 0);
    let hdr = EpochTreePageHdr {
        magic: EPOCH_TREE_MAGIC,
        level,
        n: children.len() as u16,
        crc32c: 0,
        flags: 0,
        reserved: 0,
    };
    let mut hdr_bytes = [0u8; EpochTreePageHdr::WIRE_SIZE];
    hdr.encode(&mut hdr_bytes)?;
    pw.write_payload_at(0, &hdr_bytes)?;
    let mut off = EPOCH_TREE_HDR;
    for child in children {
        let mut eb = [0u8; EpochBranchEntry::WIRE_SIZE];
        child.encode(&mut eb)?;
        pw.write_payload_at(off, &eb)?;
        off += EpochBranchEntry::WIRE_SIZE;
    }
    pw.set_used(off)?;
    pw.seal()?;
    Ok(img)
}

fn emit_or_reuse_epoch_node<A: DerivedBlockAlloc>(
    alloc: &A,
    reused_blk: Option<u32>,
    max_src_gen: u64,
    subtree_count: u32,
    reused_pages: &mut usize,
    pending: &mut Vec<(AllocatedExtent, Box<[u8; BLCKSZ]>)>,
    build: impl FnOnce() -> Result<Box<[u8; BLCKSZ]>, SiftError>,
) -> Result<(u32, EpochBranchEntry), SiftError> {
    let blk = if let Some(ob) = reused_blk {
        *reused_pages += 1;
        ob
    } else {
        let ext = alloc.alloc_meta_block()?;
        let blk = ext.range().start.as_u32();
        let img = build()?;
        pending.push((ext, img));
        blk
    };
    Ok((
        blk,
        EpochBranchEntry {
            max_src_gen,
            child_blk: blk,
            subtree_count,
        },
    ))
}

/// Checks whether `stored_digest` / `stored_count` matches `check` in O(1).
pub fn epochs_unchanged(stored_digest: u64, stored_count: u32, check: SortedEpochs<'_>) -> bool {
    if stored_count as usize != check.len() {
        return false;
    }
    if stored_count == 0 {
        return true;
    }
    stored_digest != 0 && stored_digest == check.digest()
}
