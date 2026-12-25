//! Unified Format 2 reachable-block walker (`BlockWalk`) visiting every
//! block owned by Block 0, FSM, `PartDir`, `PartList`, `PartTail`, Parts,
//! `ScopeDir`, `TierDir`, `PackOwners`, `ColDelta`/`ColDeltaDir`, and `KeyJournal`.
//!
//! Mirrors `src/core/f2/block_walk.{h,c}`.

use std::collections::HashSet;

use sift_f2_fsm::{
    BlockLifecycleHooks, FsmEngine, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_NCLASSES, slab_is_free,
    walk_struct_queue,
};
use sift_f2_wire::page::{SIFT_FSM_BLKNO, SIFT_METAPAGE_BLKNO};
use sift_host::{BlockNo, ExtentRange, Host, RelHandle, SiftError, check_interrupts};

use crate::col_delta::read_col_delta_chain;
use crate::journal::check_key_journal;
use crate::meta::MetaPage;
use crate::owners::walk_owner_tree;
use crate::part_tail::read_part_tail;
use crate::partdir::collect_all_partdir_blocks;
use crate::partlist::read_partlist;
use crate::scopedir::read_scope_dir;
use crate::tierdir::read_tier_dir;
use crate::wire::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT};

/// Block owner classification mirroring `enum SiftF2BlockKind`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum BlockKind {
    Meta,
    Dir,
    List,
    PartTail,
    Part,
    Packed,
    DelVec,
    Slab,
    PendDel,
    ColDelta,
    ColDeltaDir,
    ScopeDir,
    Scope,
    KeyJrnl,
    TierDir,
    PackOwners,
    FsmList,
    FsmChain,
    SlabFree,
    Free,
    Pool,
    StructPending,
}

impl BlockKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Meta => "meta",
            Self::Dir => "partdir",
            Self::List => "partlist",
            Self::PartTail => "part_tail",
            Self::Part => "part",
            Self::Packed => "packed_part",
            Self::DelVec => "delvec",
            Self::Slab => "l0_slab",
            Self::PendDel => "pend_del",
            Self::ColDelta => "col_delta",
            Self::ColDeltaDir => "col_delta_dir",
            Self::ScopeDir => "scope_dir",
            Self::Scope => "scope",
            Self::KeyJrnl => "key_jrnl",
            Self::TierDir => "tier_dir",
            Self::PackOwners => "pack_owners",
            Self::FsmList => "fsm_list",
            Self::FsmChain => "fsm_chain",
            Self::SlabFree => "slab_free",
            Self::Free => "free",
            Self::Pool => "pool",
            Self::StructPending => "struct_pending",
        }
    }
}

/// One emitted block extent during [`BlockWalk`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WalkedExtent {
    pub kind: BlockKind,
    pub generation: u64,
    pub range: ExtentRange,
}

/// Options controlling [`BlockWalk`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BlockWalkOptions {
    pub walk_fsm_free: bool,
    pub walk_slab_free: bool,
    pub emit_pool: bool,
}

impl Default for BlockWalkOptions {
    fn default() -> Self {
        Self {
            walk_fsm_free: true,
            walk_slab_free: true,
            emit_pool: true,
        }
    }
}

/// Unified Format 2 reachable-block visitor.
#[derive(Debug)]
pub struct BlockWalk<'a, H: Host, L: BlockLifecycleHooks> {
    host: &'a H,
    rel: RelHandle,
    fsm: &'a FsmEngine<'a, H, L>,
    opts: BlockWalkOptions,
}

impl<'a, H: Host, L: BlockLifecycleHooks> BlockWalk<'a, H, L> {
    pub const fn new(
        host: &'a H,
        rel: RelHandle,
        fsm: &'a FsmEngine<'a, H, L>,
        opts: BlockWalkOptions,
    ) -> Self {
        Self {
            host,
            rel,
            fsm,
            opts,
        }
    }

