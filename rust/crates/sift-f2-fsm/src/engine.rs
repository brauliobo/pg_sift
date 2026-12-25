//! Core WAL-transactional Format 2 FSM engine (`FsmEngine`): init, extent
//! allocation, metadata slab/lease-batch allocation, release & quarantine.

use sift_alloc::BudgetClass;
use sift_f2_wire::caps::{
    SIFT_COMPAT_FSM_STRUCT_Q, SIFT_ROCOMPAT_FSM_CHAIN, SIFT_ROCOMPAT_FSM_ROOT_V2, SiftAmKind,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_FSM_BLKNO, SIFT_METAPAGE_BLKNO};
use sift_host::{
    AllocatedExtent, BlockNo, BlockOwnerKind, CommitProof, ExtentRange, Host, LeasedPage,
    QuarantinedExtent, RelHandle, ShadowDisk, SiftError, SiftPageValidator, XlogGuard,
    check_interrupts,
};

use crate::coalesce::{BulkRunTracker, release_guard_check_unheld};
use crate::lifecycle::{BlockLifecycleHooks, NoopLifecycle, ShadowDiskLifecycle};
use crate::pages::{FsmListPage, FsmMetaBlock0, FsmRootPage};
use crate::quarantine::{FsmHorizons, QueueForest, quarantine_note};
use crate::slab::{
    SlabDirectory, meta_below_grow_reserve, meta_below_reserve, meta_reserve, next_slab_blocks,
    root_may_recycle,
};
use crate::struct_queue::walk_struct_queue;
use crate::wire::{
    SIFT_FSM_CHAIN_SLABS, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_MAX_EXTENT, SIFT_FSM_META_GROW_RESERVE,
    SIFT_FSM_NCLASSES, SIFT_FSM_PAGE_CAP, SIFT_FSM_PAGE_DEFERRED, SIFT_FSM_PAGE_DIRECTORY,
    SIFT_FSM_POOL_SPAN, SIFT_FSM_QUEUE_CAP, SIFT_FSM_REUSE_PIECES, SIFT_FSM_ROOT_SLABS,
    SIFT_FSM_SLAB_FIRST, SIFT_FSM_SMALL_CLASS, SIFT_FSM_SMALL_PIECES, SiftFsmExtent,
    SiftQueueDirectory, class_blocks, class_ceil, class_floor, high_water_check,
};

/// WAL-transactional Format 2 Free Space Map engine.
#[derive(Debug)]
pub struct FsmEngine<'a, H: Host, L: BlockLifecycleHooks = NoopLifecycle> {
    pub(crate) host: &'a H,
    pub(crate) rel: RelHandle,
    pub(crate) lifecycle: L,
    pub(crate) root_slab_cap: usize,
    pub(crate) chain_slab_cap: usize,
    pub(crate) is_index: bool,
    pub(crate) meta_move_active: bool,
}

impl<'a, H: Host> FsmEngine<'a, H, NoopLifecycle> {
    pub fn new(host: &'a H, rel: RelHandle) -> Self {
        Self::with_lifecycle(host, rel, NoopLifecycle)
    }
}

impl<'a> FsmEngine<'a, ShadowDisk, ShadowDiskLifecycle<'a>> {
    /// Creates an `FsmEngine` bound to a `ShadowDisk` with full O(1) lifecycle checking.
    pub fn on_shadow_disk(disk: &'a ShadowDisk, rel: RelHandle) -> Self {
        Self::with_lifecycle(disk, rel, ShadowDiskLifecycle::new(disk))
    }
}

impl<'a, H: Host, L: BlockLifecycleHooks> FsmEngine<'a, H, L> {
    pub fn with_lifecycle(host: &'a H, rel: RelHandle, lifecycle: L) -> Self {
        Self {
            host,
            rel,
            lifecycle,
            root_slab_cap: SIFT_FSM_ROOT_SLABS,
            chain_slab_cap: SIFT_FSM_CHAIN_SLABS,
            is_index: true,
            meta_move_active: false,
        }
    }

    /// Overrides root/chain slab table capacities (for deterministic `FSLB` chain tests).
    pub fn with_slab_caps(mut self, root_cap: usize, chain_cap: usize) -> Self {
        self.root_slab_cap = root_cap.clamp(2, SIFT_FSM_ROOT_SLABS);
        self.chain_slab_cap = chain_cap.clamp(1, SIFT_FSM_CHAIN_SLABS);
        self
    }

    pub fn set_meta_move_active(&mut self, active: bool) {
        self.meta_move_active = active;
    }

    pub fn maint_budget_bytes(&self) -> usize {
        self.host.mem_budget_bytes(BudgetClass::MaintMem, 1, 4)
    }

