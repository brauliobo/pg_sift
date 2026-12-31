//! Rewrites the free lists as a whole: joins neighbors, returns matured releases and finds the tail to cut.

use crate::f2::manifest::edit::Lock;
use crate::f2::manifest::fsm::rehome_coalesce::meta_move_active;
use crate::f2::manifest::fsm::rt::{FsmCtx, read_list_page, read_root, set_high_water};
use crate::f2::manifest::fsm::rt_chain::read_chain_page;
use crate::f2::manifest::fsm::rt_lists::slab_mark;
use crate::f2::manifest::fsm::rt_slab::claim_slab;
use crate::f2::manifest::fsm::rt_struct::payload_replayed;
use crate::f2::manifest::fsm::test_limit;
use crate::f2::manifest::fsm_quarantine::quarantine_lag;
use crate::f2::manifest::pg_io::{
    pg_check_interrupts, rel_nblocks, sift_f2_pg_bridge_fence, sift_f2_pg_newlog_write, sift_f2_pg_rel_is_index,
    sift_f2_pg_wal_conflict,
};
use crate::f2::manifest::slab_reclaim_api::recycle_slabs_batch;
use crate::manifest::core_f2_wrap_f2i::sift_fsm_repack_phase_visit;
use core::cell::RefCell;
use sift_abi::HostRel;
use sift_f2_fsm::repack::{RepackCommit, RepackEnv, RepackHost, RepackMode, RepackVisit, repack_lists};
use sift_f2_fsm::wire::SIFT_FSM_ROOT_SLABS;
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;

struct PgRepackHost<'c, 'r> {
    ctx: RefCell<&'c mut FsmCtx<'r>>,
    rel: &'r HostRel,
    standby_lag: u64,
}

impl RepackHost for PgRepackHost<'_, '_> {
    fn check_interrupts(&self) -> Result<(), SiftError> {
        pg_check_interrupts()
    }
    fn high_water(&self) -> Result<u32, SiftError> {
        self.ctx.borrow().high_water()
    }
    fn read_root(&self) -> Result<[u8; BLCKSZ], SiftError> {
        Ok(**read_root(self.rel, Lock::Share)?.page())
    }
    fn read_chain_page(&self, blk: u32) -> Result<[u8; BLCKSZ], SiftError> {
        Ok(**read_chain_page(self.rel, blk, Lock::Share)?.page())
    }
    fn read_list_page(&self, blk: u32, cls: u16) -> Result<[u8; BLCKSZ], SiftError> {
        Ok(**read_list_page(self.rel, blk, cls, Lock::Share)?.page())
    }
    fn quarantine_lag(&self, held: u64) -> Result<u64, SiftError> {
        quarantine_lag(self.rel, held, self.standby_lag)
    }
    fn bridge_fenced(&self, start: u32, nblocks: u32, safexid: u64) -> Result<bool, SiftError> {
        Ok(sift_f2_pg_bridge_fence(self.rel, start, nblocks, safexid)? != 0)
    }
    fn wal_snapshot_conflict(&self, max_matured: u64) -> Result<(), SiftError> {
        sift_f2_pg_wal_conflict(self.rel, max_matured)
    }
    fn claim_slab(&self) -> Result<(), SiftError> {
        claim_slab(&mut self.ctx.borrow_mut())
    }
    fn recycle_tail_slabs(&self) -> Result<(), SiftError> {
        recycle_slabs_batch(&mut self.ctx.borrow_mut(), u32::MAX, true).map(|_| ())
    }
    fn commit_repack(&self, commit: &RepackCommit) -> Result<(), SiftError> {
        slab_mark(self.rel, &commit.take_chain, false)?;
        sift_f2_pg_newlog_write(self.rel, &commit.new_blks, &commit.new_imgs)?;
        let mut ctx = self.ctx.borrow_mut();
        let mut x = ctx.change()?;
        if commit.new_hw.is_some() {
            x.register_kept()?;
        }
        let root = x.register(read_root(self.rel, Lock::Exclusive)?)?;
        x.page_mut(root)[8..].copy_from_slice(&commit.new_root[8..]);
        if let Some(high_water) = commit.new_hw {
            set_high_water(&mut x, high_water)?;
        }
        x.finish()?;
        slab_mark(self.rel, &commit.put_chain, true)
    }
    fn phase_visit(&self, visit: RepackVisit) {
        sift_fsm_repack_phase_visit(match visit {
            RepackVisit::RepackLists => 0,
            RepackVisit::PlanSlabMove => 1,
            RepackVisit::FinishRun => 2,
            RepackVisit::MergeRuns => 3,
            RepackVisit::SplitRuns => 4,
            RepackVisit::QueueSummarize => 5,
            RepackVisit::NewlogWrite => 6,
            RepackVisit::RootWrite => 7,
        });
    }
}

/// Rewrites the lists. Returns the blocks it freed, and the new end of the used blocks when `want_hw` asks for it.
pub(crate) fn repack(c: &mut FsmCtx<'_>, want_hw: bool, mode: RepackMode) -> Result<(u64, u32), SiftError> {
    let rel = c.rel;
    let is_index = sift_f2_pg_rel_is_index(rel);
    let env = RepackEnv {
        replayed: (c.exclusive && c.standby_horizon == 0) || payload_replayed(rel, c.meta()?, 0),
        exclusive: c.exclusive,
        vacuum_reading: c.vacuum_reading,
        trim_inner_slabs: c.trim_inner_slabs,
        is_index,
        is_relation: !is_index,
        meta_move_active: meta_move_active(rel),
        max_root_slabs: test_limit(c"fsm_root_slabs", SIFT_FSM_ROOT_SLABS as i64) as u32,
        nblocks: rel_nblocks(rel)?,
        horizon: c.horizon,
        standby_horizon: c.standby_horizon,
        standby_lag: c.standby_lag,
    };
    let host = PgRepackHost { standby_lag: c.standby_lag, ctx: RefCell::new(c), rel };
    repack_lists(&host, &env, want_hw, mode)
}
