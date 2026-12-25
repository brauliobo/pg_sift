//! CoW span directory planner (`ChunkCowPlanner`) and WAL-logged `ShadowDisk`
//! page persistence + tail relocation (`ChunkTreeStore`, `am_tail.c` parity).

use std::collections::BTreeMap;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_f2_fsm::SIFT_TAIL_SHRINK_MIN_BLOCKS;
use sift_f2_wire::page::{PageReader, PageWriter, SIFT_PAGE_PAYLOAD, SiftPageType, crc32c};
use sift_host::{
    AllocatedExtent, BlockNo, BlockOwnerKind, ExtentRange, Host, RelHandle, ShadowDisk, SiftError,
    SiftPageValidator, XlogGuard,
};

use crate::chunk_tree::ChunkTree;
use crate::chunk_wire::{
    SIFT_SCOPE_COW_DEAD_PCT, SIFT_SCOPE_COW_PART_LIVE_DENOM, ScopeCowDir, ScopeCowSpan,
};
use crate::hot_cache::RelLocatorKey;
use crate::{corrupt, le};

// ---------------------------------------------------------------------------
// CoW Directory Planner & Dead-Byte Repack Policy (`chunk_cow.c`)
// ---------------------------------------------------------------------------

/// Backing-part dead-byte statistics for `ScopeCowDir` (`sift_scope_cow_dead_bytes`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ChunkCowStats {
    pub live_bytes: u64,
    pub total_bytes: u64,
    pub dead_bytes: u64,
    pub any_part_under_half_live: bool,
    pub needs_repack: bool,
}

/// Pure-Rust planner for `ScopeCowDir` span reuse and dead-space repack checks.
#[derive(Debug, Default)]
pub struct ChunkCowPlanner;

impl ChunkCowPlanner {
    /// Evaluates backing-part dead bytes and repack trigger matching
    /// `sift_scope_cow_needs_repack` (`< 50%` live in any backing part OR
    /// `>= 25%` index-wide dead bytes).
    pub fn evaluate_dead_bytes(dir: &ScopeCowDir) -> ChunkCowStats {
        let mut by_part: BTreeMap<u64, (u64, u64)> = BTreeMap::new();
        for s in &dir.spans {
            let entry = by_part.entry(s.part_gen).or_insert((0, s.part_bytes));
            entry.0 += s.len;
            entry.1 = entry.1.max(s.part_bytes).max(u64::from(s.part_len));
        }
        let mut live_bytes = 0u64;
        let mut total_bytes = 0u64;
        let mut any_under_half = false;
        for (live, total) in by_part.values().copied() {
            live_bytes += live;
            total_bytes += total;
            if total > 0 && live.saturating_mul(SIFT_SCOPE_COW_PART_LIVE_DENOM) < total {
                any_under_half = true;
            }
        }
        let dead_bytes = total_bytes.saturating_sub(live_bytes);
        let index_over_pct = total_bytes > 0
            && dead_bytes.saturating_mul(100)
                >= total_bytes.saturating_mul(SIFT_SCOPE_COW_DEAD_PCT);
        ChunkCowStats {
            live_bytes,
            total_bytes,
            dead_bytes,
            any_part_under_half_live: any_under_half,
            needs_repack: any_under_half || index_over_pct,
        }
    }

    /// Copies reusable spans covering `[old_off, old_off + len)` of `tag` from `prior`
    /// relocated to `new_off` (`sift_scope_cow_copy_spans`).
    pub fn copy_reused_spans(
        prior: &ScopeCowDir,
        old_off: u64,
        len: u64,
        tag: u16,
        new_off: u64,
    ) -> Option<Vec<ScopeCowSpan>> {
        if !prior.has_range(old_off, len, tag) {
            return None;
        }
        let mut pos = old_off;
        let mut i = prior.span_index(old_off);
        let mut out = Vec::new();
        while pos < old_off + len {
            let mut s = prior.spans[i];
            i += 1;
            s.off = new_off + (s.off - old_off);
            pos += s.len;
            out.push(s);
        }
        Some(out)
    }
}

// ---------------------------------------------------------------------------
// WAL-Backed ShadowDisk Persistence & Tail Relocation (`am_tail.c` parity)
// ---------------------------------------------------------------------------

const PERSIST_ROOT_MAGIC: u32 = 0x5343_5254; // "SCRT"
const PERSIST_ROOT_HDR_SIZE: usize = 32;

/// Descriptor of a committed `ChunkTree` persisted on `ShadowDisk` pages.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PersistedChunkTreeRef {
    pub part_gen: u64,
    pub root_blk: BlockNo,
    pub data_extents: Vec<ExtentRange>,
    pub total_packed_bytes: u64,
    pub commit_lsn: u64,
}