    /// Walks every reachable extent in the relation and passes it to `emit`.
    pub fn walk<F>(&self, mut emit: F) -> Result<MetaPage, SiftError>
    where
        F: FnMut(WalkedExtent) -> Result<(), SiftError>,
    {
        let meta = MetaPage::read(self.host, self.rel, None, false)?;
        let hw = meta.data.high_water;
        let max_pages = hw.max(64) as usize;

        // Block 0 (metapage) & Block 1 (FSM root).
        emit_single(
            &mut emit,
            BlockKind::Meta,
            0,
            BlockNo::new(SIFT_METAPAGE_BLKNO),
        )?;
        emit_single(&mut emit, BlockKind::Meta, 0, BlockNo::new(SIFT_FSM_BLKNO))?;

        // PartDir tree.
        let (dir_blocks, entries) = collect_all_partdir_blocks(
            self.host,
            self.rel,
            BlockNo::new(meta.data.partdir_root_blk),
            meta.data.partdir_level,
        )?;
        emit_singles(
            &mut emit,
            BlockKind::Dir,
            meta.data.manifest_version,
            dir_blocks,
        )?;

        // Per-partition PartList, PartTail, Parts (deduplicating packed blocks), DV, ColDelta/CDDR.
        let mut seen_packed: HashSet<BlockNo> = HashSet::new();
        for e in &entries {
            check_interrupts(self.host)?;
            let pl = read_partlist(self.host, self.rel, e, max_pages)?;
            emit_singles(&mut emit, BlockKind::List, e.manifest_gen, pl.blocks)?;

            let tv = read_part_tail(self.host, self.rel, e)?;
            if tv.tail_blk.is_valid() {
                emit_single(&mut emit, BlockKind::PartTail, tv.tail_gen, tv.tail_blk)?;
            }
            if tv.l0_head.is_valid() {
                emit_single(&mut emit, BlockKind::Slab, e.part_id, tv.l0_head)?;
            }
            if tv.pd_head.is_valid() {
                emit_single(&mut emit, BlockKind::PendDel, e.part_id, tv.pd_head)?;
            }

            let cd_anchor = if e.is_tail_backed() {
                tv.col_delta
            } else {
                pl.anchor
            };
            if cd_anchor.has_chain() {
                let chain = read_col_delta_chain(
                    self.host,
                    self.rel,
                    e.part_id as u32,
                    &cd_anchor,
                    None,
                    max_pages,
                )?;
                emit_singles(
                    &mut emit,
                    BlockKind::ColDeltaDir,
                    e.part_id,
                    chain.dir_blocks,
                )?;
                for dp in chain.pages {
                    emit_single(&mut emit, BlockKind::ColDelta, dp.page_gen, dp.blk)?;
                }
            }

            for p in &pl.parts {
                if (p.ext_flags & SIFT_PART_EXT_REMOTE) == 0 {
                    let hblk = BlockNo::new(p.header_blk);
                    if (p.flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0 {
                        if seen_packed.insert(hblk) {
                            emit_single(&mut emit, BlockKind::Packed, p.part_gen, hblk)?;
                        }
                    } else if hblk.is_valid() {
                        emit_single(&mut emit, BlockKind::Part, p.part_gen, hblk)?;
                    }
                }
                let dv_blk = BlockNo::new(p.dv_blk);
                if dv_blk.is_valid() && p.dv_nblocks > 0 {
                    emit(WalkedExtent {
                        kind: BlockKind::DelVec,
                        generation: p.dv_gen,
                        range: ExtentRange::new(dv_blk, p.dv_nblocks)?,
                    })?;
                }
                let pcd_blk = BlockNo::new(p.col_delta_blk);
                if pcd_blk.is_valid() && p.col_delta_nblocks > 0 {
                    emit(WalkedExtent {
                        kind: BlockKind::ColDelta,
                        generation: p.col_delta_gen,
                        range: ExtentRange::new(pcd_blk, p.col_delta_nblocks)?,
                    })?;
                }
            }
        }

        // ScopeDir & Scope refs.
        let scopes = read_scope_dir(self.host, self.rel, &meta.data)?;
        emit_singles(
            &mut emit,
            BlockKind::ScopeDir,
            meta.data.scope_dir_gen,
            scopes.blocks,
        )?;
        for sr in &scopes.refs {
            let sblk = BlockNo::new(sr.header_blk);
            if sblk.is_valid() {
                emit_single(&mut emit, BlockKind::Scope, sr.meta_gen, sblk)?;
            }
        }

        // TierDir B+tree pages.
        let tiers = read_tier_dir(self.host, self.rel, &meta.data)?;
        emit_singles(
            &mut emit,
            BlockKind::TierDir,
            meta.data.tier_dir_gen,
            tiers.blocks,
        )?;

        // PackOwners tree pages.
        if let Some(oroot) = &meta.owner_root {
            let (oblocks, _) = walk_owner_tree(self.host, self.rel, oroot)?;
            emit_singles(&mut emit, BlockKind::PackOwners, oroot.generation, oblocks)?;
        }

        // KeyJournal header + 16 slot pages.
        let jrnl_blocks =
            check_key_journal(self.host, self.rel, BlockNo::new(meta.data.jrnl_blk), hw)?;
        emit_singles(&mut emit, BlockKind::KeyJrnl, 0, jrnl_blocks)?;

        // FSM root, FSLB chain pages, class free lists, quarantine, struct_q, slab-free bits, pool.
        let root = self.fsm.read_root()?;
        let slab_dir = self.fsm.load_slab_dir(&root)?;
        emit_singles(
            &mut emit,
            BlockKind::FsmChain,
            0,
            slab_dir.page_blks.iter().skip(1).copied(),
        )?;

        if self.opts.walk_slab_free {
            for k in 0..slab_dir.total_slabs() {
                let s = slab_dir.slab_at(&root, k);
                for bit in 0..s.nblocks {
                    let blk = BlockNo::new(s.start + bit);
                    if slab_is_free(s, blk) {
                        emit_single(&mut emit, BlockKind::SlabFree, 0, blk)?;
                    }
                }
            }
        }

        if self.opts.emit_pool && root.meta.pool_mask != 0 {
            for bit in 0..32u32 {
                if (root.meta.pool_mask & (1u32 << bit)) != 0 {
                    emit_single(
                        &mut emit,
                        BlockKind::Pool,
                        0,
                        BlockNo::new(root.meta.pool_lo + bit),
                    )?;
                }
            }
        }

        if self.opts.walk_fsm_free {
            for k in 0..SIFT_FSM_NCLASSES {
                self.emit_fsm_list(
                    BlockNo::new(root.meta.class_head[k]),
                    k as u16,
                    max_pages,
                    &mut emit,
                )?;
            }
            self.emit_fsm_list(
                BlockNo::new(root.meta.quarantine_head),
                SIFT_FSM_CLASS_QUEUE,
                max_pages,
                &mut emit,
            )?;

            let (s_entries, s_pages) = walk_struct_queue(self.host, self.rel, &root, max_pages)?;
            emit_singles(&mut emit, BlockKind::FsmList, 0, s_pages)?;
            for se in s_entries {
                emit(WalkedExtent {
                    kind: BlockKind::StructPending,
                    generation: se.fence,
                    range: ExtentRange::new(BlockNo::new(se.start), se.nblocks)?,
                })?;
            }
        }

        Ok(meta)
    }

    fn emit_fsm_list<F>(
        &self,
        head: BlockNo,
        expected_class: u16,
        max_pages: usize,
        emit: &mut F,
    ) -> Result<(), SiftError>
    where
        F: FnMut(WalkedExtent) -> Result<(), SiftError>,
    {
        let (entries, pages) = self.walk_fsm_list(head, expected_class, max_pages)?;
        emit_singles(emit, BlockKind::FsmList, 0, pages)?;
        for fe in entries {
            emit(WalkedExtent {
                kind: BlockKind::Free,
                generation: 0,
                range: ExtentRange::new(BlockNo::new(fe.start), fe.nblocks)?,
            })?;
        }
        Ok(())
    }

    fn walk_fsm_list(
        &self,
        head: BlockNo,
        expected_class: u16,
        max_pages: usize,
    ) -> Result<(Vec<sift_f2_fsm::SiftFsmExtent>, Vec<BlockNo>), SiftError> {
        let mut out_entries = Vec::new();
        let mut out_pages = Vec::new();
        let mut visited = HashSet::new();
        let mut blk = head;
        while blk.is_valid() {
            if !visited.insert(blk) || out_pages.len() >= max_pages {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "Cycle detected in FSM list class {expected_class} at block {}.",
                        blk.as_u32()
                    ),
                    detail: String::new(),
                });
            }
            let page = self.fsm.read_list_page(blk, expected_class)?;
            out_pages.push(blk);
            out_entries.extend(page.entries);
            blk = BlockNo::new(page.next_blk);
        }
        Ok((out_entries, out_pages))
    }
}

fn emit_single<F>(
    emit: &mut F,
    kind: BlockKind,
    generation: u64,
    blk: BlockNo,
) -> Result<(), SiftError>
where
    F: FnMut(WalkedExtent) -> Result<(), SiftError>,
{
    emit(WalkedExtent {
        kind,
        generation,
        range: ExtentRange::single(blk)?,
    })
}

fn emit_singles<F, I>(
    emit: &mut F,
    kind: BlockKind,
    generation: u64,
    blocks: I,
) -> Result<(), SiftError>
where
    F: FnMut(WalkedExtent) -> Result<(), SiftError>,
    I: IntoIterator<Item = BlockNo>,
{
    for b in blocks {
        emit_single(emit, kind, generation, b)?;
    }
    Ok(())
}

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
