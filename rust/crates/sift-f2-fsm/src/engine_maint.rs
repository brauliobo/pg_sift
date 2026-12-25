//! Structural queue retire/drain (bit-51 `SIFT_F24_FSM_STRUCT_HEAD`) and
//! MVCC reclaim/coalesce operations on [`FsmEngine`].

use sift_f2_wire::caps::{SIFT_F2_FMT_2_4, SIFT_F24_FSM_STRUCT_HEAD};
use sift_f2_wire::page::{SIFT_FSM_BLKNO, SIFT_METAPAGE_BLKNO};
use sift_host::{
    BlockNo, BlockOwnerKind, ExtentRange, Host, QuarantinedExtent, SiftError, SiftPageValidator,
    XlogGuard, check_interrupts,
};

use crate::coalesce::{MergeSplitPlan, release_guard_check_unheld};
use crate::engine::FsmEngine;
use crate::lifecycle::BlockLifecycleHooks;
use crate::pages::{FsmListPage, FsmMetaBlock0, FsmRootPage};
use crate::quarantine::{FsmHorizons, QueueForest, quarantine_lag, quarantine_note, xid_matured};
use crate::slab_reclaim::{slabs_drop, slabs_idle};
use crate::struct_queue::{
    StructQueueDrainDecision, append_struct_entries, evaluate_struct_head_drain,
    record_replay_fence,
};
use crate::wire::{
    INVALID_FULL_XID, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_NCLASSES,
    SIFT_FSM_PAGE_CAP, SIFT_FSM_PAGE_DEFERRED, SIFT_FSM_QUEUE_CAP, SIFT_FSM_ROOT_SLABS,
    SiftFsmExtent, SiftFsmRootV2, class_blocks,
};