impl PersistedChunkTreeRef {
    pub fn hi_block(&self) -> u32 {
        let mut hi = self.root_blk.as_u32();
        for r in &self.data_extents {
            hi = hi.max(r.end_raw().saturating_sub(1));
        }
        hi
    }

    pub fn touches_tail(&self, cut: u32) -> bool {
        self.hi_block() >= cut
    }

    /// Evaluates whether tail relocation from `cut` up to `high_water` meets
    /// the FSM shrink minimum (`SIFT_TAIL_SHRINK_MIN_BLOCKS`).
    pub fn tail_shrink_worthwhile(&self, cut: u32, high_water: u32) -> bool {
        self.touches_tail(cut)
            && cut < high_water
            && u64::from(high_water - cut) >= SIFT_TAIL_SHRINK_MIN_BLOCKS
    }
}

/// Result of a tail-relocation pass (`am_tail.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TailRelocationResult {
    pub relocated: PersistedChunkTreeRef,
    pub moved_blocks: u32,
    pub retired_extents: Vec<ExtentRange>,
}

/// WAL-logged page persistence and tail relocation for [`ChunkTree`] over [`ShadowDisk`].
#[derive(Debug)]
pub struct ChunkTreeStore<'a> {
    disk: &'a ShadowDisk,
    rel: RelHandle,
    part_id: u32,
}

impl<'a> ChunkTreeStore<'a> {
    pub fn new(disk: &'a ShadowDisk, rel: RelHandle, part_id: u32) -> Self {
        Self { disk, rel, part_id }
    }

    /// Writes `tree.packed` across contiguous 8 KiB Format 2 data pages plus a
    /// CRC32C-sealed root directory page using `XlogGuard` (`<= 4` pages per WAL tx).
    /// Promotes all pages atomically via `ShadowDisk::promote_to_live`.
    pub fn write_tree(
        &self,
        tree: &ChunkTree,
        part_gen: u64,
    ) -> Result<PersistedChunkTreeRef, SiftError> {
        let data_pages = tree.packed.len().div_ceil(SIFT_PAGE_PAYLOAD).max(1) as u32;
        let data_ext = self.disk.alloc_extent(data_pages)?;
        let root_ext = self.disk.alloc_extent(1)?;
        self.write_tree_into_extents(tree, part_gen, data_ext, root_ext)
    }

    /// Reads and validates a persisted [`ChunkTree`] from `ShadowDisk` starting at `root_blk`.
    pub fn read_tree(
        &self,
        root_blk: BlockNo,
        expected_gen: u64,
        locator: RelLocatorKey,
    ) -> Result<ChunkTree, SiftError> {
        let mut root_page = [0u8; SIFT_RS_BLCKSZ];
        self.disk
            .read_page(self.rel, root_blk.as_u32(), &mut root_page)?;
        let pr = PageReader::open(&root_page)?;
        pr.expect(SiftPageType::PartHdr, expected_gen, self.part_id)?;
        pr.verify_sum()?;
        let pay = pr.payload();
        if pay.len() < PERSIST_ROOT_HDR_SIZE {
            return Err(corrupt("truncated persisted SCT2 root payload"));
        }
        if le::u32_at(pay, 0) != PERSIST_ROOT_MAGIC {
            return Err(corrupt("invalid persisted SCT2 root magic"));
        }
        let n_ext = le::u32_at(pay, 4) as usize;
        let total_len = le::u64_at(pay, 12);
        let expected_crc = le::u32_at(pay, 20);
        if pay.len() < PERSIST_ROOT_HDR_SIZE + n_ext * 8 {
            return Err(corrupt("truncated persisted SCT2 extent table"));
        }
        let mut packed = Vec::with_capacity(total_len as usize);
        let mut rem = total_len as usize;
        let mut page_buf = [0u8; SIFT_RS_BLCKSZ];
        for i in 0..n_ext {
            let at = PERSIST_ROOT_HDR_SIZE + i * 8;
            let start = le::u32_at(pay, at);
            let nblks = le::u32_at(pay, at + 4);
            for b in 0..nblks {
                self.disk.read_page(self.rel, start + b, &mut page_buf)?;
                let dr = PageReader::open(&page_buf)?;
                dr.expect(SiftPageType::Data, expected_gen, self.part_id)?;
                let take = rem.min(dr.used());
                packed.extend_from_slice(&dr.payload()[..take]);
                rem -= take;
            }
        }
        if rem != 0 || crc32c(&packed) != expected_crc {
            return Err(corrupt("persisted SCT2 data stream length or CRC mismatch"));
        }
        ChunkTree::open(packed, None, locator, expected_gen)
    }

