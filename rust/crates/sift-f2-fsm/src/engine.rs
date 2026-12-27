//! Core WAL-transactional Format 2 FSM engine (`FsmEngine`): init, extent
//! allocation, metadata slab/lease-batch allocation, release & quarantine.

use sift_f2_wire::caps::SIFT_ROCOMPAT_FSM_CHAIN;
use sift_f2_wire::page::{BLCKSZ, SIFT_FSM_BLKNO, SIFT_METAPAGE_BLKNO};
use sift_host::{
    AllocatedExtent, BlockNo, BlockOwnerKind, ExtentRange, Host, RelHandle, ShadowDisk, SiftError,
    SiftPageValidator, XlogGuard, check_interrupts,
};

use crate::lifecycle::{BlockLifecycleHooks, NoopLifecycle, ShadowDiskLifecycle};
use crate::pages::{FsmListPage, FsmMetaBlock0, FsmRootPage};
use crate::quarantine::FsmHorizons;
use crate::slab::{
    SlabDirectory, meta_below_grow_reserve, meta_below_reserve, next_slab_blocks, root_may_recycle,
};
use crate::wire::{
    SIFT_FSM_CHAIN_SLABS, SIFT_FSM_NCLASSES, SIFT_FSM_PAGE_CAP, SIFT_FSM_ROOT_SLABS, SiftFsmExtent,
    class_blocks, class_ceil, class_floor, high_water_check,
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

impl<'a> FsmEngine<'a, ShadowDisk, ShadowDiskLifecycle<'a>> {}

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

    pub(crate) fn read_list_page(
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

    /// Claims a new metadata slab from data free lists or `high_water` (`sift_fsm_claim_slab`).
    pub(crate) fn claim_slab(&self) -> Result<(), SiftError> {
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