impl<H: Host, L: BlockLifecycleHooks> FsmEngine<'_, H, L> {
    /// Retires single-block structural pages into `SIFT_FSM_CLASS_STRUCT_Q`
    /// under a newly advanced `struct_epoch`, checking `release_guard` BEFORE WAL.
    pub fn retire_structural(
        &self,
        blocks: &[BlockNo],
        horizons: &FsmHorizons,
    ) -> Result<(u64, Vec<QuarantinedExtent>), SiftError> {
        if blocks.is_empty() {
            return Ok((0, Vec::new()));
        }
        let ranges: Vec<ExtentRange> = blocks
            .iter()
            .map(|&b| ExtentRange::single(b))
            .collect::<Result<_, _>>()?;
        let existing = self.collect_all_held_extents()?;
        release_guard_check_unheld(&ranges, &existing)?;

        let mut remaining = blocks;
        let mut last_epoch = 0u64;
        let mut quarantined = Vec::with_capacity(blocks.len());

        while !remaining.is_empty() {
            let take = remaining.len().min(SIFT_FSM_PAGE_CAP);
            let chunk = &remaining[..take];
            if !self.struct_tail_has_room(take)? {
                self.prepare_struct_tail(horizons)?;
            }

            let (mut tx, s1, mut root, st, mut tail_page) =
                self.open_queue_page_tx(SIFT_FSM_CLASS_STRUCT_Q, |r| r.struct_queue.tail)?;

            root.struct_queue.struct_epoch = root.struct_queue.struct_epoch.saturating_add(1);
            let epoch = root.struct_queue.struct_epoch;
            last_epoch = epoch;

            append_struct_entries(
                &mut tail_page,
                chunk,
                epoch,
                horizons.f24_ext_write_allowed,
                horizons.format_version,
            )?;
            tail_page.encode_into(tx.page_mut(st), false)?;
            root.struct_queue.extents += chunk.len() as u32;
            root.struct_queue.blocks += chunk.len() as u64;
            root.encode_into(tx.page_mut(s1), false)?;
            let _proof = tx.commit(&SiftPageValidator)?;

            for &blk in chunk {
                quarantined.push(
                    self.lifecycle
                        .on_quarantine_extent(ExtentRange::single(blk)?, epoch),
                );
            }
            remaining = &remaining[take..];
        }
        Ok((last_epoch, quarantined))
    }

    fn struct_tail_has_room(&self, n: usize) -> Result<bool, SiftError> {
        let root = self.read_root()?;
        let tail = BlockNo::new(root.struct_queue.tail);
        if !tail.is_valid() {
            return Ok(false);
        }
        let page = self.read_list_page(tail, SIFT_FSM_CLASS_STRUCT_Q)?;
        Ok(page.entries.len() + n <= SIFT_FSM_PAGE_CAP)
    }

    fn prepare_struct_tail(&self, horizons: &FsmHorizons) -> Result<(), SiftError> {
        if self.read_root()?.meta.meta_free_count == 0 {
            self.grow_meta(horizons)?;
        }
        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
        let mut root = FsmRootPage::decode(tx.page(s1))?;
        let mut dir = self.load_slab_dir(&root)?;
        let Some((new_blk, owner)) = dir.take(&mut root, self.meta_move_active)? else {
            tx.abort();
            return Err(SiftError::CorruptIndex {
                msg: "the allocator reserves a page for the structural queue".to_owned(),
                detail: String::new(),
            });
        };
        crate::engine::encode_chain_owner(&mut tx, &dir, owner, "prepare_struct_tail")?;

        let prev_tail = BlockNo::new(root.struct_queue.tail);
        if prev_tail.is_valid() {
            let st = tx.register_delta(prev_tail)?;
            let mut tp = FsmListPage::decode(tx.page(st), SIFT_FSM_CLASS_STRUCT_Q)?;
            tp.next_blk = new_blk.as_u32();
            tp.encode_into(tx.page_mut(st), false)?;
        } else {
            root.struct_queue.head = new_blk.as_u32();
        }
        root.struct_queue.tail = new_blk.as_u32();

        let new_ext = self
            .lifecycle
            .on_alloc_blocks(ExtentRange::single(new_blk)?)?;
        let sn = tx.register_full(new_blk)?;
        let mut np = FsmListPage::new(
            SIFT_FSM_CLASS_STRUCT_Q,
            SIFT_FSM_PAGE_DEFERRED,
            BlockNo::INVALID.as_u32(),
        );
        np.encode_into(tx.page_mut(sn), true)?;
        root.encode_into(tx.page_mut(s1), false)?;
        let proof = tx.commit(&SiftPageValidator)?;
        let _ = self
            .lifecycle
            .on_promote_live(new_ext, &proof, BlockOwnerKind::FsmPage, 0);
        Ok(())
    }

    /// Reclaims up to `max_pages` matured structural pages, honoring structural
    /// reader epochs, standby replay fences, and bit-51 (`SIFT_F24_FSM_STRUCT_HEAD`).
    pub fn reclaim_struct_batch(
        &self,
        horizons: &FsmHorizons,
        max_pages: u32,
    ) -> Result<u64, SiftError> {
        if horizons.struct_epoch_floor == 0 || max_pages == 0 {
            return Ok(0);
        }
        let mut freed = 0u64;
        let drain_tail = max_pages == u32::MAX;
        let mut cached_root_lsn: Option<u64> = None;

        while freed < u64::from(max_pages) {
            check_interrupts(self.host)?;
            let meta = self.read_meta()?;
            let root = self.read_root()?;
            let head_blk = BlockNo::new(root.struct_queue.head);
            if !head_blk.is_valid() {
                break;
            }
            let root_lsn = *cached_root_lsn.get_or_insert(root.page_lsn);
            let head_page = self.read_list_page(head_blk, SIFT_FSM_CLASS_STRUCT_Q)?;
            let limit = (u64::from(max_pages) - freed) as usize;

            let decision = evaluate_struct_head_drain(
                &root,
                &head_page,
                head_blk,
                limit,
                horizons.struct_epoch_floor,
                horizons.standby_replay_lsn,
                root_lsn,
                drain_tail,
                horizons.f24_ext_write_allowed,
                horizons.format_version,
                meta.common.format_minor,
                meta.common.compat_flags,
            );

            match decision {
                StructQueueDrainDecision::Empty
                | StructQueueDrainDecision::BlockedByReader { .. }
                | StructQueueDrainDecision::BlockedByReplay {
                    freshly_fenced: false,
                    ..
                } => break,
                StructQueueDrainDecision::BlockedByReplay {
                    freshly_fenced: true,
                    ..
                } => {
                    self.commit_struct_replay_fence(
                        head_blk,
                        root_lsn,
                        horizons.standby_replay_lsn,
                    )?;
                    break;
                }
                StructQueueDrainDecision::NeedHeadCapBit51 { .. } => {
                    self.enable_struct_head_bit51()?;
                    continue;
                }
                StructQueueDrainDecision::Drain {
                    reclaimable,
                    unlink_head,
                    advance_head_pad,
                    freshly_fenced,
                    ..
                } => {
                    let step = self.apply_struct_head_drain(
                        head_blk,
                        reclaimable,
                        unlink_head,
                        advance_head_pad,
                        freshly_fenced,
                        root_lsn,
                        horizons.standby_replay_lsn,
                    )?;
                    if step == 0 {
                        break;
                    }
                    freed += step;
                }
            }
        }
        Ok(freed)
    }

    fn enable_struct_head_bit51(&self) -> Result<(), SiftError> {
        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s0 = tx.register_delta(BlockNo::new(SIFT_METAPAGE_BLKNO))?;
        let mut meta = FsmMetaBlock0::decode(tx.page(s0))?;
        if meta.common.format_minor < SIFT_F2_FMT_2_4 {
            meta.common.format_minor = SIFT_F2_FMT_2_4;
        }
        meta.common.compat_flags |= SIFT_F24_FSM_STRUCT_HEAD;
        meta.write_into(tx.page_mut(s0), false)?;
        let _proof = tx.commit(&SiftPageValidator)?;
        Ok(())
    }

    fn commit_struct_replay_fence(
        &self,
        head_blk: BlockNo,
        root_lsn: u64,
        replayed_lsn: u64,
    ) -> Result<(), SiftError> {
        let head_page = self.read_list_page(head_blk, SIFT_FSM_CLASS_STRUCT_Q)?;
        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
        let mut root = FsmRootPage::decode(tx.page(s1))?;
        if root.slabs.len() > SIFT_FSM_ROOT_SLABS {
            tx.abort();
            return Err(SiftError::Prereq {
                msg: "root slab table full before replay fence".to_owned(),
                detail: String::new(),
                hint: "Spill a root slab first.".to_owned(),
            });
        }
        if record_replay_fence(
            &mut root,
            &head_page,
            root_lsn,
            head_page.page_lsn,
            replayed_lsn,
        ) {
            root.encode_into(tx.page_mut(s1), false)?;
            let _proof = tx.commit(&SiftPageValidator)?;
        } else {
            tx.abort();
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_struct_head_drain(
        &self,
        head_blk: BlockNo,
        reclaimable: usize,
        unlink_head: bool,
        advance_head_pad: bool,
        freshly_fenced: bool,
        root_lsn: u64,
        replayed_lsn: u64,
    ) -> Result<u64, SiftError> {
        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
        let mut root = FsmRootPage::decode(tx.page(s1))?;
        let sh = tx.register_delta(head_blk)?;
        let mut hp = FsmListPage::decode(tx.page(sh), SIFT_FSM_CLASS_STRUCT_Q)?;
        let mut dir = self.load_slab_dir(&root)?;

        if freshly_fenced {
            let _ = record_replay_fence(&mut root, &hp, root_lsn, hp.page_lsn, replayed_lsn);
        }

        let mut reclaimed_meta = Vec::new();
        let mut reclaimed_data = Vec::new();
        let mut touched_chains: Vec<BlockNo> = Vec::new();
        let mut actual = 0usize;

        if reclaimable > 0 && !hp.entries.is_empty() {
            let first_in_slab = dir.find(&root, BlockNo::new(hp.entries[0].start)).is_some();
            for e in hp.entries.iter().take(reclaimable) {
                let blk = BlockNo::new(e.start);
                let in_slab = dir.find(&root, blk).is_some();
                if in_slab != first_in_slab {
                    break;
                }
                if in_slab {
                    let k = dir.find(&root, blk).ok_or_else(|| SiftError::Invariant {
                        msg: "slab vanished during struct drain".to_owned(),
                    })?;
                    let owner = dir.owner_blk(k);
                    let new_chain =
                        owner != BlockNo::new(SIFT_FSM_BLKNO) && !touched_chains.contains(&owner);
                    if new_chain && (2 + touched_chains.len()) >= 4 {
                        break;
                    }
                    dir.put(&mut root, blk)?;
                    if new_chain {
                        touched_chains.push(owner);
                    }
                    reclaimed_meta.push(blk);
                } else {
                    reclaimed_data.push(blk);
                }
                actual += 1;
            }
        }

        let can_unlink = unlink_head && actual == hp.entries.len();
        let mut unlinked = false;
        if can_unlink {
            let k = dir
                .find(&root, head_blk)
                .ok_or_else(|| SiftError::CorruptIndex {
                    msg: format!("structural head block {} outside slabs", head_blk.as_u32()),
                    detail: String::new(),
                })?;
            let owner = dir.owner_blk(k);
            let new_chain =
                owner != BlockNo::new(SIFT_FSM_BLKNO) && !touched_chains.contains(&owner);
            if !new_chain || (2 + touched_chains.len()) < 4 {
                root.struct_queue.head = hp.next_blk;
                if !BlockNo::new(root.struct_queue.head).is_valid() {
                    root.struct_queue.tail = BlockNo::INVALID.as_u32();
                }
                dir.put(&mut root, head_blk)?;
                if new_chain {
                    touched_chains.push(owner);
                }
                unlinked = true;
            }
        }

        if actual == 0 && !unlinked && !freshly_fenced {
            tx.abort();
            return Ok(0);
        }

        hp.entries.drain(0..actual);
        if hp.entries.is_empty() {
            hp.struct_head = 0;
        } else if advance_head_pad {
            hp.struct_head += actual as u32;
        } else {
            hp.struct_head = 0;
        }
        root.struct_queue.extents -= actual as u32;
        root.struct_queue.blocks -= actual as u64;

        for owner in touched_chains {
            crate::engine::encode_chain_owner(&mut tx, &dir, owner, "apply_struct_head_drain")?;
        }

        hp.encode_into(tx.page_mut(sh), false)?;
        root.encode_into(tx.page_mut(s1), false)?;
        let _proof = tx.commit(&SiftPageValidator)?;

        for blk in reclaimed_meta {
            self.lifecycle.on_free_quarantined_block(blk);
        }
        for blk in reclaimed_data {
            self.push_free_run(blk, 1)?;
            self.lifecycle.on_free_quarantined_block(blk);
        }
        if unlinked {
            self.lifecycle.on_retire_internal_page(head_blk)?;
        }
        Ok((actual as u64) + u64::from(unlinked))
    }

    /// Reclaims matured structural and MVCC quarantine extents (`sift_fsm_reclaim`).
    pub fn reclaim(&self, horizons: &FsmHorizons) -> Result<u64, SiftError> {
        self.reclaim_inner(horizons, false, false, false, None)
            .map(|(freed, _)| freed)
    }

    /// Exclusive-lock reclaim (`sift_fsm_reclaim_exclusive`).
    pub fn reclaim_exclusive(
        &self,
        horizons: &FsmHorizons,
        keep_empty: bool,
    ) -> Result<u64, SiftError> {
        self.reclaim_inner(horizons, true, keep_empty, false, None)
            .map(|(freed, _)| freed)
    }

    pub(crate) fn reclaim_inner(
        &self,
        horizons: &FsmHorizons,
        exclusive: bool,
        keep_empty: bool,
        trim_inner: bool,
        cut_hw: Option<(u32, u64)>,
    ) -> Result<(u64, u32), SiftError> {
        let mut total_freed = self.reclaim_struct_batch(horizons, u32::MAX)?;
        if cut_hw.is_some() {
            let _ = self.recycle_empty_slabs(usize::MAX, true)?;
        }

        let meta = self.read_meta()?;
        let root = self.read_root()?;
        let max_p = meta.high_water.max(16) as usize;
        let nblocks = self.lifecycle.physical_nblocks(meta.high_water);
        let dir = self.load_slab_dir(&root)?;

        let standby_h = match cut_hw {
            Some((_, lock_h)) => lock_h,
            None => {
                if exclusive && horizons.standby_streams {
                    horizons.standby_lag_xid
                } else {
                    INVALID_FULL_XID
                }
            }
        };
        let lag = quarantine_lag(
            nblocks,
            root.meta.quarantine_blocks,
            horizons.standby_lag_xid,
        );

        let (q_entries, old_q_pages) = self.walk_list(
            BlockNo::new(root.meta.quarantine_head),
            SIFT_FSM_CLASS_QUEUE,
            max_p,
        )?;

        let mut pending: Vec<SiftFsmExtent> = Vec::new();
        let mut pending_blocks = 0u64;
        let mut pending_summary = SiftFsmRootV2::default();
        let mut matured_data: Vec<ExtentRange> = Vec::new();
        let mut matured_meta: Vec<BlockNo> = Vec::new();

        for q in q_entries {
            if xid_matured(
                exclusive,
                standby_h,
                horizons.horizon_xid,
                lag,
                horizons.vacuum_reading,
                q.fence,
            ) {
                let range = ExtentRange::new(BlockNo::new(q.start), q.nblocks)?;
                if dir.find(&root, range.start).is_some() {
                    matured_meta.extend(range.blocks());
                } else {
                    matured_data.push(range);
                }
                total_freed += u64::from(q.nblocks);
            } else {
                pending_blocks += u64::from(q.nblocks);
                quarantine_note(&mut pending_summary, q.fence);
                pending.push(q);
            }
        }

        let idle_slabs = if let Some((hw, _)) = cut_hw {
            slabs_idle(&root, BlockNo::new(hw), trim_inner, self.is_index)
        } else {
            Vec::new()
        };

        if matured_data.is_empty()
            && matured_meta.is_empty()
            && idle_slabs.is_empty()
            && cut_hw.is_none()
        {
            if !keep_empty {
                let _ = self.recycle_empty_slabs(usize::MAX, false)?;
                let _ = self.trim_slab_suffixes(usize::MAX)?;
            }
            return Ok((total_freed, meta.high_water));
        }

        let mut listed: Vec<ExtentRange> = Vec::new();
        let mut old_list_pages: Vec<BlockNo> = Vec::new();
        for k in 0..SIFT_FSM_NCLASSES {
            let (entries, pages) =
                self.walk_list(BlockNo::new(root.meta.class_head[k]), k as u16, max_p)?;
            old_list_pages.extend(pages);
            for e in entries {
                listed.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
            }
        }

        let mut added = matured_data.clone();
        for idle in &idle_slabs {
            added.push(ExtentRange::new(BlockNo::new(idle.start), idle.nblocks)?);
        }

        let mut plan = MergeSplitPlan::merge(&listed, &added)?;
        let cut_blk = if let Some((hw, _)) = cut_hw {
            let start = plan.tail_start(BlockNo::new(hw), None);
            if start.as_u32() < hw {
                Some(start)
            } else {
                None
            }
        } else {
            None
        };
        plan.split_into_classes(&listed, None, cut_blk);

        let mut need_pages = pending.len().div_ceil(SIFT_FSM_QUEUE_CAP);
        for k in 0..SIFT_FSM_NCLASSES {
            need_pages += plan.by_class[k].len().div_ceil(SIFT_FSM_PAGE_CAP);
        }
        while (self.read_root()?.meta.meta_free_count as usize) < need_pages + 1 {
            self.claim_slab()?;
        }

        let mut new_page_blks = Vec::with_capacity(need_pages);
        for _ in 0..need_pages {
            let blk = self
                .take_meta_block_tx()?
                .ok_or_else(|| SiftError::CorruptIndex {
                    msg: "failed to allocate replacement list page during reclaim".to_owned(),
                    detail: String::new(),
                })?;
            new_page_blks.push(blk);
        }

        let mut cursor = 0usize;
        let mut new_heads = [BlockNo::INVALID.as_u32(); SIFT_FSM_NCLASSES];
        for (k, starts) in plan.by_class.iter().enumerate() {
            let npages = starts.len().div_ceil(SIFT_FSM_PAGE_CAP);
            if npages == 0 {
                continue;
            }
            let page_slice = &new_page_blks[cursor..cursor + npages];
            cursor += npages;
            new_heads[k] = page_slice[npages - 1].as_u32();

            for p in (0..npages).rev() {
                let first = p * SIFT_FSM_PAGE_CAP;
                let cnt = (starts.len() - first).min(SIFT_FSM_PAGE_CAP);
                let blk = page_slice[p];
                let next = if p > 0 {
                    page_slice[p - 1].as_u32()
                } else {
                    BlockNo::INVALID.as_u32()
                };
                let ext = self.lifecycle.on_alloc_blocks(ExtentRange::single(blk)?)?;
                let mut tx = XlogGuard::start(self.host, self.rel)?;
                let slot = tx.register_full(blk)?;
                let mut lp = FsmListPage::new(k as u16, 0, next);
                for j in (0..cnt).rev() {
                    lp.entries.push(SiftFsmExtent::new(
                        starts[first + j].as_u32(),
                        class_blocks(k),
                        0,
                    ));
                }
                lp.encode_into(tx.page_mut(slot), true)?;
                let proof = tx.commit(&SiftPageValidator)?;
                let _ = self
                    .lifecycle
                    .on_promote_live(ext, &proof, BlockOwnerKind::FsmPage, 0);
            }
        }

        let mut new_qhead = BlockNo::INVALID.as_u32();
        let mut new_qtail = BlockNo::INVALID.as_u32();
        let q_npages = pending.len().div_ceil(SIFT_FSM_QUEUE_CAP);
        if q_npages > 0 {
            let q_slice = &new_page_blks[cursor..cursor + q_npages];
            new_qhead = q_slice[0].as_u32();
            new_qtail = q_slice[q_npages - 1].as_u32();
            let mut forest = QueueForest::default();
            for p in (0..q_npages).rev() {
                let first = p * SIFT_FSM_QUEUE_CAP;
                let cnt = (pending.len() - first).min(SIFT_FSM_QUEUE_CAP);
                let blk = q_slice[p];
                let next = forest
                    .trees
                    .last()
                    .map(|t| t.blk.as_u32())
                    .unwrap_or(BlockNo::INVALID.as_u32());
                let ext = self.lifecycle.on_alloc_blocks(ExtentRange::single(blk)?)?;
                let mut tx = XlogGuard::start(self.host, self.rel)?;
                let slot = tx.register_full(blk)?;
                let mut qp = FsmListPage::new(SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DEFERRED, next);
                qp.entries.extend_from_slice(&pending[first..first + cnt]);
                forest.push(blk, &mut qp)?;
                qp.encode_into(tx.page_mut(slot), true)?;
                let proof = tx.commit(&SiftPageValidator)?;
                let _ = self
                    .lifecycle
                    .on_promote_live(ext, &proof, BlockOwnerKind::FsmPage, 0);
            }
        }

        let final_hw = cut_blk.map(BlockNo::as_u32).unwrap_or(meta.high_water);
        {
            let mut tx = XlogGuard::start(self.host, self.rel)?;
            let s0 = if cut_blk.is_some() {
                Some(tx.register_delta(BlockNo::new(SIFT_METAPAGE_BLKNO))?)
            } else {
                None
            };
            let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
            let mut wroot = FsmRootPage::decode(tx.page(s1))?;
            slabs_drop(&mut wroot, &idle_slabs);
            for (k, &head) in new_heads.iter().enumerate() {
                wroot.meta.class_head[k] = head;
                wroot.window_forget(k);
                wroot.meta.class_free_extents[k] = plan.by_class[k].len() as u32;
            }
            wroot.meta.quarantine_head = new_qhead;
            wroot.meta.quarantine_tail = new_qtail;
            wroot.meta.quarantine_extents = pending.len() as u32;
            wroot.meta.quarantine_blocks = pending_blocks;
            wroot.root_v2.quarantine_min_safexid = pending_summary.quarantine_min_safexid;
            wroot.root_v2.quarantine_min_count = pending_summary.quarantine_min_count;
            wroot.encode_into(tx.page_mut(s1), false)?;
            if let (Some(slot0), Some(cut)) = (s0, cut_blk) {
                let mut wmeta = FsmMetaBlock0::decode(tx.page(slot0))?;
                wmeta.high_water = cut.as_u32();
                wmeta.write_into(tx.page_mut(slot0), false)?;
            }
            let _proof = tx.commit(&SiftPageValidator)?;
        }

        if !matured_meta.is_empty() {
            self.mark_slab_blocks(&matured_meta, true)?;
            for blk in matured_meta {
                self.lifecycle.on_free_quarantined_block(blk);
            }
        }
        for range in matured_data {
            for blk in range.blocks() {
                self.lifecycle.on_free_quarantined_block(blk);
            }
        }
        let mut old_pages = old_q_pages;
        old_pages.extend(old_list_pages);
        if !old_pages.is_empty() {
            self.mark_slab_blocks(&old_pages, true)?;
            for blk in old_pages {
                self.lifecycle.on_retire_internal_page(blk)?;
            }
        }

        if cut_hw.is_none() && !keep_empty {
            let _ = self.recycle_empty_slabs(usize::MAX, false)?;
            let _ = self.trim_slab_suffixes(usize::MAX)?;
        }

        Ok((total_freed, final_hw))
    }
}
