use super::tail::{
    CTailCoarse, SIFT_DERIVED_PRE_BLOAT_PCT, SIFT_MSTEP_DEFERRED, SIFT_MSTEP_DONE, SIFT_MSTEP_MORE,
    SIFT_TAIL_SHRINK_FREE_PCT, SIFT_TAIL_SHRINK_MIN_BLOCKS, derived_reclaim_at_pct, sift_derived_part_touches_tail,
    sift_fsm_effective_high_water, sift_fsm_reclaim_maintenance, sift_fsm_rehome_cut, sift_fsm_slab_rehome_start,
    sift_host_derived_meta_hw, sift_host_derived_move_ready_tail, sift_host_derived_open_part_rec,
    sift_host_derived_reclaim_pacer_defer, sift_host_derived_rehome_meta_slabs_pg, sift_host_derived_step_budget_spent,
    sift_host_derived_tail_coarse, sift_host_derived_tail_shrink, sift_maint_standby_blocks_tail,
    sift_xid_unassignable,
};
use crate::c::sift_host_free;
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::f2::preagg::derived_ledger_api::dir::sift_derived_previous;
use crate::f2::preagg::derived_ledger_api::sift_derived_get;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftMaintClaim;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::host_io::ledger_queries::{EvalReclaimPreCoarseArgs, eval_reclaim_pre_coarse, is_fresh_tail};
use sift_f2_derived::orchestrate::Reclaim;
use sift_f2_derived::schedule_exec::precheck_tail_pinned;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub(crate) unsafe fn derived_reclaim_due(index: Option<&sift_abi::HostRel>) -> bool {
    unsafe { derived_reclaim_at_pct(index, SIFT_TAIL_SHRINK_FREE_PCT) }
}
pub(crate) unsafe fn derived_reclaim_pre(index: &sift_abi::HostRel, blocks: u32, is_preagg: bool) -> Reclaim {
    unsafe {
        let (mut hw, mut nb) = (0u32, 0u32);
        let mut c = CTailCoarse::default();
        sift_host_derived_tail_coarse(index.as_ptr(), true, blocks, ptr::null_mut(), &mut hw, &mut nb, &mut c);
        let (clean, need_bloat, q_bloat) = eval_reclaim_pre_coarse(EvalReclaimPreCoarseArgs {
            blocks,
            is_preagg,
            reusable: c.reusable,
            quarantine: c.quarantine,
            struct_pending: c.struct_pending,
            total: c.total,
            min_blocks: SIFT_TAIL_SHRINK_MIN_BLOCKS,
            pre_bloat_pct: SIFT_DERIVED_PRE_BLOAT_PCT,
            free_pct: SIFT_TAIL_SHRINK_FREE_PCT,
        });
        Reclaim {
            clean,
            bloated: need_bloat && derived_reclaim_at_pct(Some(index), SIFT_DERIVED_PRE_BLOAT_PCT),
            quarantined_bloat: q_bloat,
        }
    }
}
pub(crate) unsafe fn derived_fresh_tail(index: &sift_abi::HostRel, blocks_before: u32, meta_out: *mut c_void) -> bool {
    unsafe {
        let mut nblocks = 0u32;
        let _ = sift_host_derived_meta_hw(index, &mut nblocks);
        let (mut hw, mut post) = (0u32, CTailCoarse::default());
        if nblocks > blocks_before {
            let mut nb = 0u32;
            sift_host_derived_tail_coarse(index.as_ptr(), false, 0, meta_out.cast(), &mut hw, &mut nb, &mut post);
        }
        let post_free = post.reusable + post.quarantine + post.struct_pending + post.beyond_hw;
        is_fresh_tail(nblocks, blocks_before, hw, post_free, SIFT_TAIL_SHRINK_MIN_BLOCKS)
    }
}
unsafe fn derived_tail_pinned(index: Option<&sift_abi::HostRel>, meta: *const c_void, cut: u32) -> bool {
    unsafe {
        let mut previous = SiftDerivedLedger::default();
        sift_derived_previous(index, meta, &mut previous);
        let pn = previous.n;
        let (rgens, rhdrs, cidx) = if pn > 0 {
            let n = pn as usize;
            let rg = host_alloc_array::<u64>(n, false);
            let rh = host_alloc_array::<u32>(n, false);
            let ci = host_alloc_array::<c_int>(n, false);
            let mut r = SiftDerivedRecord::default();
            for i in 0..pn {
                let rec = sift_derived_get(&previous, i, &raw mut r);
                rg.add(i as usize).write((*rec).link.derived_gen);
                rh.add(i as usize).write((*rec).part.header_blk);
            }
            (rg, rh, ci)
        } else {
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
        };
        let len = pn.max(0) as usize;
        let check = precheck_tail_pinned(
            previous.header.derived_state,
            &previous.blocks,
            opt_slice(rgens, len),
            opt_slice(rhdrs, len),
            cut,
        );
        let mut pinned = check.already_pinned;
        let ncheck = check.check_indices.len();
        for (dst, &i) in opt_slice_mut(cidx, len).iter_mut().zip(&check.check_indices) {
            *dst = i as c_int;
        }
        drop(check);
        let mut r = SiftDerivedRecord::default();
        for &i in opt_slice(cidx.cast_const(), ncheck) {
            if pinned {
                break;
            }
            let rec = sift_derived_get(&previous, i, &raw mut r);
            let p = sift_host_derived_open_part_rec(index, &*rec);
            pinned = sift_derived_part_touches_tail(p, cut, ptr::null_mut());
        }
        if !rgens.is_null() {
            sift_host_free(rgens);
            sift_host_free(rhdrs);
            sift_host_free(cidx);
        }
        if let Some(input) = previous.input {
            input.close();
        }
        pinned
    }
}
unsafe fn rehome_tail_meta_slabs(index: *mut sift_abi::HostRel) -> bool {
    unsafe {
        let mut meta_buf = [0u8; 512];
        let (mut raw_hw, mut nblocks) = (0u32, 0u32);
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
        let hw = sift_fsm_effective_high_water(&*index, raw_hw, nblocks);
        let top = sift_fsm_slab_rehome_start(&*index, raw_hw);
        if top == INVALID_BLOCK_NUMBER
            || hw == 0
            || hw > nblocks
            || sift_maint_standby_blocks_tail()
            || sift_xid_unassignable()
        {
            return false;
        }
        let cut = sift_fsm_rehome_cut(&*index, top, hw);
        if cut >= hw {
            return false;
        }
        let pinned = derived_tail_pinned(index.cast::<sift_abi::HostRel>().as_ref(), meta_buf.as_ptr().cast(), cut);
        sift_host_derived_rehome_meta_slabs_pg(index, cut, hw, pinned)
    }
}
pub(crate) unsafe fn derived_reclaim_after(
    index: *mut sift_abi::HostRel,
    claim: *const c_void,
    skip_gen_from: u64,
) -> c_int {
    unsafe {
        if !claim.is_null() && sift_host_derived_reclaim_pacer_defer(index.cast::<sift_abi::HostRel>().as_ref(), claim)
        {
            return SIFT_MSTEP_DEFERRED;
        }
        if !derived_reclaim_due(index.cast::<sift_abi::HostRel>().as_ref()) {
            return SIFT_MSTEP_DONE;
        }
        let (mut standby_skipped, mut lock_skipped) = (false, false);
        let _ = sift_host_derived_tail_shrink(index, false, &mut standby_skipped, &mut lock_skipped);
        if standby_skipped {
            sift_fsm_reclaim_maintenance(&*index);
        }
        let mut has_relocate = false;
        if lock_skipped || standby_skipped || sift_host_derived_step_budget_spent() {
            return SIFT_MSTEP_DONE;
        }
        let moved = sift_host_derived_move_ready_tail(
            index.cast::<sift_abi::HostRel>().as_ref(),
            skip_gen_from,
            &mut has_relocate,
        );
        if !has_relocate {
            return SIFT_MSTEP_DONE;
        }
        let mut truncated = 0u64;
        if moved {
            truncated += sift_host_derived_tail_shrink(index, true, &mut standby_skipped, &mut lock_skipped);
        }
        if rehome_tail_meta_slabs(index) {
            truncated += sift_host_derived_tail_shrink(index, true, &mut standby_skipped, &mut lock_skipped);
        }
        if !moved && truncated == 0 {
            return SIFT_MSTEP_DONE;
        }
        if !sift_host_derived_step_budget_spent() && derived_reclaim_due(index.cast::<sift_abi::HostRel>().as_ref()) {
            SIFT_MSTEP_MORE
        } else {
            SIFT_MSTEP_DONE
        }
    }
}
pub unsafe extern "C" fn sift_derived_reclaim(index: *mut sift_abi::HostRel, claim: *const SiftMaintClaim) -> c_int {
    unsafe { derived_reclaim_after(index, claim.cast(), 0) }
}