    /// Relocates any data or root blocks of `current` at or above `cut` into
    /// lower free blocks (`am_tail.c` parity), quarantining old extents at `safe_xid`.
    pub fn relocate_tail(
        &self,
        current: &PersistedChunkTreeRef,
        cut: u32,
        new_gen: u64,
        safe_xid: u64,
        locator: RelLocatorKey,
    ) -> Result<Option<TailRelocationResult>, SiftError> {
        if !current.touches_tail(cut) {
            return Ok(None);
        }
        let tree = self.read_tree(current.root_blk, current.part_gen, locator)?;
        let data_pages = tree.packed.len().div_ceil(SIFT_PAGE_PAYLOAD).max(1) as u32;
        let data_ext = self.disk.alloc_extent(data_pages)?;
        let root_ext = self.disk.alloc_extent(1)?;
        let relocated = self.write_tree_into_extents(&tree, new_gen, data_ext, root_ext)?;

        let mut retired = Vec::with_capacity(current.data_extents.len() + 1);
        let mut moved_blocks = 0u32;
        for &r in &current.data_extents {
            let _q = self.disk.quarantine_extent(r, safe_xid);
            moved_blocks += r.nblocks;
            retired.push(r);
        }
        let root_range = ExtentRange::new(current.root_blk, 1)?;
        let _q = self.disk.quarantine_extent(root_range, safe_xid);
        moved_blocks += 1;
        retired.push(root_range);

        Ok(Some(TailRelocationResult {
            relocated,
            moved_blocks,
            retired_extents: retired,
        }))
    }

    fn write_tree_into_extents(
        &self,
        tree: &ChunkTree,
        part_gen: u64,
        data_ext: AllocatedExtent,
        root_ext: AllocatedExtent,
    ) -> Result<PersistedChunkTreeRef, SiftError> {
        let data_range = data_ext.range();
        let root_blk = root_ext.start();
        let blocks: Vec<BlockNo> = data_range.blocks().collect();
        let mut pos = 0usize;
        let mut last_data_proof = None;

        for chunk in blocks.chunks(4) {
            let mut tx = XlogGuard::start(self.disk, self.rel)?;
            for &blk in chunk {
                let slot = tx.register_full(blk)?;
                let mut pw = PageWriter::init(
                    tx.page_mut(slot),
                    SiftPageType::Data,
                    part_gen,
                    self.part_id,
                );
                let take = (tree.packed.len() - pos).min(SIFT_PAGE_PAYLOAD);
                if take > 0 {
                    pw.write_payload_at(0, &tree.packed[pos..pos + take])?;
                    pos += take;
                }
            }
            last_data_proof = Some(tx.commit(&SiftPageValidator)?);
        }

        let mut root_payload = Vec::with_capacity(PERSIST_ROOT_HDR_SIZE + 8);
        root_payload.extend_from_slice(&PERSIST_ROOT_MAGIC.to_le_bytes());
        root_payload.extend_from_slice(&1u32.to_le_bytes());
        root_payload.extend_from_slice(&0u32.to_le_bytes()); // CRC placeholder @ offset 8
        root_payload.extend_from_slice(&(tree.packed.len() as u64).to_le_bytes());
        root_payload.extend_from_slice(&crc32c(&tree.packed).to_le_bytes());
        root_payload.extend_from_slice(&0u64.to_le_bytes());
        root_payload.extend_from_slice(&data_range.start.as_u32().to_le_bytes());
        root_payload.extend_from_slice(&data_range.nblocks.to_le_bytes());

        let mut root_tx = XlogGuard::start(self.disk, self.rel)?;
        let rslot = root_tx.register_full(root_blk)?;
        {
            let mut pw = PageWriter::init(
                root_tx.page_mut(rslot),
                SiftPageType::PartHdr,
                part_gen,
                self.part_id,
            );
            pw.write_payload_at(0, &root_payload)?;
            pw.seal()?;
        }
        let root_proof = root_tx.commit(&SiftPageValidator)?;

        let data_proof = last_data_proof.as_ref().unwrap_or(&root_proof);
        let live_data =
            self.disk
                .promote_to_live(data_ext, data_proof, BlockOwnerKind::PartData, part_gen);
        let _live_root =
            self.disk
                .promote_to_live(root_ext, &root_proof, BlockOwnerKind::PartHeader, part_gen);

        Ok(PersistedChunkTreeRef {
            part_gen,
            root_blk,
            data_extents: vec![live_data],
            total_packed_bytes: tree.packed.len() as u64,
            commit_lsn: root_proof.lsn(),
        })
    }
}