    /// Initializes Block 0 (metapage), Block 1 (FSM root), and the first metadata
    /// slab `[2..10)` (with Block 2 marked allocated as the initial PartDir root).
    pub fn init_relation(
        &self,
        am_kind: SiftAmKind,
        format_minor: u16,
        compat_flags: u64,
        ro_compat_flags: u64,
    ) -> Result<CommitProof, SiftError> {
        let slab_start = BlockNo::new(2);
        let slab_end = 2 + SIFT_FSM_SLAB_FIRST;

        let meta_ext = self
            .lifecycle
            .on_alloc_blocks(ExtentRange::single(BlockNo::new(SIFT_METAPAGE_BLKNO))?)?;
        let fsm_ext = self
            .lifecycle
            .on_alloc_blocks(ExtentRange::single(BlockNo::new(SIFT_FSM_BLKNO))?)?;
        let partdir_ext = self
            .lifecycle
            .on_alloc_blocks(ExtentRange::single(slab_start)?)?;
        let free_slab_range = ExtentRange::new(BlockNo::new(3), SIFT_FSM_SLAB_FIRST - 1)?;
        self.lifecycle.on_mark_new_free_blocks(free_slab_range)?;

        let meta = FsmMetaBlock0::build_initial(
            am_kind,
            format_minor,
            compat_flags | SIFT_COMPAT_FSM_STRUCT_Q,
            ro_compat_flags | SIFT_ROCOMPAT_FSM_ROOT_V2,
            slab_end,
            slab_end,
        );
        let root = FsmRootPage::build_initial(slab_start);

        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s0 = tx.register_full(BlockNo::new(SIFT_METAPAGE_BLKNO))?;
        meta.write_into(tx.page_mut(s0), true)?;
        let s1 = tx.register_full(BlockNo::new(SIFT_FSM_BLKNO))?;
        root.encode_into(tx.page_mut(s1), true)?;
        let s2 = tx.register_full(slab_start)?;
        sift_host::init_sift_page(tx.page_mut(s2), 32, 0, 0, 1);

        let proof = tx.commit(&SiftPageValidator)?;
        for (ext, owner, page_gen) in [
            (meta_ext, BlockOwnerKind::Meta, 0),
            (fsm_ext, BlockOwnerKind::FsmMeta, 0),
            (partdir_ext, BlockOwnerKind::Manifest, 1),
        ] {
            let _ = self.lifecycle.on_promote_live(ext, &proof, owner, page_gen);
        }
        Ok(proof)
    }

    pub fn read_meta(&self) -> Result<FsmMetaBlock0, SiftError> {
        let mut buf = [0u8; BLCKSZ];
        self.host
            .read_page(self.rel, SIFT_METAPAGE_BLKNO, &mut buf)?;
        FsmMetaBlock0::decode(&buf)
    }

    pub fn read_root(&self) -> Result<FsmRootPage, SiftError> {
        let mut buf = [0u8; BLCKSZ];
        self.host.read_page(self.rel, SIFT_FSM_BLKNO, &mut buf)?;
        FsmRootPage::decode(&buf)
    }

    pub fn read_list_page(
        &self,
        blk: BlockNo,
        expected_class: u16,
    ) -> Result<FsmListPage, SiftError> {
        let mut buf = [0u8; BLCKSZ];
        self.host.read_page(self.rel, blk.as_u32(), &mut buf)?;
        FsmListPage::decode(&buf, expected_class)
    }

    pub fn load_slab_dir(&self, root: &FsmRootPage) -> Result<SlabDirectory, SiftError> {
        let max_pages = self
            .lifecycle
            .physical_nblocks(self.read_meta()?.high_water)
            .max(16) as usize;
        SlabDirectory::load(self.host, self.rel, root, max_pages)
    }

    /// Allocates one contiguous extent of `nblocks` (`1..=1024`) from the lowest
    /// fitting free class (splitting any remainder back into classes) or by
    /// advancing Block 0 `high_water` (`sift_fsm_alloc`).
    pub fn alloc_extent(
        &self,
        nblocks: u32,
        horizons: &FsmHorizons,
    ) -> Result<AllocatedExtent, SiftError> {
        check_interrupts(self.host)?;
        let cls = class_ceil(nblocks)?;
        let chosen = self.find_best_class(cls, horizons)?;
        let range = if let Some(k) = chosen {
            let popped = self.pop_class(k)?.ok_or_else(|| SiftError::CorruptIndex {
                msg: "A free run disappeared while the allocator held it.".to_owned(),
                detail: String::new(),
            })?;
            let rem = class_blocks(k) - nblocks;
            if rem > 0 {
                self.push_free_run(BlockNo::new(popped.start + nblocks), rem)?;
            }
            ExtentRange::new(BlockNo::new(popped.start), nblocks)?
        } else {
            self.extend_high_water(nblocks)?
        };
        if self.is_below_reserve()? {
            self.grow_meta(horizons)?;
        }
        self.lifecycle.on_alloc_blocks(range)
    }

