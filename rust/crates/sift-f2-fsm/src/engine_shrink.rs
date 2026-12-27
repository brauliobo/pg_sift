//! Slab recycling, suffix trimming, list rehoming, standby-aware tail shrink
//! (`rc18`), and orphan sweep on [`FsmEngine`].

use sift_f2_wire::caps::SIFT_ROCOMPAT_FSM_CHAIN;
use sift_f2_wire::page::{SIFT_FSM_BLKNO, SIFT_METAPAGE_BLKNO};
use sift_host::{BlockNo, Host, SiftError, SiftPageValidator, XlogGuard, check_interrupts};

use crate::engine::FsmEngine;
use crate::lifecycle::BlockLifecycleHooks;
use crate::pages::{FsmChainPage, FsmMetaBlock0, FsmRootPage};
use crate::slab::slab_table_find;
use crate::slab_reclaim::{plan_empty_slabs, plan_suffix_trims};

/// Result of `FsmEngine::tail_shrink` (`SiftTailShrinkResult`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TailShrinkResult {
    pub blocks_truncated: u64,
    pub new_high_water: u32,
    pub lock_skipped: bool,
    pub standby_skipped: bool,
}

impl<H: Host, L: BlockLifecycleHooks> FsmEngine<'_, H, L> {
    /// Recycles empty slabs back to the data zone or lowers `high_water` if at EOF
    /// (`sift_fsm_recycle_slabs_batch`).
    pub(crate) fn recycle_empty_slabs(
        &self,
        limit: usize,
        truncating: bool,
    ) -> Result<u32, SiftError> {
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
    pub(crate) fn trim_slab_suffixes(&self, limit: usize) -> Result<u32, SiftError> {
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
