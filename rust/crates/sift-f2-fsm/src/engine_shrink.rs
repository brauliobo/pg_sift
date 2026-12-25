//! Slab recycling, suffix trimming, list rehoming, standby-aware tail shrink
//! (`rc18`), and orphan sweep on [`FsmEngine`].

use sift_f2_wire::caps::SIFT_ROCOMPAT_FSM_CHAIN;
use sift_f2_wire::page::{SIFT_FSM_BLKNO, SIFT_METAPAGE_BLKNO};
use sift_host::{
    BlockNo, BlockOwnerKind, ExtentRange, Host, SiftError, SiftPageValidator, XlogGuard,
    check_interrupts,
};

use crate::engine::FsmEngine;
use crate::lifecycle::BlockLifecycleHooks;
use crate::pages::{FsmChainPage, FsmListPage, FsmMetaBlock0, FsmRootPage};
use crate::quarantine::{
    FsmHorizons, TailCoarse, standby_feedback_pinned, tail_enough, tail_shrink_horizons,
    xid_is_valid,
};
use crate::slab::{SlabDirectory, slab_free_count, slab_is_free, slab_table_find};
use crate::slab_reclaim::{plan_empty_slabs, plan_suffix_trims};
use crate::struct_queue::walk_struct_queue;
use crate::sweep::{
    OrphanHints, RelLocator, SweepAbortReason, SweepPlan, check_orphans_safe, compute_orphan_runs,
};
use crate::wire::{
    INVALID_FULL_XID, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_NCLASSES,
    SiftShrinkBlock,
};

/// Result of `FsmEngine::tail_shrink` (`SiftTailShrinkResult`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TailShrinkResult {
    pub blocks_truncated: u64,
    pub new_high_water: u32,
    pub lock_skipped: bool,
    pub standby_skipped: bool,
}

/// Result of `FsmEngine::sweep_orphans`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SweepResult {
    Swept {
        blocks_freed: u64,
        quarantined: bool,
    },
    Aborted(SweepAbortReason),
}

