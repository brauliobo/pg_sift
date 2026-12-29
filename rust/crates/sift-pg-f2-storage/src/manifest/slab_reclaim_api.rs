use super::pg_io::{CFsmCtx, pg_call_res, sift_f2_pg_rel_locator};
use crate::c::sift_host_limit_get;
use crate::f2::manifest::fsm::rehome_coalesce::sift_fsm_meta_move_active;
use crate::f2::storage::common::pg_rs_call;
use crate::manifest::fsm::ops::{
    CRsEmptyVictim, CRsHostMovePlan, CRsSuffixVictim, sift_rs_fsm_plan_empty_slabs,
    sift_rs_fsm_plan_host_move, sift_rs_fsm_plan_online_reclaim, sift_rs_fsm_plan_suffix_trims,
};
use crate::manifest::fsm::rt::{sift_fsm_ctx_exclusive, sift_fsm_high_water};
use crate::manifest::fsm::rt_struct::{
    exec_empty_victim_rs, exec_host_move_rs, exec_suffix_victim_rs,
};
use crate::manifest::fsm::slab_sweep::{
    CRsRelLocator, sift_rs_fsm_online_reclaim_neg_record, sift_rs_fsm_patch_plan_prev,
    sift_rs_fsm_rehome_sparse_lists_with_floor,
};
use core::ffi::c_void;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::HostRel;
use sift_host::BlockNo;
use sift_pg_base::pg::frame::pg_result;
const SIFT_FSM_RECYCLE_PLAN_MAX: usize = 64;
const SIFT_FSM_SUFFIX_PLAN_MAX: usize = 32;
const SIFT_FSM_SPARSE_SCAN_MAX: i64 = 64;
/// Atomic-backed C-ABI mirror of `SiftFsmRecycleCounters` (`src/core/f2/meta.h`, 40 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CAtomicFsmRecycleCounters {
    pub slabs_recycled: AtomicU64,
    pub suffix_blocks_recycled: AtomicU64,
    pub pages_recycled: AtomicU64,
    pub sparse_pages_rehomed: AtomicU64,
    pub dir_scans: AtomicU64,
}
#[unsafe(no_mangle)]
pub static sift_fsm_recycle_counters: CAtomicFsmRecycleCounters = CAtomicFsmRecycleCounters {
    slabs_recycled: AtomicU64::new(0),
    suffix_blocks_recycled: AtomicU64::new(0),
    pages_recycled: AtomicU64::new(0),
    sparse_pages_rehomed: AtomicU64::new(0),
    dir_scans: AtomicU64::new(0),
};
unsafe fn ctx_info(c: *mut CFsmCtx) -> (*mut c_void, *const CRsRelLocator, u32, bool) {
    unsafe {
        let ctx = &*c.cast::<CFsmCtx>();
        let loc = sift_f2_pg_rel_locator(ctx.rel).cast::<CRsRelLocator>();
        let hw = sift_fsm_high_water(c.cast::<CFsmCtx>());
        (ctx.rel.cast(), loc, hw, ctx.keep_empty)
    }
}
unsafe fn relocate_empty_chain_host(c: *mut c_void) -> bool {
    unsafe {
        let (rel, _, hw, _) = ctx_info(c.cast());
        let mut plan = CRsHostMovePlan {
            owner_blk: u32::MAX,
            prev_blk: 0,
            target_start: 0,
        };
        {
            pg_result(rel.cast(), || {
                sift_rs_fsm_plan_host_move(rel.cast(), hw, &mut plan)
            });
        }
        if plan.owner_blk == u32::MAX {
            return false;
        }
        pg_call_res(rel.cast(), || exec_host_move_rs(c.cast(), &plan))
    }
}
#[inline]
fn note_dir_scan(scanned: bool) {
    if scanned {
        sift_fsm_recycle_counters
            .dir_scans
            .fetch_add(1, Ordering::Relaxed);
    }
}
unsafe fn run_plan<F>(c: *mut c_void, f: F) -> (u32, bool)
where
    F: FnOnce(
        *mut HostRel,
        u32,
        *mut u32,
        *mut bool,
        *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus,
{
    unsafe {
        let mut nplan = 0u32;
        let mut scanned = false;
        let (rel, _, hw, _) = ctx_info(c.cast());
        {
            pg_rs_call(rel.cast(), |eb| {
                f(rel.cast(), hw, &mut nplan, &mut scanned, eb)
            });
        }
        note_dir_scan(scanned);
        (nplan, scanned)
    }
}
unsafe fn exec_empty_plan(
    c: *mut c_void,
    plan: &mut [CRsEmptyVictim],
    truncating: bool,
) -> (u32, bool) {
    unsafe {
        let mut batch_got = 0u32;
        let nplan = plan.len();
        for i in 0..nplan {
            let (rel, _, _, _) = ctx_info(c.cast());
            let got = pg_call_res(rel.cast(), || {
                exec_empty_victim_rs(c.cast(), &plan[i], truncating)
            });
            if got == u32::MAX {
                return (batch_got, true);
            }
            sift_fsm_recycle_counters
                .slabs_recycled
                .fetch_add(1, Ordering::Relaxed);
            sift_fsm_recycle_counters
                .pages_recycled
                .fetch_add(u64::from(got), Ordering::Relaxed);
            batch_got = batch_got.wrapping_add(got);
            if plan[i].lone_host {
                sift_rs_fsm_patch_plan_prev(plan, i as u32);
            }
        }
        (batch_got, false)
    }
}

unsafe fn exec_suffix_plan(c: *mut c_void, plan: &[CRsSuffixVictim]) -> u32 {
    unsafe {
        let mut returned = 0u32;
        for victim in plan {
            let (rel, _, _, _) = ctx_info(c.cast());
            let got = pg_call_res(rel.cast(), || exec_suffix_victim_rs(c.cast(), victim));
            if got > 0 {
                sift_fsm_recycle_counters
                    .suffix_blocks_recycled
                    .fetch_add(u64::from(got), Ordering::Relaxed);
                sift_fsm_recycle_counters
                    .pages_recycled
                    .fetch_add(u64::from(got), Ordering::Relaxed);
            }
            returned = returned.wrapping_add(got);
        }
        returned
    }
}

pub unsafe fn sift_fsm_recycle_slabs_batch(c: *mut c_void, limit: u32, truncating: bool) -> u32 {
    unsafe {
        let mut returned = 0u32;
        let mut left = limit;
        while left > 0 {
            let mut plan = [CRsEmptyVictim::default(); SIFT_FSM_RECYCLE_PLAN_MAX];
            let cap = left.min(SIFT_FSM_RECYCLE_PLAN_MAX as u32);
            let (nplan, _) = run_plan(c, |rel, hw, out_n, out_sc, eb| {
                sift_rs_fsm_plan_empty_slabs(
                    rel,
                    hw,
                    truncating,
                    plan.as_mut_ptr(),
                    cap,
                    out_n,
                    out_sc,
                    eb,
                )
            });
            if nplan == 0 {
                if truncating && relocate_empty_chain_host(c) {
                    continue;
                }
                break;
            }
            let (batch_got, aborted) = exec_empty_plan(c, &mut plan[..nplan as usize], truncating);
            returned = returned.wrapping_add(batch_got);
            if aborted {
                return returned;
            }
            if nplan < cap {
                if truncating && relocate_empty_chain_host(c) {
                    continue;
                }
                break;
            }
            left -= nplan;
        }
        returned
    }
}
pub(crate) unsafe fn sift_fsm_trim_slab_suffixes(c: *mut c_void, limit: u32) -> u32 {
    unsafe {
        let mut plan = [CRsSuffixVictim::default(); SIFT_FSM_SUFFIX_PLAN_MAX];
        let cap = limit.min(SIFT_FSM_SUFFIX_PLAN_MAX as u32);
        let (nplan, _) = run_plan(c, |rel, hw, out_n, out_sc, eb| {
            sift_rs_fsm_plan_suffix_trims(rel, hw, plan.as_mut_ptr(), cap, out_n, out_sc, eb)
        });
        exec_suffix_plan(c, &plan[..nplan as usize])
    }
}
unsafe fn sift_fsm_rehome_sparse_lists_inner(
    c: *mut c_void,
    max_pages: u32,
    prefetched_floor: Option<Option<BlockNo>>,
    out_parked: Option<&mut bool>,
) -> u32 {
    unsafe {
        let mut moved = 0u32;
        let mut scanned = false;
        let scan_max =
            sift_host_limit_get(c"fsm_sparse_scan".as_ptr(), SIFT_FSM_SPARSE_SCAN_MAX) as u32;
        let (rel, loc, hw, _) = ctx_info(c.cast());
        pg_result(rel.cast(), || {
            sift_rs_fsm_rehome_sparse_lists_with_floor(
                c,
                rel.cast(),
                loc,
                hw,
                max_pages,
                scan_max,
                prefetched_floor,
                &mut moved,
                &mut scanned,
                out_parked,
            )
        });
        if scanned {
            sift_fsm_recycle_counters
                .dir_scans
                .fetch_add(1, Ordering::Relaxed);
        }
        sift_fsm_recycle_counters
            .sparse_pages_rehomed
            .fetch_add(u64::from(moved), Ordering::Relaxed);
        moved
    }
}
pub unsafe fn sift_fsm_recycle_and_trim_slabs(c: *mut CFsmCtx, limit: u32) -> u32 {
    unsafe {
        let (rel, _, _, keep_empty) = ctx_info(c);
        if keep_empty || sift_fsm_meta_move_active(rel.cast()) {
            return 0;
        }
        sift_fsm_ctx_exclusive(c.cast::<CFsmCtx>());
        let got = sift_fsm_recycle_slabs_batch(c.cast(), limit, false);
        got.wrapping_add(sift_fsm_trim_slab_suffixes(c.cast(), limit))
    }
}
pub unsafe fn sift_fsm_reclaim_online_slabs(c: *mut c_void, limit: u32) -> u32 {
    unsafe {
        let (rel, loc, hw, keep_empty) = ctx_info(c.cast());
        if keep_empty || sift_fsm_meta_move_active(rel.cast()) {
            return 0;
        }
        sift_fsm_ctx_exclusive(c.cast::<CFsmCtx>());
        let empty_cap = limit.min(SIFT_FSM_RECYCLE_PLAN_MAX as u32);
        let suffix_cap = limit.min(SIFT_FSM_SUFFIX_PLAN_MAX as u32);
        let mut plan = pg_call_res(rel.cast(), || {
            sift_rs_fsm_plan_online_reclaim(rel.cast(), loc, hw, empty_cap, suffix_cap)
        });
        note_dir_scan(plan.scanned);
        if !plan.scanned {
            return 0;
        }
        if !plan.empty.is_empty() {
            let nplan = plan.empty.len() as u32;
            let (mut empty_got, aborted) = exec_empty_plan(c, &mut plan.empty, false);
            if aborted {
                return empty_got;
            }
            if nplan == empty_cap && limit > empty_cap {
                empty_got = empty_got.wrapping_add(sift_fsm_recycle_slabs_batch(
                    c,
                    limit - empty_cap,
                    false,
                ));
            }
            return empty_got.wrapping_add(sift_fsm_trim_slab_suffixes(c, limit));
        }
        if !plan.suffix.is_empty() {
            let suffix_got = exec_suffix_plan(c, &plan.suffix);
            if suffix_got > 0 {
                return suffix_got;
            }
        }
        let mut sparse_parked = false;
        let sparse_moved = sift_fsm_rehome_sparse_lists_inner(
            c,
            8,
            Some(plan.sparse_floor),
            Some(&mut sparse_parked),
        );
        if sparse_moved > 0 {
            return sift_fsm_recycle_and_trim_slabs(c.cast(), limit);
        }
        if plan.root_lsn != 0 && (plan.sparse_floor.is_none() || sparse_parked) {
            sift_rs_fsm_online_reclaim_neg_record(loc, plan.root_lsn, hw);
        }
        0
    }
}
