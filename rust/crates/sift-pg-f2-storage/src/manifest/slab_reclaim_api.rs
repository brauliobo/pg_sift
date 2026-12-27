//! Direct C-ABI entrypoints for FSM empty-slab recycling, suffix trimming,
//! and online sparse list-page repacking (replaces `src/core/f2/fsm/slab_reclaim.c`).

use core::ffi::c_void;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_pg_base::pg::frame::pg_result;

use sift_abi::HostRel;

use crate::c::sift_host_limit_get;
use crate::f2::manifest::fsm::rehome_coalesce::sift_fsm_meta_move_active;
use crate::f2::storage::common::pg_rs_call;

use super::pg_io::{CFsmCtx, pg_call_res, sift_f2_pg_rel_locator};
use crate::manifest::fsm::ops::CRsEmptyVictim;
use crate::manifest::fsm::ops::CRsHostMovePlan;
use crate::manifest::fsm::ops::CRsSuffixVictim;
use crate::manifest::fsm::ops::sift_rs_fsm_plan_empty_slabs;
use crate::manifest::fsm::ops::sift_rs_fsm_plan_host_move;
use crate::manifest::fsm::ops::sift_rs_fsm_plan_suffix_trims;
use crate::manifest::fsm::rt::sift_fsm_ctx_exclusive;
use crate::manifest::fsm::rt::sift_fsm_high_water;
use crate::manifest::fsm::rt_struct::exec_empty_victim_rs;
use crate::manifest::fsm::rt_struct::exec_host_move_rs;
use crate::manifest::fsm::rt_struct::exec_suffix_victim_rs;
use crate::manifest::fsm::slab_sweep::CRsRelLocator;
use crate::manifest::fsm::slab_sweep::sift_rs_fsm_patch_plan_prev;
use crate::manifest::fsm::slab_sweep::sift_rs_fsm_rehome_sparse_lists;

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

/// Global FSM reclaim telemetry counters (`extern SiftFsmRecycleCounters sift_fsm_recycle_counters;`).
#[unsafe(no_mangle)]
pub static sift_fsm_recycle_counters: CAtomicFsmRecycleCounters = CAtomicFsmRecycleCounters {
    slabs_recycled: AtomicU64::new(0),
    suffix_blocks_recycled: AtomicU64::new(0),
    pages_recycled: AtomicU64::new(0),
    sparse_pages_rehomed: AtomicU64::new(0),
    dir_scans: AtomicU64::new(0),
};

unsafe fn ctx_info(c: *mut c_void) -> (*mut c_void, *const CRsRelLocator, u32, bool) {
    // SAFETY: `c` is a valid `CFsmCtx`.
    let ctx = unsafe { &*c.cast::<CFsmCtx>() };
    // SAFETY: reads relation locator and high-water mark from locked block 0.
    let loc = unsafe { sift_f2_pg_rel_locator(ctx.rel).cast::<CRsRelLocator>() };
    let hw = unsafe { sift_fsm_high_water(c.cast::<CFsmCtx>()) };
    (ctx.rel.cast(), loc, hw, ctx.keep_empty)
}

unsafe fn relocate_empty_chain_host(c: *mut c_void) -> bool {
    // SAFETY: `c` is a valid `FsmCtx`.
    let (rel, _, hw, _) = unsafe { ctx_info(c) };
    let mut plan = CRsHostMovePlan {
        owner_blk: u32::MAX,
        prev_blk: 0,
        target_start: 0,
    };
    // SAFETY: plans host move via `pg_rs_call`.
    unsafe {
        pg_result(rel.cast(), || {
            sift_rs_fsm_plan_host_move(rel.cast(), hw, &mut plan)
        });
    }
    if plan.owner_blk == u32::MAX {
        return false;
    }
    pg_call_res(rel.cast(), || unsafe { exec_host_move_rs(c, &plan) })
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
    let mut nplan = 0u32;
    let mut scanned = false;
    // SAFETY: `c` is a valid `FsmCtx`.
    let (rel, _, hw, _) = unsafe { ctx_info(c) };
    // SAFETY: runs planner via `pg_rs_call`.
    unsafe {
        pg_rs_call(rel.cast(), |eb| {
            f(rel.cast(), hw, &mut nplan, &mut scanned, eb)
        });
    }
    note_dir_scan(scanned);
    (nplan, scanned)
}