    /// Allocates `nblocks` across extents of at most `chunk` blocks (`sift_fsm_alloc_stream`).
    pub fn alloc_stream(
        &self,
        mut nblocks: u64,
        chunk: u32,
        max_extents: usize,
        horizons: &FsmHorizons,
    ) -> Result<Vec<AllocatedExtent>, SiftError> {
        let chunk = chunk.clamp(1, SIFT_FSM_MAX_EXTENT);
        if nblocks > (max_extents as u64) * u64::from(chunk) {
            return Err(SiftError::limit(
                format!("a stream of {nblocks} blocks in at most {max_extents} extents"),
                "Write the stream in several parts.",
            ));
        }
        let mut out = Vec::new();
        while nblocks > 0 {
            check_interrupts(self.host)?;
            let mut want = nblocks.min(u64::from(chunk)) as u32;
            let later = ((max_extents - out.len() - 1) as u64) * u64::from(chunk);
            let minimum = if nblocks > later {
                (nblocks - later) as u32
            } else {
                1
            };
            let cls = class_ceil(want)?;
            let chosen = self.find_best_class(cls, horizons)?;
            if chosen.is_none() {
                let root = self.read_root()?;
                let reusable = root.meta.reusable_blocks();
                if reusable > 0 {
                    for j in (0..cls).rev() {
                        let cb = class_blocks(j);
                        if cb < minimum {
                            break;
                        }
                        let pieces = if j < SIFT_FSM_SMALL_CLASS {
                            SIFT_FSM_SMALL_PIECES
                        } else {
                            SIFT_FSM_REUSE_PIECES
                        };
                        if root.meta.class_free_extents[j] > 0
                            && (reusable >= nblocks || nblocks <= u64::from(pieces) * u64::from(cb))
                        {
                            want = cb;
                            break;
                        }
                    }
                }
            }
            let ext = self.alloc_extent(want, horizons)?;
            nblocks -= u64::from(ext.nblocks());
            out.push(ext);
        }
        Ok(out)
    }

    /// Allocates a bulk extent (`sift_fsm_alloc_bulk_extent`).
    pub fn alloc_bulk_extent(
        &self,
        want_blocks: u32,
        empty_only: bool,
        horizons: &FsmHorizons,
    ) -> Result<Option<(AllocatedExtent, Option<BulkRunTracker>)>, SiftError> {
        if want_blocks == 0 {
            return Ok(None);
        }
        let root = self.read_root()?;
        if !empty_only {
            let cls = class_ceil(want_blocks)?;
            if self.find_best_class(cls, horizons)?.is_some() {
                let ext = self.alloc_extent(want_blocks, horizons)?;
                return Ok(Some((ext, None)));
            }
            for k in (0..=class_floor(u64::from(want_blocks))).rev() {
                if let Some(e) = self.pop_class(k)? {
                    let range = ExtentRange::new(BlockNo::new(e.start), class_blocks(k))?;
                    let ext = self.lifecycle.on_alloc_blocks(range)?;
                    return Ok(Some((ext, None)));
                }
            }
        } else if root.meta.reusable_blocks() > 0 {
            return Ok(None);
        }
        let range = self.extend_high_water(want_blocks)?;
        let ext = self.lifecycle.on_alloc_blocks(range)?;
        let tracker = BulkRunTracker::from_fresh(vec![range]);
        Ok(Some((ext, Some(tracker))))
    }

    /// Allocates one metadata page from the slab bitmaps (`sift_fsm_alloc_meta_page`).
    pub fn alloc_meta_page(&self, horizons: &FsmHorizons) -> Result<AllocatedExtent, SiftError> {
        check_interrupts(self.host)?;
        if let Some(blk) = self.take_meta_block_tx()? {
            return self.lifecycle.on_alloc_blocks(ExtentRange::single(blk)?);
        }
        self.grow_meta(horizons)?;
        let blk = self
            .take_meta_block_tx()?
            .ok_or_else(|| SiftError::CorruptIndex {
                msg: "The allocator could not take a metadata page after growing its reserve."
                    .to_owned(),
                detail: String::new(),
            })?;
        self.lifecycle.on_alloc_blocks(ExtentRange::single(blk)?)
    }