impl<H: Host, L: BlockLifecycleHooks> FsmEngine<'_, H, L> {
    /// Recycles empty slabs back to the data zone or lowers `high_water` if at EOF
    /// (`sift_fsm_recycle_slabs_batch`).
    pub fn recycle_empty_slabs(&self, limit: usize, truncating: bool) -> Result<u32, SiftError> {
        let meta = self.read_meta()?;
        let root = self.read_root()?;
        let dir = self.load_slab_dir(&root)?;
        let victims = plan_empty_slabs(
            &dir,
            &root,
            BlockNo::new(meta.high_water),
            truncating,
            limit,
        );
        let mut returned = 0u32;

        for v in victims {
            check_interrupts(self.host)?;
            let mut tx = XlogGuard::start(self.host, self.rel)?;
            let s0 = tx.register_delta(BlockNo::new(SIFT_METAPAGE_BLKNO))?;
            let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
            let mut wmeta = FsmMetaBlock0::decode(tx.page(s0))?;
            let mut wroot = FsmRootPage::decode(tx.page(s1))?;
            let at_end = v.start.as_u32() + v.nblocks == wmeta.high_water;
            let loss = if v.lone_host {
                v.nblocks - 1
            } else {
                v.nblocks
            };

            if v.owner_blk == BlockNo::new(SIFT_FSM_BLKNO) {
                let Some(at) = slab_table_find(&wroot.slabs, v.start) else {
                    tx.abort();
                    continue;
                };
                wroot.slabs.remove(at);
            } else if v.lone_host {
                let sc = tx.register_delta(v.owner_blk)?;
                let cp = FsmChainPage::decode(v.owner_blk, tx.page(sc))?;
                let next_chain = cp.chain;
                if v.prev_blk == BlockNo::new(SIFT_FSM_BLKNO) {
                    wroot.chain = next_chain;
                } else {
                    let sp = tx.register_delta(v.prev_blk)?;
                    let mut pcp = FsmChainPage::decode(v.prev_blk, tx.page(sp))?;
                    pcp.chain = next_chain;
                    pcp.encode_into(tx.page_mut(sp), false)?;
                }
                if wroot.chain == 0 {
                    wmeta.common.ro_compat_flags &= !SIFT_ROCOMPAT_FSM_CHAIN;
                }
                wroot.chain_stamp = wroot.chain_stamp.wrapping_add(1);
            } else {
                let sc = tx.register_delta(v.owner_blk)?;
                let mut cp = FsmChainPage::decode(v.owner_blk, tx.page(sc))?;
                let Some(at) = slab_table_find(&cp.slabs, v.start) else {
                    tx.abort();
                    continue;
                };
                cp.slabs.remove(at);
                cp.encode_into(tx.page_mut(sc), false)?;
                wroot.chain_stamp = wroot.chain_stamp.wrapping_add(1);
            }

            wroot.meta.meta_free_count -= loss;
            wroot.encode_into(tx.page_mut(s1), false)?;
            if at_end {
                wmeta.high_water = v.start.as_u32();
            }
            wmeta.write_into(tx.page_mut(s0), false)?;
            let _proof = tx.commit(&SiftPageValidator)?;

            if v.lone_host {
                self.lifecycle.on_retire_internal_page(v.owner_blk)?;
            }
            if !at_end {
                self.push_free_run(v.start, v.nblocks)?;
            }
            returned += v.nblocks;
        }
        Ok(returned)
    }

    /// Trims unused suffixes off populated slabs (`sift_fsm_trim_slab_suffixes`).
    pub fn trim_slab_suffixes(&self, limit: usize) -> Result<u32, SiftError> {
        let meta = self.read_meta()?;
        let root = self.read_root()?;
        let dir = self.load_slab_dir(&root)?;
        let victims = plan_suffix_trims(&dir, &root, BlockNo::new(meta.high_water), limit);
        let mut returned = 0u32;

        for v in victims {
            check_interrupts(self.host)?;
            let trim = v.old_nblocks - v.keep;
            let mut tx = XlogGuard::start(self.host, self.rel)?;
            let s0 = tx.register_delta(BlockNo::new(SIFT_METAPAGE_BLKNO))?;
            let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
            let mut wmeta = FsmMetaBlock0::decode(tx.page(s0))?;
            let mut wroot = FsmRootPage::decode(tx.page(s1))?;
            let at_end = v.start.as_u32() + v.old_nblocks == wmeta.high_water;

            let trimmed = if v.owner_blk == BlockNo::new(SIFT_FSM_BLKNO) {
                trim_slab_bits(&mut wroot.slabs, v.start, v.keep, v.old_nblocks)
            } else {
                let sc = tx.register_delta(v.owner_blk)?;
                let mut cp = FsmChainPage::decode(v.owner_blk, tx.page(sc))?;
                let ok = trim_slab_bits(&mut cp.slabs, v.start, v.keep, v.old_nblocks);
                if ok {
                    cp.encode_into(tx.page_mut(sc), false)?;
                    wroot.chain_stamp = wroot.chain_stamp.wrapping_add(1);
                }
                ok
            };
            if !trimmed {
                tx.abort();
                continue;
            }

            wroot.meta.meta_free_count -= trim;
            wroot.encode_into(tx.page_mut(s1), false)?;
            if at_end {
                wmeta.high_water = v.start.as_u32() + v.keep;
                wmeta.write_into(tx.page_mut(s0), false)?;
            }
            let _proof = tx.commit(&SiftPageValidator)?;

            if !at_end {
                self.push_free_run(BlockNo::new(v.start.as_u32() + v.keep), trim)?;
            }
            returned += trim;
        }
        Ok(returned)
    }

    /// Rehomes allocator list/queue pages at `>= from` into lower free slab pages
    /// (`sift_fsm_rehome_lists` in `rehome.c`).
    pub fn rehome_lists(&self, from: BlockNo) -> Result<u32, SiftError> {
        let mut moved = 0u32;
        for cls in 0..=(SIFT_FSM_CLASS_STRUCT_Q as usize) {
            let root = self.read_root()?;
            let mut prev = BlockNo::INVALID;
            let mut blk = BlockNo::new(if cls == SIFT_FSM_CLASS_STRUCT_Q as usize {
                root.struct_queue.head
            } else if cls == SIFT_FSM_CLASS_QUEUE as usize {
                root.meta.quarantine_head
            } else {
                root.meta.class_head[cls]
            });

            while blk.is_valid() {
                let next = BlockNo::new(self.read_list_page(blk, cls as u16)?.next_blk);
                let at = if blk >= from {
                    let dst = self.rehome_list_page(cls, prev, blk)?;
                    if dst != blk {
                        moved += 1;
                    }
                    dst
                } else {
                    blk
                };
                prev = at;
                blk = next;
            }
        }
        Ok(moved)
    }

    fn rehome_list_page(
        &self,
        cls: usize,
        prev: BlockNo,
        blk: BlockNo,
    ) -> Result<BlockNo, SiftError> {
        let old_page = self.read_list_page(blk, cls as u16)?;
        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
        let mut root = FsmRootPage::decode(tx.page(s1))?;

        if cls == SIFT_FSM_CLASS_QUEUE as usize
            && old_page.directory.is_some()
            && (root.meta.quarantine_head != blk.as_u32()
                || root.meta.quarantine_tail != blk.as_u32())
        {
            tx.abort();
            return Ok(blk);
        }

        let mut dir = self.load_slab_dir(&root)?;
        let Some((to, take_owner)) = dir.take(&mut root, true)? else {
            tx.abort();
            return Ok(blk);
        };
        if to >= blk {
            tx.abort();
            return Ok(blk);
        }
        crate::engine::encode_chain_owner(&mut tx, &dir, take_owner, "rehome_list_page")?;

        let new_ext = self.lifecycle.on_alloc_blocks(ExtentRange::single(to)?)?;
        let sn = tx.register_full(to)?;
        let mut copy = old_page;
        copy.encode_into(tx.page_mut(sn), true)?;

        if prev.is_valid() {
            let sp = tx.register_delta(prev)?;
            let mut pp = FsmListPage::decode(tx.page(sp), cls as u16)?;
            pp.next_blk = to.as_u32();
            pp.encode_into(tx.page_mut(sp), false)?;
        } else if cls == SIFT_FSM_CLASS_STRUCT_Q as usize {
            root.struct_queue.head = to.as_u32();
        } else if cls == SIFT_FSM_CLASS_QUEUE as usize {
            root.meta.quarantine_head = to.as_u32();
        } else {
            root.meta.class_head[cls] = to.as_u32();
        }
        root.window_forget(cls);
        if cls == SIFT_FSM_CLASS_STRUCT_Q as usize && root.struct_queue.tail == blk.as_u32() {
            root.struct_queue.tail = to.as_u32();
        }
        if cls == SIFT_FSM_CLASS_QUEUE as usize && root.meta.quarantine_tail == blk.as_u32() {
            root.meta.quarantine_tail = to.as_u32();
        }

        root.encode_into(tx.page_mut(s1), false)?;
        let proof = tx.commit(&SiftPageValidator)?;
        let _ = self
            .lifecycle
            .on_promote_live(new_ext, &proof, BlockOwnerKind::FsmPage, 0);

        self.mark_slab_blocks(&[blk], true)?;
        self.lifecycle.on_retire_internal_page(blk)?;
        Ok(to)
    }

    /// Standby-aware tail shrink (`sift_fsm_tail_shrink`), preserving all `rc18`
    /// fixes (`standby_feedback_pinned`, `relocated` exclusive bypass, coarse guard).
    pub fn tail_shrink(
        &self,
        horizons: &FsmHorizons,
        relocated: bool,
    ) -> Result<TailShrinkResult, SiftError> {
        let meta = self.read_meta()?;
        if horizons.standby_blocks_tail() {
            self.note_shrink_outcome(SiftShrinkBlock::Standby, false)?;
            return Ok(TailShrinkResult {
                blocks_truncated: 0,
                new_high_water: meta.high_water,
                lock_skipped: false,
                standby_skipped: true,
            });
        }

        let root = self.read_root()?;
        let nblocks = self.lifecycle.physical_nblocks(meta.high_water);
        let coarse = TailCoarse::from_root(&root, meta.high_water, nblocks);
        if !coarse.eligible(meta.high_water, relocated) {
            self.note_shrink_outcome(SiftShrinkBlock::Open, false)?;
            return Ok(TailShrinkResult {
                blocks_truncated: 0,
                new_high_water: meta.high_water,
                lock_skipped: false,
                standby_skipped: false,
            });
        }

        let standby = if horizons.standby_streams {
            horizons.standby_lag_xid
        } else {
            INVALID_FULL_XID
        };
        let _ = self.reclaim(horizons)?;

        let peek = self.quarantine_peek(horizons)?;
        if standby_feedback_pinned(horizons, &peek) {
            self.note_shrink_outcome(SiftShrinkBlock::Lock, false)?;
            return Ok(TailShrinkResult {
                blocks_truncated: 0,
                new_high_water: self.read_meta()?.high_water,
                lock_skipped: true,
                standby_skipped: false,
            });
        }

        if horizons.vacuum_reading {
            self.note_shrink_outcome(SiftShrinkBlock::Lock, false)?;
            return Ok(TailShrinkResult {
                blocks_truncated: 0,
                new_high_water: self.read_meta()?.high_water,
                lock_skipped: true,
                standby_skipped: false,
            });
        }

        let (_cut_h, lock_h) = tail_shrink_horizons(
            relocated,
            horizons.standby_conflicts,
            standby,
            horizons.next_xid,
        );

        let old_hw = self.read_meta()?.high_water;
        let (_freed, new_hw) = self.reclaim_inner(
            horizons,
            true,
            false,
            relocated && self.is_index,
            Some((old_hw, lock_h)),
        )?;

        let truncated = u64::from(old_hw.saturating_sub(new_hw));
        let did_cut = truncated > 0 && tail_enough(truncated, old_hw, relocated);
        if !did_cut && truncated > 0 {
            let mut tx = XlogGuard::start(self.host, self.rel)?;
            let s0 = tx.register_delta(BlockNo::new(SIFT_METAPAGE_BLKNO))?;
            let mut wmeta = FsmMetaBlock0::decode(tx.page(s0))?;
            wmeta.high_water = old_hw;
            wmeta.write_into(tx.page_mut(s0), false)?;
            let _proof = tx.commit(&SiftPageValidator)?;
            self.push_free_run(BlockNo::new(new_hw), truncated as u32)?;
            self.note_shrink_outcome(SiftShrinkBlock::Open, false)?;
            return Ok(TailShrinkResult {
                blocks_truncated: 0,
                new_high_water: old_hw,
                lock_skipped: false,
                standby_skipped: false,
            });
        }

        self.note_shrink_outcome(SiftShrinkBlock::Open, did_cut)?;
        Ok(TailShrinkResult {
            blocks_truncated: if did_cut { truncated } else { 0 },
            new_high_water: if did_cut { new_hw } else { old_hw },
            lock_skipped: false,
            standby_skipped: false,
        })
    }

    fn note_shrink_outcome(&self, blocked: SiftShrinkBlock, cut: bool) -> Result<(), SiftError> {
        let meta = self.read_meta()?;
        if !cut && meta.shrink_blocked == blocked as u16 {
            return Ok(());
        }
        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s0 = tx.register_delta(BlockNo::new(SIFT_METAPAGE_BLKNO))?;
        let mut wmeta = FsmMetaBlock0::decode(tx.page(s0))?;
        wmeta.shrink_blocked = blocked as u16;
        if cut {
            wmeta.last_shrink_at = wmeta.last_shrink_at.saturating_add(1);
        }
        wmeta.write_into(tx.page_mut(s0), false)?;
        let _proof = tx.commit(&SiftPageValidator)?;
        Ok(())
    }

    /// Sweeps blocks below `high_water` not named by `live_extents`, FSM lists,
    /// quarantine, structural queue, or free slab bitmaps (`sift_fsm_sweep_orphans`).
    pub fn sweep_orphans(
        &self,
        live_extents: &[ExtentRange],
        hints: &OrphanHints,
        loc: RelLocator,
        horizons: &FsmHorizons,
    ) -> Result<SweepResult, SiftError> {
        let hint_snap = hints.read(loc);
        let meta = self.read_meta()?;
        let root = self.read_root()?;
        let dir = self.load_slab_dir(&root)?;

        let sorted_slabs: Vec<_> = (0..dir.total_slabs())
            .map(|k| *dir.slab_at(&root, k))
            .collect();
        let named = self.collect_sweep_named(&meta, &root, &dir, live_extents)?;
        let plan = compute_orphan_runs(meta.high_water, &named, &sorted_slabs)?;

        let (orphans, total_blocks) = match plan {
            SweepPlan::Aborted(reason) => return Ok(SweepResult::Aborted(reason)),
            SweepPlan::Complete {
                orphans,
                total_blocks,
            } => (orphans, total_blocks),
        };

        if let Err(reason) = check_orphans_safe(
            meta.high_water,
            total_blocks,
            root.meta.swept_start,
            hints.shm_life(),
            hint_snap.is_pending(),
            || {
                let Ok(m2) = self.read_meta() else {
                    return false;
                };
                let Ok(r2) = self.read_root() else {
                    return false;
                };
                let Ok(d2) = self.load_slab_dir(&r2) else {
                    return false;
                };
                let s2: Vec<_> = (0..d2.total_slabs()).map(|k| *d2.slab_at(&r2, k)).collect();
                let Ok(n2) = self.collect_sweep_named(&m2, &r2, &d2, live_extents) else {
                    return false;
                };
                match compute_orphan_runs(m2.high_water, &n2, &s2) {
                    Ok(SweepPlan::Complete {
                        orphans: o2,
                        total_blocks: b2,
                    }) => m2 == meta && r2 == root && o2 == orphans && b2 == total_blocks,
                    _ => false,
                }
            },
        ) {
            return Ok(SweepResult::Aborted(reason));
        }

        let standby_quarantine = horizons.standby_streams && xid_is_valid(horizons.next_xid);
        if !orphans.is_empty() {
            if standby_quarantine {
                let safexid = horizons.next_xid;
                self.enqueue_quarantine_batch(&orphans, safexid, horizons)?;
                for range in &orphans {
                    for blk in range.blocks() {
                        self.lifecycle.on_sweep_orphan_block(blk, Some(safexid))?;
                    }
                }
            } else {
                for range in &orphans {
                    if dir.find(&root, range.start).is_some() {
                        let blks: Vec<BlockNo> = range.blocks().collect();
                        self.mark_slab_blocks(&blks, true)?;
                    } else {
                        self.push_free_run(range.start, range.nblocks)?;
                    }
                    for blk in range.blocks() {
                        self.lifecycle.on_sweep_orphan_block(blk, None)?;
                    }
                }
            }
        }

        let mut tx = XlogGuard::start(self.host, self.rel)?;
        let s1 = tx.register_delta(BlockNo::new(SIFT_FSM_BLKNO))?;
        let mut wroot = FsmRootPage::decode(tx.page(s1))?;
        wroot.meta.swept_start = hints.shm_life();
        wroot.meta.pool_lo = 0;
        wroot.meta.pool_mask = 0;
        wroot.encode_into(tx.page_mut(s1), false)?;
        let _proof = tx.commit(&SiftPageValidator)?;

        hints.clear(loc, hint_snap);
        Ok(SweepResult::Swept {
            blocks_freed: total_blocks,
            quarantined: standby_quarantine,
        })
    }

    fn collect_sweep_named(
        &self,
        meta: &FsmMetaBlock0,
        root: &FsmRootPage,
        dir: &SlabDirectory,
        live_extents: &[ExtentRange],
    ) -> Result<Vec<ExtentRange>, SiftError> {
        let mut named = Vec::new();
        named.push(ExtentRange::single(BlockNo::new(SIFT_METAPAGE_BLKNO))?);
        named.push(ExtentRange::single(BlockNo::new(SIFT_FSM_BLKNO))?);
        named.extend_from_slice(live_extents);

        for &cblk in dir.page_blks.iter().skip(1) {
            named.push(ExtentRange::single(cblk)?);
        }

        for k in 0..dir.total_slabs() {
            let s = dir.slab_at(root, k);
            if slab_free_count(s) == 0 {
                continue;
            }
            let mut b = 0u32;
            while b < s.nblocks {
                if slab_is_free(s, BlockNo::new(s.start + b)) {
                    let run_start = s.start + b;
                    let mut run_len = 1u32;
                    while b + run_len < s.nblocks
                        && slab_is_free(s, BlockNo::new(s.start + b + run_len))
                    {
                        run_len += 1;
                    }
                    named.push(ExtentRange::new(BlockNo::new(run_start), run_len)?);
                    b += run_len;
                } else {
                    b += 1;
                }
            }
        }

        let max_p = meta.high_water.max(16) as usize;
        for k in 0..SIFT_FSM_NCLASSES {
            let (entries, pages) =
                self.walk_list(BlockNo::new(root.meta.class_head[k]), k as u16, max_p)?;
            for p in pages {
                named.push(ExtentRange::single(p)?);
            }
            for e in entries {
                named.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
            }
        }
        let (q, qpages) = self.walk_list(
            BlockNo::new(root.meta.quarantine_head),
            SIFT_FSM_CLASS_QUEUE,
            max_p,
        )?;
        for p in qpages {
            named.push(ExtentRange::single(p)?);
        }
        for e in q {
            named.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
        }
        let (sq, spages) = walk_struct_queue(self.host, self.rel, root, max_p)?;
        for p in spages {
            named.push(ExtentRange::single(p)?);
        }
        for e in sq {
            named.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
        }
        Ok(named)
    }
}

fn trim_slab_bits(
    slabs: &mut [crate::wire::SiftFsmSlab],
    start: BlockNo,
    keep: u32,
    old_nblocks: u32,
) -> bool {
    let Some(at) = slab_table_find(slabs, start) else {
        return false;
    };
    slabs[at].nblocks = keep;
    for b in keep..old_nblocks {
        slabs[at].free[(b / 64) as usize] &= !(1u64 << (b % 64));
    }
    true
}