/// Recycles up to `limit` empty metadata slabs (`sift_fsm_recycle_slabs_batch`).
///
/// # Safety
/// `c` must be a valid `FsmCtx`.
pub unsafe fn sift_fsm_recycle_slabs_batch(c: *mut c_void, limit: u32, truncating: bool) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut returned = 0u32;
        let mut left = limit;

        while left > 0 {
            let mut plan = [CRsEmptyVictim::default(); SIFT_FSM_RECYCLE_PLAN_MAX];
            let cap = left.min(SIFT_FSM_RECYCLE_PLAN_MAX as u32);
            let mut batch_got = 0u32;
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
            for i in 0..nplan {
                let (rel, _, _, _) = ctx_info(c);
                let got = pg_call_res(rel.cast(), || {
                    exec_empty_victim_rs(c, &plan[i as usize], truncating)
                });
                if got == u32::MAX {
                    return returned.wrapping_add(batch_got);
                }
                sift_fsm_recycle_counters
                    .slabs_recycled
                    .fetch_add(1, Ordering::Relaxed);
                sift_fsm_recycle_counters
                    .pages_recycled
                    .fetch_add(u64::from(got), Ordering::Relaxed);
                batch_got = batch_got.wrapping_add(got);
                if plan[i as usize].lone_host {
                    sift_rs_fsm_patch_plan_prev(plan.as_mut_ptr(), nplan, i);
                }
            }
            returned = returned.wrapping_add(batch_got);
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

/// Trims trailing free suffix blocks from metadata slabs (`sift_fsm_trim_slab_suffixes`).
///
/// # Safety
/// `c` must be a valid `FsmCtx`.
pub(crate) unsafe fn sift_fsm_trim_slab_suffixes(c: *mut c_void, limit: u32) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut plan = [CRsSuffixVictim::default(); SIFT_FSM_SUFFIX_PLAN_MAX];
        let cap = limit.min(SIFT_FSM_SUFFIX_PLAN_MAX as u32);
        let mut returned = 0u32;
        let (nplan, _) = run_plan(c, |rel, hw, out_n, out_sc, eb| {
            sift_rs_fsm_plan_suffix_trims(rel, hw, plan.as_mut_ptr(), cap, out_n, out_sc, eb)
        });
        for i in 0..nplan {
            let (rel, _, _, _) = ctx_info(c);
            let got = pg_call_res(rel.cast(), || exec_suffix_victim_rs(c, &plan[i as usize]));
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

/// Rehomes sparse FSM list pages to lower slabs (`sift_fsm_rehome_sparse_lists`).
///
/// # Safety
/// `c` must be a valid `FsmCtx`.
pub(crate) unsafe fn sift_fsm_rehome_sparse_lists(c: *mut c_void, max_pages: u32) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut moved = 0u32;
        let mut scanned = false;
        let scan_max =
            sift_host_limit_get(c"fsm_sparse_scan".as_ptr(), SIFT_FSM_SPARSE_SCAN_MAX) as u32;
        let (rel, loc, hw, _) = ctx_info(c);

        pg_result(rel.cast(), || {
            sift_rs_fsm_rehome_sparse_lists(
                c,
                rel.cast(),
                loc,
                hw,
                max_pages,
                scan_max,
                &mut moved,
                &mut scanned,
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

/// Recycles empty slabs and trims slab suffixes (`sift_fsm_recycle_and_trim_slabs`).
///
/// # Safety
/// `c` must be a valid `FsmCtx`.
pub unsafe fn sift_fsm_recycle_and_trim_slabs(c: *mut c_void, limit: u32) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (rel, _, _, keep_empty) = ctx_info(c);
        if keep_empty || sift_fsm_meta_move_active(rel.cast()) {
            return 0;
        }
        sift_fsm_ctx_exclusive(c.cast::<CFsmCtx>());

        let got = sift_fsm_recycle_slabs_batch(c, limit, false);
        got.wrapping_add(sift_fsm_trim_slab_suffixes(c, limit))
    }
}

/// Online slab reclaim with sparse-list rehome fallback (`sift_fsm_reclaim_online_slabs`).
///
/// # Safety
/// `c` must be a valid `FsmCtx`.
pub unsafe fn sift_fsm_reclaim_online_slabs(c: *mut c_void, limit: u32) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut got = sift_fsm_recycle_and_trim_slabs(c, limit);
        if got == 0 {
            let (rel, _, _, keep_empty) = ctx_info(c);
            if !keep_empty {
                let move_active = sift_fsm_meta_move_active(rel.cast());
                if !move_active && sift_fsm_rehome_sparse_lists(c, 8) > 0 {
                    got = sift_fsm_recycle_and_trim_slabs(c, limit);
                }
            }
        }
        got
    }
}