    /// Allocates up to `SIFT_FSM_POOL_SPAN` (32) metadata pages into SHM lease slots,
    /// recording `(pool_lo, pool_mask)` on Block 1 (`sift_fsm_alloc_meta_batch`).
    pub fn alloc_meta_batch(
        &self,
        max_pages: usize,
        pool_lost: bool,
    ) -> Result<Option<Vec<LeasedPage>>, SiftError> {
        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
        let mut root = FsmRootPage::decode(tx.page(s1))?;

        let spare = root.meta.meta_free_count;
        let reserve = if root.meta.quarantine_extents > 0 || root.struct_queue.blocks > 0 {
            meta_reserve(root.slabs.len() as u32)
        } else {
            SIFT_FSM_META_GROW_RESERVE
        };
        if pool_lost && root.meta.pool_mask != 0 {
            tx.abort();
            return Ok(None);
        }
        if spare <= reserve + 1 {
            tx.abort();
            return Ok(Some(Vec::new()));
        }

        let want = max_pages
            .min(SIFT_FSM_POOL_SPAN as usize)
            .min((spare - reserve - 1) as usize);
        let mut dir = self.load_slab_dir(&root)?;
        let Some((lo, mask, owner)) = dir.take_window(&mut root, want, self.meta_move_active)?
        else {
            tx.abort();
            return Ok(Some(Vec::new()));
        };

        if owner != BlockNo::new(SIFT_FSM_BLKNO) {
            let p_idx = dir
                .page_blks
                .iter()
                .position(|&b| b == owner)
                .ok_or_else(|| SiftError::Invariant {
                    msg: "missing chain page in slab dir".to_owned(),
                })?;
            let sc = tx.register_delta(owner)?;
            dir.chain_pages[p_idx - 1].encode_into(tx.page_mut(sc), false)?;
        }
        root.meta.pool_lo = lo.as_u32();
        root.meta.pool_mask = mask;
        root.encode_into(tx.page_mut(s1), false)?;
        let _proof = tx.commit(&SiftPageValidator)?;

        let mut leased = Vec::new();
        for bit in 0..SIFT_FSM_POOL_SPAN {
            if (mask & (1u32 << bit)) != 0 {
                let blk = BlockNo::new(lo.as_u32() + bit);
                let ext = self.lifecycle.on_alloc_blocks(ExtentRange::single(blk)?)?;
                leased.push(self.lifecycle.on_lease_allocated(ext, bit)?);
            }
        }
        Ok(Some(leased))
    }

    /// Returns a leased metadata page directly to its slab bitmap (checked BEFORE WAL).
    pub fn return_leased_page(&self, page: LeasedPage) -> Result<(), SiftError> {
        let blk = page.blkno();
        self.mark_slab_blocks(&[blk], true)?;
        self.lifecycle.on_return_leased(page);
        Ok(())
    }

    /// Returns an uncommitted [`AllocatedExtent`] directly to free lists or slab
    /// bitmaps (`sift_fsm_release_unpublished`), validating against double-free BEFORE WAL.
    pub fn release_unpublished_extent(&self, ext: AllocatedExtent) -> Result<(), SiftError> {
        let range = ext.range();
        let existing = self.collect_all_held_extents()?;
        release_guard_check_unheld(&[range], &existing)?;

        let root = self.read_root()?;
        let dir = self.load_slab_dir(&root)?;
        if dir.find(&root, range.start).is_some() {
            let blks: Vec<BlockNo> = range.blocks().collect();
            self.mark_slab_blocks(&blks, true)?;
        } else {
            self.push_free_run(range.start, range.nblocks)?;
        }
        self.lifecycle.on_release_uncommitted(ext);
        Ok(())
    }

    /// Queues a committed `Live` extent into MVCC quarantine until `safe_xid`
    /// (`sift_fsm_release`), checking `release_guard` BEFORE WAL commit.
    pub fn quarantine_extent(
        &self,
        range: ExtentRange,
        safe_xid: u64,
        horizons: &FsmHorizons,
    ) -> Result<QuarantinedExtent, SiftError> {
        let existing = self.collect_all_held_extents()?;
        release_guard_check_unheld(&[range], &existing)?;
        self.enqueue_quarantine_batch(&[range], safe_xid, horizons)?;
        Ok(self.lifecycle.on_quarantine_extent(range, safe_xid))
    }

    /// Queues a `LeasedPage` into MVCC quarantine until `safe_xid`.
    pub fn quarantine_leased(
        &self,
        leased: LeasedPage,
        safe_xid: u64,
        horizons: &FsmHorizons,
    ) -> Result<QuarantinedExtent, SiftError> {
        let range = ExtentRange::single(leased.blkno())?;
        let existing = self.collect_all_held_extents()?;
        release_guard_check_unheld(&[range], &existing)?;
        self.enqueue_quarantine_batch(&[range], safe_xid, horizons)?;
        Ok(self.lifecycle.on_quarantine_leased(leased, safe_xid))
    }

    /// Directly attempts to mark a metadata block free in its slab bitmap
    /// (exposes checked double-free rejection returning `Err(CorruptIndex)` with 0 WAL).
    pub fn try_mark_meta_free_raw(&self, blk: BlockNo) -> Result<(), SiftError> {
        self.mark_slab_blocks(&[blk], true)
    }

