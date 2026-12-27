//! Derived index tail reclamation orchestration (`idle_tail.c` reclaim tail).

use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::c_host::sift_host_free;
use crate::f2::preagg::derived_abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::f2::preagg::derived_io_read::{
    sift_rs_derived_is_fresh_tail, sift_rs_derived_reclaim_pre_coarse,
};
use crate::f2::preagg::derived_ledger_api::dir::sift_derived_previous;
use crate::f2::preagg::derived_ledger_api::sift_derived_get;
use crate::f2::preagg::derived_sched_tail::sift_derived_precheck_tail_pinned;
use crate::host::host_alloc_bytes;

use super::tail::{
    CDerivedPreReclaim, CTailCoarse, SIFT_DERIVED_PRE_BLOAT_PCT, SIFT_MSTEP_DEFERRED,
    SIFT_MSTEP_DONE, SIFT_MSTEP_MORE, SIFT_TAIL_SHRINK_FREE_PCT, SIFT_TAIL_SHRINK_MIN_BLOCKS,
    derived_reclaim_at_pct, sift_derived_part_touches_tail, sift_fsm_effective_high_water,
    sift_fsm_reclaim_maintenance, sift_fsm_rehome_cut, sift_fsm_slab_rehome_start,
    sift_host_derived_meta_hw, sift_host_derived_move_ready_tail, sift_host_derived_open_part_rec,
    sift_host_derived_reclaim_pacer_defer, sift_host_derived_rehome_meta_slabs_pg,
    sift_host_derived_step_budget_spent, sift_host_derived_tail_coarse,
    sift_host_derived_tail_shrink, sift_maint_standby_blocks_tail, sift_spool_close,
    sift_xid_unassignable,
};

/// Checks whether a derived index needs tail reclamation (`sift_derived_reclaim_due`).
///
/// # Safety
/// `index` must be valid.
pub(crate) unsafe fn derived_reclaim_due(index: *mut sift_abi::HostRel) -> bool {
    // SAFETY: delegates to `derived_reclaim_at_pct`.
    unsafe { derived_reclaim_at_pct(index, SIFT_TAIL_SHRINK_FREE_PCT) }
}

/// Pre-refresh coarse reclaim classification (`sift_derived_reclaim_pre`).
///
/// # Safety
/// `index` must be valid.
pub(crate) unsafe fn derived_reclaim_pre(
    index: *mut sift_abi::HostRel,
    blocks: u32,
    is_preagg: bool,
) -> CDerivedPreReclaim {
    // SAFETY: `index` is valid.
    unsafe {
        let mut hw = 0u32;
        let mut nb = 0u32;
        let mut c = CTailCoarse::default();
        sift_host_derived_tail_coarse(
            index,
            true,
            blocks,
            ptr::null_mut(),
            &mut hw,
            &mut nb,
            &mut c,
        );
        let mut clean = false;
        let mut need_bloat = false;
        let mut q_bloat = false;
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_derived_reclaim_pre_coarse(
                blocks,
                is_preagg,
                c.reusable,
                c.quarantine,
                c.struct_pending,
                c.total,
                SIFT_TAIL_SHRINK_MIN_BLOCKS,
                SIFT_DERIVED_PRE_BLOAT_PCT,
                SIFT_TAIL_SHRINK_FREE_PCT,
                &mut clean,
                &mut need_bloat,
                &mut q_bloat,
            )
        });
        CDerivedPreReclaim {
            clean,
            bloated: need_bloat && derived_reclaim_at_pct(index, SIFT_DERIVED_PRE_BLOAT_PCT),
            quarantined_bloat: q_bloat,
        }
    }
}

/// Checks whether growth after refresh produced a fresh tail (`sift_derived_fresh_tail`).
///
/// # Safety
/// `index` and `meta_out` must be valid.
pub(crate) unsafe fn derived_fresh_tail(
    index: *mut sift_abi::HostRel,
    blocks_before: u32,
    meta_out: *mut c_void,
) -> bool {
    // SAFETY: `index` and `meta_out` are valid.
    unsafe {
        let mut nblocks = 0u32;
        let _ = sift_host_derived_meta_hw(index, &mut nblocks);
        let mut hw = 0u32;
        let mut post = CTailCoarse::default();
        if nblocks > blocks_before {
            let mut nb = 0u32;
            sift_host_derived_tail_coarse(
                index,
                false,
                0,
                meta_out.cast(),
                &mut hw,
                &mut nb,
                &mut post,
            );
        }
        let mut fresh = false;
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_derived_is_fresh_tail(
                nblocks,
                blocks_before,
                hw,
                post.reusable + post.quarantine + post.struct_pending + post.beyond_hw,
                SIFT_TAIL_SHRINK_MIN_BLOCKS,
                &mut fresh,
            )
        });
        fresh
    }
}

unsafe fn derived_tail_pinned(
    index: *mut sift_abi::HostRel,
    meta: *const c_void,
    cut: u32,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG/spool calls.
    unsafe {
        let mut previous = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
        sift_derived_previous(index, meta, &mut previous);
        let pn = previous.n;
        let (rgens, rhdrs, cidx) = if pn > 0 {
            let n = pn as usize;
            let rg = host_alloc_bytes(n * size_of::<u64>(), false).cast::<u64>();
            let rh = host_alloc_bytes(n * size_of::<u32>(), false).cast::<u32>();
            let ci = host_alloc_bytes(n * size_of::<c_int>(), false).cast::<c_int>();
            let mut r = MaybeUninit::<SiftDerivedRecord>::zeroed();
            for i in 0..pn {
                let rec = sift_derived_get(&previous, i, r.as_mut_ptr());
                rg.add(i as usize).write((*rec).link.derived_gen);
                rh.add(i as usize).write((*rec).part.header_blk);
            }
            (rg, rh, ci)
        } else {
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
        };
        let mut ncheck: c_int = 0;
        let mut pinned = sift_derived_precheck_tail_pinned(
            previous.header.derived_state,
            previous.blocks,
            previous.nblocks,
            rgens,
            rhdrs,
            pn,
            cut,
            cidx,
            &mut ncheck,
        );
        let mut r = MaybeUninit::<SiftDerivedRecord>::zeroed();
        for k in 0..ncheck {
            if pinned {
                break;
            }
            let rec = sift_derived_get(&previous, *cidx.add(k as usize), r.as_mut_ptr());
            let p = sift_host_derived_open_part_rec(index, rec);
            pinned = sift_derived_part_touches_tail(p, cut, ptr::null_mut());
        }
        if !rgens.is_null() {
            sift_host_free(rgens.cast());
            sift_host_free(rhdrs.cast());
            sift_host_free(cidx.cast());
        }
        if !previous.input.is_null() {
            sift_spool_close(previous.input);
        }
        pinned
    }
}

unsafe fn rehome_tail_meta_slabs(index: *mut sift_abi::HostRel) -> bool {
    // SAFETY: `index` is valid.
    unsafe {
        let mut meta_buf = [0u8; 512];
        let mut raw_hw = 0u32;
        let mut nblocks = 0u32;
        let mut coarse = CTailCoarse::default();
        sift_host_derived_tail_coarse(
            index,
            false,
            0,
            meta_buf.as_mut_ptr().cast(),
            &mut raw_hw,
            &mut nblocks,
            &mut coarse,
        );
        let hw = sift_fsm_effective_high_water(index, raw_hw, nblocks);
        let top = sift_fsm_slab_rehome_start(index, raw_hw);
        if top == INVALID_BLOCK_NUMBER
            || hw == 0
            || hw > nblocks
            || sift_maint_standby_blocks_tail()
            || sift_xid_unassignable()
        {
            return false;
        }
        let cut = sift_fsm_rehome_cut(index, top, hw);
        if cut >= hw {
            return false;
        }
        let pinned = derived_tail_pinned(index, meta_buf.as_ptr().cast(), cut);
        sift_host_derived_rehome_meta_slabs_pg(index, cut, hw, pinned)
    }
}

/// Runs one derived tail-reclamation turn (`sift_derived_reclaim_after`).
///
/// # Safety
/// `index` must be valid.
pub(crate) unsafe fn derived_reclaim_after(
    index: *mut sift_abi::HostRel,
    claim: *const c_void,
    skip_gen_from: u64,
) -> c_int {
    // SAFETY: zero live `Drop` locals across PG/FSM calls.
    unsafe {
        if !claim.is_null() && sift_host_derived_reclaim_pacer_defer(index, claim) {
            return SIFT_MSTEP_DEFERRED;
        }
        if !derived_reclaim_due(index) {
            return SIFT_MSTEP_DONE;
        }
        let mut standby_skipped = false;
        let mut lock_skipped = false;
        let _ =
            sift_host_derived_tail_shrink(index, false, &mut standby_skipped, &mut lock_skipped);
        if standby_skipped {
            sift_fsm_reclaim_maintenance(index);
        }
        let mut has_relocate = false;
        if lock_skipped || standby_skipped || sift_host_derived_step_budget_spent() {
            return SIFT_MSTEP_DONE;
        }
        let moved = sift_host_derived_move_ready_tail(index, skip_gen_from, &mut has_relocate);
        if !has_relocate {
            return SIFT_MSTEP_DONE;
        }
        let mut truncated = 0u64;
        if moved {
            truncated +=
                sift_host_derived_tail_shrink(index, true, &mut standby_skipped, &mut lock_skipped);
        }
        if rehome_tail_meta_slabs(index) {
            truncated +=
                sift_host_derived_tail_shrink(index, true, &mut standby_skipped, &mut lock_skipped);
        }
        if !moved && truncated == 0 {
            return SIFT_MSTEP_DONE;
        }
        if !sift_host_derived_step_budget_spent() && derived_reclaim_due(index) {
            SIFT_MSTEP_MORE
        } else {
            SIFT_MSTEP_DONE
        }
    }
}

/// Entrypoint for derived tail reclamation (`sift_derived_reclaim`).
///
/// # Safety
/// `index` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_reclaim(
    index: *mut sift_abi::HostRel,
    claim: *const c_void,
) -> c_int {
    // SAFETY: delegates with `skip_gen_from = 0`.
    unsafe { derived_reclaim_after(index, claim, 0) }
}