    /// Claims a new metadata slab from data free lists or `high_water` (`sift_fsm_claim_slab`).
    pub fn claim_slab(&self) -> Result<(), SiftError> {
        check_interrupts(self.host)?;
        let root_snap = self.read_root()?;
        let want_nblocks = next_slab_blocks(&root_snap.slabs);

        let want_cls = want_nblocks.next_power_of_two().trailing_zeros() as usize;
        let mut reuse_cls: Option<usize> = None;
        for k in (1..=want_cls.min(SIFT_FSM_NCLASSES - 1)).rev() {
            if root_snap.meta.class_free_extents[k] > 0 {
                reuse_cls = Some(k);
                break;
            }
        }

        let (slab_start, slab_nblocks) = if let Some(k) = reuse_cls {
            let e = self.pop_class(k)?.ok_or_else(|| SiftError::CorruptIndex {
                msg: "slab free extent disappeared".to_owned(),
                detail: String::new(),
            })?;
            (BlockNo::new(e.start), e.nblocks.min(want_nblocks))
        } else {
            let r = self.extend_high_water(want_nblocks)?;
            self.lifecycle.on_mark_new_free_blocks(r)?;
            (r.start, r.nblocks)
        };

        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s0 = tx.register_delta(BlockNo::new(SIFT_METAPAGE_BLKNO))?;
        let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
        let mut meta = FsmMetaBlock0::decode(tx.page(s0))?;
        let mut root = FsmRootPage::decode(tx.page(s1))?;
        let mut dir = self.load_slab_dir(&root)?;

        let new_chain_blk = dir.add_slab(
            &mut root,
            slab_start,
            slab_nblocks,
            self.root_slab_cap,
            self.chain_slab_cap,
        )?;

        let mut allocated_chain_ext: Option<AllocatedExtent> = None;
        for (p, &dirty) in dir.chain_dirty.iter().enumerate() {
            if !dirty {
                continue;
            }
            let cblk = dir.page_blks[p + 1];
            if new_chain_blk == Some(cblk) {
                let ext = self.lifecycle.on_alloc_blocks(ExtentRange::single(cblk)?)?;
                let sc = tx.register_full(cblk)?;
                dir.chain_pages[p].encode_into(tx.page_mut(sc), true)?;
                allocated_chain_ext = Some(ext);
            } else {
                let sc = tx.register_delta(cblk)?;
                dir.chain_pages[p].encode_into(tx.page_mut(sc), false)?;
            }
        }

        if root.chain != 0 && (meta.common.ro_compat_flags & SIFT_ROCOMPAT_FSM_CHAIN) == 0 {
            meta.common.ro_compat_flags |= SIFT_ROCOMPAT_FSM_CHAIN;
            meta.write_into(tx.page_mut(s0), false)?;
        }
        root.encode_into(tx.page_mut(s1), false)?;
        let proof = tx.commit(&SiftPageValidator)?;
        if let Some(ext) = allocated_chain_ext {
            let _ = self
                .lifecycle
                .on_promote_live(ext, &proof, BlockOwnerKind::FsmSlab, 0);
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Internal helpers shared with `engine_check.rs`, `engine_maint.rs`, `engine_shrink.rs`
    // -----------------------------------------------------------------------

    pub(crate) fn walk_list(
        &self,
        head: BlockNo,
        size_class: u16,
        max_pages: usize,
    ) -> Result<(Vec<SiftFsmExtent>, Vec<BlockNo>), SiftError> {
        let mut out = Vec::new();
        let mut pages = Vec::new();
        let mut cur = head;
        while cur.is_valid() {
            if pages.len() >= max_pages {
                return Err(SiftError::CorruptIndex {
                    msg: "An allocator list loops.".to_owned(),
                    detail: format!("class {size_class}"),
                });
            }
            let list = self.read_list_page(cur, size_class)?;
            out.extend_from_slice(&list.entries);
            pages.push(cur);
            cur = BlockNo::new(list.next_blk);
        }
        Ok((out, pages))
    }

    pub(crate) fn collect_all_held_extents(&self) -> Result<Vec<ExtentRange>, SiftError> {
        let meta = self.read_meta()?;
        let root = self.read_root()?;
        let max_p = meta.high_water.max(16) as usize;
        let mut held = Vec::new();
        for k in 0..SIFT_FSM_NCLASSES {
            let (entries, _) =
                self.walk_list(BlockNo::new(root.meta.class_head[k]), k as u16, max_p)?;
            for e in entries {
                held.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
            }
        }
        let (q, _) = self.walk_list(
            BlockNo::new(root.meta.quarantine_head),
            SIFT_FSM_CLASS_QUEUE,
            max_p,
        )?;
        for e in q {
            held.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
        }
        let (sq, _) = walk_struct_queue(self.host, self.rel, &root, max_p)?;
        for e in sq {
            held.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
        }
        Ok(held)
    }

    fn find_best_class(
        &self,
        min_cls: usize,
        horizons: &FsmHorizons,
    ) -> Result<Option<usize>, SiftError> {
        let meta = self.read_meta()?;
        let best_fit = meta.shrink_blocked != 0;
        let mut root = self.read_root()?;
        if let Some(k) = self.pick_class_from_root(&root, min_cls, best_fit)? {
            return Ok(Some(k));
        }
        if root.meta.quarantine_extents > 0 {
            let _ = self.reclaim(horizons)?;
            root = self.read_root()?;
            if let Some(k) = self.pick_class_from_root(&root, min_cls, best_fit)? {
                return Ok(Some(k));
            }
        }
        if root_may_recycle(&root) {
            let _ = self.recycle_empty_slabs(4, false)?;
            root = self.read_root()?;
            if let Some(k) = self.pick_class_from_root(&root, min_cls, best_fit)? {
                return Ok(Some(k));
            }
        }
        Ok(None)
    }

    fn pick_class_from_root(
        &self,
        root: &FsmRootPage,
        min_cls: usize,
        best_fit: bool,
    ) -> Result<Option<usize>, SiftError> {
        let mut found: Option<usize> = None;
        let mut lowest = u32::MAX;
        for k in min_cls..SIFT_FSM_NCLASSES {
            let head = BlockNo::new(root.meta.class_head[k]);
            if !head.is_valid() || root.meta.class_free_extents[k] == 0 {
                continue;
            }
            let page = self.read_list_page(head, k as u16)?;
            if let Some(last) = page.entries.last()
                && (found.is_none() || last.start < lowest)
            {
                found = Some(k);
                if best_fit {
                    break;
                }
                lowest = last.start;
            }
        }
        Ok(found)
    }

    pub(crate) fn extend_high_water(&self, nblocks: u32) -> Result<ExtentRange, SiftError> {
        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s0 = tx.register_delta(BlockNo::new(SIFT_METAPAGE_BLKNO))?;
        let mut meta = FsmMetaBlock0::decode(tx.page(s0))?;
        let start = BlockNo::new(meta.high_water);
        high_water_check(start, nblocks)?;
        meta.high_water += nblocks;
        meta.write_into(tx.page_mut(s0), false)?;
        let _proof = tx.commit(&SiftPageValidator)?;
        ExtentRange::new(start, nblocks)
    }

    pub(crate) fn pop_class(&self, cls: usize) -> Result<Option<SiftFsmExtent>, SiftError> {
        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
        let mut root = FsmRootPage::decode(tx.page(s1))?;
        let head = BlockNo::new(root.meta.class_head[cls]);
        if !head.is_valid() && root.meta.class_free_extents[cls] == 0 {
            tx.abort();
            return Ok(None);
        }
        if !head.is_valid() || root.meta.class_free_extents[cls] == 0 {
            tx.abort();
            return Err(SiftError::CorruptIndex {
                msg: format!("The allocator has no free extent of class {cls}."),
                detail: String::new(),
            });
        }

        let sh = tx.register_delta(head)?;
        let mut hp = FsmListPage::decode(tx.page(sh), cls as u16)?;
        let popped = hp.entries.pop().ok_or_else(|| SiftError::CorruptIndex {
            msg: format!("Empty free-list head page at block {}.", head.as_u32()),
            detail: String::new(),
        })?;
        root.meta.class_free_extents[cls] -= 1;

        let mut emptied: Option<BlockNo> = None;
        if hp.entries.is_empty() {
            root.meta.class_head[cls] = hp.next_blk;
            root.window_popped(cls, head.as_u32());
            emptied = Some(head);
            let mut dir = self.load_slab_dir(&root)?;
            let owner = dir.put(&mut root, head)?;
            encode_chain_owner(&mut tx, &dir, owner, "pop_class")?;
        }
        hp.encode_into(tx.page_mut(sh), false)?;
        root.encode_into(tx.page_mut(s1), false)?;
        let _proof = tx.commit(&SiftPageValidator)?;

        if let Some(old_head) = emptied {
            self.lifecycle.on_retire_internal_page(old_head)?;
        }
        Ok(Some(popped))
    }

    pub(crate) fn push_free_run(&self, mut start: BlockNo, mut n: u32) -> Result<(), SiftError> {
        let default_h = FsmHorizons::default();
        while n > 0 {
            check_interrupts(self.host)?;
            let cls = class_floor(u64::from(n));
            let len = class_blocks(cls);
            let ext = SiftFsmExtent::new(start.as_u32(), len, 0);
            if !self.push_class_one(cls, ext)? {
                self.grow_meta(&default_h)?;
                if !self.push_class_one(cls, ext)? {
                    return Err(SiftError::CorruptIndex {
                        msg:
                            "The allocator could not enqueue a free run after growing its reserve."
                                .to_owned(),
                        detail: String::new(),
                    });
                }
            }
            start = BlockNo::new(start.as_u32() + len);
            n -= len;
        }
        Ok(())
    }

    fn push_class_one(&self, cls: usize, ext: SiftFsmExtent) -> Result<bool, SiftError> {
        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
        let mut root = FsmRootPage::decode(tx.page(s1))?;
        let head = BlockNo::new(root.meta.class_head[cls]);

        if head.is_valid() {
            let hp = self.read_list_page(head, cls as u16)?;
            if hp.entries.len() < SIFT_FSM_PAGE_CAP {
                let sh = tx.register_delta(head)?;
                let mut hp_mut = FsmListPage::decode(tx.page(sh), cls as u16)?;
                let pos = hp_mut
                    .entries
                    .iter()
                    .position(|e| e.start <= ext.start)
                    .unwrap_or(hp_mut.entries.len());
                hp_mut.entries.insert(pos, ext);
                hp_mut.encode_into(tx.page_mut(sh), false)?;
                root.meta.class_free_extents[cls] += 1;
                root.encode_into(tx.page_mut(s1), false)?;
                let _proof = tx.commit(&SiftPageValidator)?;
                return Ok(true);
            }
        }

        let mut dir = self.load_slab_dir(&root)?;
        let Some((new_blk, owner)) = dir.take(&mut root, self.meta_move_active)? else {
            tx.abort();
            return Ok(false);
        };
        encode_chain_owner(&mut tx, &dir, owner, "push_class_one")?;

        let new_ext = self
            .lifecycle
            .on_alloc_blocks(ExtentRange::single(new_blk)?)?;
        let sn = tx.register_full(new_blk)?;
        let mut list = FsmListPage::new(cls as u16, 0, head.as_u32());
        list.entries.push(ext);
        list.encode_into(tx.page_mut(sn), true)?;
        root.meta.class_head[cls] = new_blk.as_u32();
        root.meta.class_free_extents[cls] += 1;
        root.encode_into(tx.page_mut(s1), false)?;
        let proof = tx.commit(&SiftPageValidator)?;
        let _ = self
            .lifecycle
            .on_promote_live(new_ext, &proof, BlockOwnerKind::FsmPage, 0);
        Ok(true)
    }

    pub(crate) fn is_below_reserve(&self) -> Result<bool, SiftError> {
        Ok(meta_below_reserve(&self.read_root()?))
    }

    pub(crate) fn grow_meta(&self, horizons: &FsmHorizons) -> Result<(), SiftError> {
        let _ = self.reclaim_struct_batch(horizons, 64)?;
        let root = self.read_root()?;
        if root.meta.quarantine_extents > 0 {
            let _ = self.reclaim(horizons)?;
        }
        let root_after = self.read_root()?;
        if meta_below_grow_reserve(&root_after.meta) || root_after.meta.meta_free_count == 0 {
            self.claim_slab()?;
        }
        Ok(())
    }

    pub(crate) fn take_meta_block_tx(&self) -> Result<Option<BlockNo>, SiftError> {
        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
        let mut root = FsmRootPage::decode(tx.page(s1))?;
        let mut dir = self.load_slab_dir(&root)?;
        let Some((blk, owner)) = dir.take(&mut root, self.meta_move_active)? else {
            tx.abort();
            return Ok(None);
        };
        encode_chain_owner(&mut tx, &dir, owner, "take_meta_block_tx")?;
        root.encode_into(tx.page_mut(s1), false)?;
        let _proof = tx.commit(&SiftPageValidator)?;
        Ok(Some(blk))
    }

    /// Marks metadata slab blocks free or allocated in bounded WAL transactions.
    /// Rejects double-free / double-alloc with `Err(CorruptIndex)` BEFORE WAL commit.
    pub(crate) fn mark_slab_blocks(&self, blks: &[BlockNo], free: bool) -> Result<(), SiftError> {
        let mut pos = 0usize;
        while pos < blks.len() {
            let mut tx = XlogGuard::start(self.host, self.rel)?;
            let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
            let mut root = FsmRootPage::decode(tx.page(s1))?;
            let mut dir = self.load_slab_dir(&root)?;
            let mut touched_chain_blks: Vec<BlockNo> = Vec::new();

            while pos < blks.len() {
                let blk = blks[pos];
                let k = dir
                    .find(&root, blk)
                    .ok_or_else(|| SiftError::CorruptIndex {
                        msg: format!("Block {} is outside the metadata slabs.", blk.as_u32()),
                        detail: String::new(),
                    })?;
                let owner = dir.owner_blk(k);
                let is_new_chain =
                    owner != BlockNo::new(SIFT_FSM_BLKNO) && !touched_chain_blks.contains(&owner);
                if is_new_chain && (1 + touched_chain_blks.len()) >= 4 {
                    break;
                }
                if free {
                    dir.put(&mut root, blk)?;
                } else {
                    dir.claim(&mut root, blk)?;
                }
                if is_new_chain {
                    touched_chain_blks.push(owner);
                }
                pos += 1;
            }

            for owner in touched_chain_blks {
                encode_chain_owner(&mut tx, &dir, owner, "mark_slab_blocks")?;
            }
            root.encode_into(tx.page_mut(s1), false)?;
            let _proof = tx.commit(&SiftPageValidator)?;
        }
        Ok(())
    }

    pub(crate) fn open_queue_page_tx(
        &self,
        class: u16,
        select_blk: impl FnOnce(&FsmRootPage) -> u32,
    ) -> Result<
        (
            XlogGuard<'_, H>,
            sift_host::XlogSlot,
            FsmRootPage,
            sift_host::XlogSlot,
            FsmListPage,
        ),
        SiftError,
    > {
        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
        let root = FsmRootPage::decode(tx.page(s1))?;
        let qblk = BlockNo::new(select_blk(&root));
        let sq = tx.register_delta(qblk)?;
        let qp = FsmListPage::decode(tx.page(sq), class)?;
        Ok((tx, s1, root, sq, qp))
    }

    pub(crate) fn enqueue_quarantine_batch(
        &self,
        extents: &[ExtentRange],
        safe_xid: u64,
        horizons: &FsmHorizons,
    ) -> Result<(), SiftError> {
        let mut slice = extents;
        while !slice.is_empty() {
            let take = slice.len().min(SIFT_FSM_QUEUE_CAP);
            let chunk = &slice[..take];
            if !self.quarantine_has_room(take)? {
                self.prepend_quarantine_head(horizons)?;
            }
            let (mut tx, s1, mut root, sh, mut hp) =
                self.open_queue_page_tx(SIFT_FSM_CLASS_QUEUE, |r| r.meta.quarantine_head)?;

            for &e in chunk {
                hp.entries
                    .push(SiftFsmExtent::new(e.start.as_u32(), e.nblocks, safe_xid));
                root.meta.quarantine_blocks += u64::from(e.nblocks);
                root.meta.quarantine_extents += 1;
                quarantine_note(&mut root.root_v2, safe_xid);
            }
            hp.flags |= SIFT_FSM_PAGE_DIRECTORY;
            if hp.directory.is_none() {
                hp.directory = Some(SiftQueueDirectory::default());
            }
            hp.encode_into(tx.page_mut(sh), false)?;
            root.encode_into(tx.page_mut(s1), false)?;
            let _proof = tx.commit(&SiftPageValidator)?;
            slice = &slice[take..];
        }
        Ok(())
    }

    fn quarantine_has_room(&self, n: usize) -> Result<bool, SiftError> {
        let root = self.read_root()?;
        let head = BlockNo::new(root.meta.quarantine_head);
        if !head.is_valid() {
            return Ok(false);
        }
        let hp = self.read_list_page(head, SIFT_FSM_CLASS_QUEUE)?;
        Ok(hp.entries.len() + n <= SIFT_FSM_QUEUE_CAP
            && (hp.directory.is_some() || !BlockNo::new(hp.next_blk).is_valid()))
    }

    fn prepend_quarantine_head(&self, horizons: &FsmHorizons) -> Result<(), SiftError> {
        for attempt in 0..2 {
            let root_pre = self.read_root()?;
            let mut forest = QueueForest::load(
                self.host,
                self.rel,
                BlockNo::new(root_pre.meta.quarantine_head),
            )?;

            let mut tx = XlogGuard::start(self.host, self.rel)?;
            let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
            let mut root = FsmRootPage::decode(tx.page(s1))?;
            let mut dir = self.load_slab_dir(&root)?;
            let Some((new_blk, owner)) = dir.take(&mut root, self.meta_move_active)? else {
                tx.abort();
                if attempt == 0 {
                    self.grow_meta(horizons)?;
                    continue;
                }
                return Err(SiftError::CorruptIndex {
                    msg: "The allocator could not prepend a quarantine page after growing its reserve."
                        .to_owned(),
                    detail: String::new(),
                });
            };
            encode_chain_owner(&mut tx, &dir, owner, "prepend_quarantine_head")?;

            let new_ext = self
                .lifecycle
                .on_alloc_blocks(ExtentRange::single(new_blk)?)?;
            let sn = tx.register_full(new_blk)?;
            let mut page = FsmListPage::new(
                SIFT_FSM_CLASS_QUEUE,
                SIFT_FSM_PAGE_DEFERRED,
                root.meta.quarantine_head,
            );
            forest.push(new_blk, &mut page)?;
            page.encode_into(tx.page_mut(sn), true)?;
            if !BlockNo::new(root.meta.quarantine_head).is_valid() {
                root.meta.quarantine_tail = new_blk.as_u32();
            }
            root.meta.quarantine_head = new_blk.as_u32();
            root.encode_into(tx.page_mut(s1), false)?;
            let proof = tx.commit(&SiftPageValidator)?;
            let _ = self
                .lifecycle
                .on_promote_live(new_ext, &proof, BlockOwnerKind::FsmPage, 0);
            return Ok(());
        }
        Ok(())
    }
}

pub(crate) fn encode_chain_owner<H: Host>(
    tx: &mut XlogGuard<'_, H>,
    dir: &SlabDirectory,
    owner: BlockNo,
    ctx: &str,
) -> Result<(), SiftError> {
    if owner == BlockNo::new(SIFT_FSM_BLKNO) {
        return Ok(());
    }
    let p_idx = dir
        .page_blks
        .iter()
        .position(|&b| b == owner)
        .ok_or_else(|| SiftError::Invariant {
            msg: format!("missing chain page in {ctx}"),
        })?;
    let sc = tx.register_delta(owner)?;
    dir.chain_pages[p_idx - 1].encode_into(tx.page_mut(sc), false)?;
    Ok(())
}
