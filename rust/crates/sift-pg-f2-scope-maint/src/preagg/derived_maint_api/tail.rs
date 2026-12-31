use crate::f2::preagg::common::host_alloc_array;
pub(crate) use crate::f2::preagg::pdl::derived_run::{sift_host_derived_meta_hw, sift_host_derived_tail_page_peek};
pub(crate) use crate::host::{
    sift_fsm_effective_high_water, sift_fsm_is_meta_block, sift_fsm_move_meta_below, sift_fsm_reclaim_maintenance,
    sift_fsm_rehome_cut, sift_fsm_reusable_blocks, sift_fsm_slab_rehome_start, sift_maint_standby_blocks_tail,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
#[inline]
pub(crate) unsafe fn sift_fsm_alloc_below(
    index: *mut sift_abi::HostRel,
    want: u64,
    cut: u32,
    meta: bool,
    to: *mut CSiftExtent,
    max: c_int,
) -> c_int {
    unsafe { crate::host::sift_fsm_alloc_below(index, want, cut, meta, to.cast(), max) }
}
#[inline]
pub(crate) unsafe fn sift_uncommitted_guard_track_extents(
    guard: *mut sift_abi::HostBuildGuard,
    to: *const CSiftExtent,
    n: c_int,
) {
    unsafe { crate::host::sift_uncommitted_guard_track_extents(guard.cast(), to.cast(), n) }
}
use super::super::derived_ledger_api::dir::derived_dir_touched_pages;
use super::super::derived_ledger_api::{CU64SetPrefix, sift_derived_get};
pub(crate) use super::reclaim::*;
pub(super) use crate::f2::consts::SIFT_TAIL_SHRINK_MIN_BLOCKS;
pub(super) use crate::f2::preagg::derived::maintenance::{
    sift_host_derived_move_ready_tail, sift_host_derived_reclaim_pending, sift_host_derived_rehome_meta_slabs_pg,
    sift_host_derived_try_move_tail_loop,
};
pub(super) use crate::f2::preagg::derived_run::{
    sift_host_derived_maint_can_write_pages, sift_host_derived_open_part_rec, sift_host_derived_part_tail_info,
    sift_host_derived_reclaim_pacer_defer, sift_host_derived_reclaimable_blocks, sift_host_derived_relocate_batch_exec,
    sift_host_derived_step_budget_spent, sift_host_derived_tail_blocks_from, sift_host_derived_tail_coarse,
    sift_host_derived_tail_shrink, sift_host_derived_u64set_build_from_parts, sift_host_derived_u64set_free,
};
use crate::host::{sift_uncommitted_guard_abort_quiet, sift_uncommitted_guard_init};
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived::ledger::payload_reps;
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub(super) const SIFT_TAIL_SHRINK_FREE_PCT: u64 = 3;
const SIFT_TAIL_PIECES_PCT: u64 = 5;
use crate::f2::consts::{SIFT_TAIL_MAX_PIECES, SIFT_TAIL_MOVE_BLOCKS};
pub(super) const SIFT_DERIVED_PRE_BLOAT_PCT: u64 = 25;
use crate::f2::consts::{SIFT_EXTLIST_CAP, SIFT_FSM_META_SLAB, SIFT_PT_FSM_SLABS, SIFT_PT_PACKED_PART};
pub(super) use crate::f2::preagg::common::{SIFT_MSTEP_DEFERRED, SIFT_MSTEP_DONE, SIFT_MSTEP_MORE};
use sift_abi::ffi::CSiftExtent;
use sift_f2_derived::dir_codec::{TailPartMeta, TailRoom, batch_tail_meta_need, next_tail_shrink_cut, part_hi_block};
use sift_f2_derived::host_io::ledger_queries::{EvalTailCutFinalArgs, eval_tail_cut_final};
use sift_f2_derived::schedule_exec::{
    IdleTailPartMeta, LiveTailPageAction, classify_live_tail_page, live_tail_part_owns_hw, part_touches_tail,
    plan_idle_tail_candidates, reclaim_pct_due,
};
pub use sift_f2_preagg::derived_maint_api_wire_types::CTailCoarse;
use sift_pg_col::host::types::CSiftPart;
#[derive(Copy, Clone, Debug, Default)]
pub struct CPartTailInfo {
    pub part_gen: u64,
    pub header_blk: u32,
    pub total_extents: u32,
    pub extents_off: u32,
    pub inline_meta_len: u32,
    pub stream_hi: u32,
    pub nextlist_pages: c_int,
    pub extlist_pages: *const u32,
    pub extents: *const CSiftExtent,
    pub is_packed: bool,
    pub is_remote: bool,
    pub _pad: [u8; 6],
}
pub(super) use crate::pg::externs::sift_xid_unassignable;
pub(super) use sift_pg_core::sys::runtime::spool::sift_spool_close;
unsafe fn part_tail_info(p: *const CSiftPart) -> CPartTailInfo {
    let mut info = CPartTailInfo::default();
    unsafe { sift_host_derived_part_tail_info(p.cast(), &mut info) };
    info
}
unsafe fn live_tail_part(
    index: *mut sift_abi::HostRel,
    previous: *const SiftDerivedLedger,
    hw: u32,
    skip_gen_from: u64,
    tail_dir: &mut bool,
) -> *const CSiftPart {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_LIVE_TAIL_PART);
    *tail_dir = false;
    unsafe {
        let previous_ref = &*previous;
        let (mut ptype, mut pgen) = (0u16, 0u64);
        sift_host_derived_tail_page_peek(index, hw - 1, &mut ptype, &mut pgen);
        let mut item = SiftDerivedRecord::default();
        let gens = (0..previous_ref.n).map(|i| (*sift_derived_get(previous, i, &raw mut item)).link.derived_gen);
        let dir_blocks = opt_slice(previous_ref.blocks, previous_ref.nblocks.max(0) as usize);
        let (action, at) = classify_live_tail_page(ptype, pgen, skip_gen_from, hw, dir_blocks, gens);
        match action {
            LiveTailPageAction::None => return ptr::null(),
            LiveTailPageAction::TailDir => {
                *tail_dir = true;
                return ptr::null();
            }
            LiveTailPageAction::CheckRecord => {
                let rec = sift_derived_get(previous, at as c_int, &raw mut item);
                let part = sift_host_derived_open_part_rec(index, &*rec);
                let pi = part_tail_info(part);
                if live_tail_part_owns_hw(
                    ptype,
                    hw,
                    pi.is_packed,
                    pi.is_remote,
                    pi.stream_hi,
                    pi.header_blk,
                    opt_slice(pi.extlist_pages, pi.nextlist_pages.max(0) as usize),
                ) {
                    return part;
                }
                if pi.is_packed || pi.is_remote {
                    return ptr::null();
                }
            }
            LiveTailPageAction::CheckMetaBlock => {}
        }
        *tail_dir =
            ptype != SIFT_PT_PACKED_PART && ptype != SIFT_PT_FSM_SLABS && sift_fsm_is_meta_block(&*index, hw - 1);
        ptr::null()
    }
}
pub(crate) unsafe fn sift_derived_part_touches_tail(p: *const CSiftPart, cut: u32, pwant: *mut u64) -> bool {
    unsafe {
        let pi = part_tail_info(p);
        let want = sift_host_derived_tail_blocks_from(opt_slice(pi.extents, pi.total_extents as usize), cut);
        if !pwant.is_null() {
            pwant.write(want);
        }
        part_touches_tail(pi.header_blk, want, opt_slice(pi.extlist_pages, pi.nextlist_pages.max(0) as usize), cut)
    }
}
/// Puts the next `want` blocks of `room` into an array in the current memory context.
pub(crate) unsafe fn take_tail_room(room: &mut TailRoom<'_>, want: u64) -> (*mut CSiftExtent, c_int) {
    if want == 0 {
        return (ptr::null_mut(), 0);
    }
    unsafe {
        let out = host_alloc_array::<CSiftExtent>(room.remaining(), false);
        let mut n = 0;
        for extent in room.take(want) {
            out.add(n).write(extent);
            n += 1;
        }
        (out, n as c_int)
    }
}
pub(crate) unsafe fn sift_derived_part_hi_block(p: *const CSiftPart) -> u32 {
    unsafe {
        let pi = part_tail_info(p);
        let extlist = opt_slice(pi.extlist_pages, pi.nextlist_pages.max(0) as usize);
        part_hi_block(pi.header_blk, pi.stream_hi, extlist)
    }
}
pub(super) unsafe fn tail_rehome_start(index: *mut sift_abi::HostRel, hw: u32, reusable: u64) -> u32 {
    unsafe {
        let mut top = sift_fsm_slab_rehome_start(&*index, hw);
        if top == INVALID_BLOCK_NUMBER && reusable > 0 && reusable < u64::from(hw) {
            top = sift_fsm_slab_rehome_start(&*index, hw - (reusable as u32));
        }
        top
    }
}
pub(crate) unsafe fn sift_derived_tail_cut(
    index: *mut sift_abi::HostRel,
    _previous: *const SiftDerivedLedger,
    hw: u32,
    cut_out: &mut u32,
) -> bool {
    unsafe {
        let mut nblocks = 0u32;
        let _ = sift_host_derived_meta_hw(index, &mut nblocks);
        let eff_hw = sift_fsm_effective_high_water(&*index, hw, nblocks);
        let (mut reusable, mut has_pending) = (0u64, false);
        let mut top = tail_rehome_start(index, hw, 0);
        let avail = sift_host_derived_reclaimable_blocks(index, hw, top, &mut reusable, &mut has_pending);
        top = tail_rehome_start(index, hw, reusable);
        let avail = if top != INVALID_BLOCK_NUMBER {
            sift_host_derived_reclaimable_blocks(index, hw, top, &mut reusable, &mut has_pending)
        } else {
            avail
        };
        if !sift_f2_derived::schedule_exec::tail_cut_precheck(
            avail,
            eff_hw,
            nblocks,
            top != INVALID_BLOCK_NUMBER,
            SIFT_TAIL_SHRINK_MIN_BLOCKS,
            SIFT_TAIL_SHRINK_FREE_PCT,
            SIFT_TAIL_PIECES_PCT,
        ) || sift_maint_standby_blocks_tail()
            || sift_xid_unassignable()
        {
            return false;
        }
        if has_pending {
            reusable = sift_host_derived_reclaim_pending(index);
            top = tail_rehome_start(index, hw, reusable);
        }
        let avail2 = if top != INVALID_BLOCK_NUMBER {
            let (mut dummy_r, mut dummy_p) = (0u64, false);
            sift_host_derived_reclaimable_blocks(index, hw, top, &mut dummy_r, &mut dummy_p)
        } else {
            0
        };
        let rcut =
            if top != INVALID_BLOCK_NUMBER { sift_fsm_rehome_cut(&*index, top, eff_hw) } else { INVALID_BLOCK_NUMBER };
        let found = eval_tail_cut_final(EvalTailCutFinalArgs {
            eff_hw,
            reusable,
            avail2,
            top,
            rehome_cut: rcut,
            min_blocks: SIFT_TAIL_SHRINK_MIN_BLOCKS,
            pieces_pct: SIFT_TAIL_PIECES_PCT,
            free_pct: SIFT_TAIL_SHRINK_FREE_PCT,
            move_blocks: SIFT_TAIL_MOVE_BLOCKS,
        });
        if let Some(cut) = found {
            *cut_out = cut;
        }
        found.is_some()
    }
}
pub unsafe fn sift_rs_derived_move_tail_attempts(
    index: *mut sift_abi::HostRel,
    previous: *const SiftDerivedLedger,
    next: *mut SiftDerivedLedger,
    parts: *mut *const CSiftPart,
    mut nparts: c_int,
    mut cut: u32,
    span_cut: u32,
    hw: u32,
    max_dir: u32,
    reusable: u64,
    guard: *mut sift_abi::HostBuildGuard,
) -> bool {
    unsafe {
        for _attempt in 0..16 {
            let mut kept: c_int = 0;
            let (mut want_data, mut want_meta) = (0u64, 0u32);
            for i in 0..nparts {
                let p = *parts.add(i as usize);
                let mut pwant = 0u64;
                if !sift_derived_part_touches_tail(p, cut, &mut pwant) {
                    continue;
                }
                parts.add(kept as usize).write(p);
                kept += 1;
                want_data += pwant;
                want_meta += 1 + (part_tail_info(p).nextlist_pages as u32);
            }
            nparts = kept;
            if nparts == 0 && max_dir <= cut {
                break;
            }
            let moved_gens = sift_host_derived_u64set_build_from_parts(parts, nparts);
            let dir_meta =
                derived_dir_touched_pages(previous, (*next).records, moved_gens.cast::<CU64SetPrefix>(), cut);
            sift_host_derived_u64set_free(moved_gens);
            want_meta += dir_meta;
            let next_cut = next_tail_shrink_cut(cut, span_cut, hw, SIFT_TAIL_SHRINK_MIN_BLOCKS as u32);
            let meta_cap = if next_cut.is_some() { SIFT_FSM_META_SLAB } else { want_meta };
            if sift_f2_derived::schedule_exec::tail_attempt_budget_ok(
                want_meta,
                meta_cap,
                hw,
                cut,
                SIFT_TAIL_SHRINK_MIN_BLOCKS as u32,
                want_data,
                reusable,
            ) {
                let wpages = sift_f2_derived::schedule_exec::tail_attempt_write_pages(want_data, nparts, dir_meta);
                if !sift_host_derived_maint_can_write_pages(index, wpages) {
                    break;
                }
                let mut nto: c_int = 0;
                let mut to: *mut CSiftExtent = ptr::null_mut();
                if want_data > 0 {
                    let max = want_data.min(u64::from(SIFT_TAIL_MAX_PIECES)) as i32;
                    to = host_alloc_array::<CSiftExtent>(max as usize, false);
                    nto = sift_fsm_alloc_below(index, want_data, cut, false, to, max);
                    if nto > 0 {
                        sift_uncommitted_guard_track_extents(guard, to, nto);
                    }
                }
                if want_data == 0 || nto > 0 {
                    let batch = opt_slice(parts.cast_const(), nparts.max(0) as usize);
                    let metas = batch.iter().map(|&p| {
                        let pi = part_tail_info(p);
                        TailPartMeta {
                            total_extents: pi.total_extents,
                            extents_off: pi.extents_off,
                            inline_meta_len: pi.inline_meta_len,
                        }
                    });
                    let final_meta = batch_tail_meta_need(metas, dir_meta, nto as u32, SIFT_EXTLIST_CAP);
                    let fits_slab = final_meta <= SIFT_FSM_META_SLAB || next_cut.is_none();
                    let mut slabs = (0..final_meta).step_by(SIFT_FSM_META_SLAB as usize);
                    let meta_ok = fits_slab
                        && slabs.all(|done| {
                            let target = done.saturating_add(SIFT_FSM_META_SLAB).min(final_meta);
                            sift_fsm_move_meta_below(&*index, cut, target)
                        });
                    if meta_ok {
                        sift_host_derived_relocate_batch_exec(
                            index, previous, next, parts, nparts, cut, to, nto, guard,
                        );
                        return true;
                    }
                    if nto > 0 {
                        sift_uncommitted_guard_abort_quiet(guard.cast());
                        sift_uncommitted_guard_init(guard.cast(), index);
                    }
                }
            }
            let Some(raised) = next_cut else { break };
            cut = raised;
        }
        false
    }
}
pub unsafe extern "C" fn sift_derived_move_idle_tail(
    index: *mut sift_abi::HostRel,
    previous: *const SiftDerivedLedger,
    guard: *mut sift_abi::HostBuildGuard,
    skip_gen_from: u64,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_MOVE_IDLE_TAIL);
    unsafe {
        let mut nblocks = 0u32;
        let raw_hw = sift_host_derived_meta_hw(index, &mut nblocks);
        let hw = sift_fsm_effective_high_water(&*index, raw_hw, nblocks);
        if hw == 0 || hw > nblocks || sift_maint_standby_blocks_tail() || sift_xid_unassignable() {
            return false;
        }
        let mut tail_dir = false;
        let part = live_tail_part(index, previous, hw, skip_gen_from, &mut tail_dir);
        if part.is_null() && !tail_dir {
            return false;
        }
        let mut cut = 0u32;
        if !sift_derived_tail_cut(index, previous, raw_hw, &mut cut) {
            return false;
        }
        let reusable = sift_fsm_reusable_blocks(&*index);
        let span_cut = sift_f2_derived::schedule_exec::compute_span_cut(
            hw,
            reusable,
            SIFT_TAIL_SHRINK_MIN_BLOCKS,
            SIFT_TAIL_MOVE_BLOCKS,
        );
        let mut next = *previous;
        next.input = ptr::null_mut();
        next.records = if next.n > 0 {
            let p = host_alloc_array::<SiftDerivedRecord>(next.n as usize, false);
            for i in 0..next.n {
                let _ = sift_derived_get(previous, i, p.add(i as usize));
            }
            p
        } else {
            ptr::null_mut()
        };
        let live_info = if part.is_null() { CPartTailInfo::default() } else { part_tail_info(part) };
        let records = opt_slice(next.records.cast_const(), next.n.max(0) as usize);
        let reps = host_alloc_array::<c_int>(records.len(), false);
        let nreps = payload_reps(records, true, opt_slice_mut(reps, records.len()));
        let cand_parts = host_alloc_array::<*const CSiftPart>(nreps as usize, false);
        let cands = host_alloc_array::<IdleTailPartMeta>(nreps as usize, false);
        let mut nc = 0;
        for &i in opt_slice(reps.cast_const(), nreps as usize) {
            let r = &records[i as usize];
            let p = if !part.is_null() && r.link.derived_gen == live_info.part_gen {
                part
            } else {
                sift_host_derived_open_part_rec(index, r)
            };
            if !sift_derived_part_touches_tail(p, cut, ptr::null_mut()) {
                continue;
            }
            let pi = part_tail_info(p);
            cand_parts.add(nc).write(p);
            cands.add(nc).write(IdleTailPartMeta {
                part_gen: pi.part_gen,
                hi_block: sift_derived_part_hi_block(p),
                is_immovable: pi.is_packed || pi.is_remote || (skip_gen_from != 0 && pi.part_gen >= skip_gen_from),
                is_live_part: p == part,
            });
            nc += 1;
        }
        let live_blocks =
            sift_host_derived_tail_blocks_from(opt_slice(live_info.extents, live_info.total_extents as usize), cut);
        let parts_pg = host_alloc_array::<*const CSiftPart>(nc, false);
        let Some(plan) = plan_idle_tail_candidates(
            opt_slice(cands.cast_const(), nc),
            live_blocks,
            cut,
            hw,
            SIFT_TAIL_SHRINK_MIN_BLOCKS as u32,
        ) else {
            return false;
        };
        for (to, &from) in plan.kept_indices.iter().enumerate() {
            parts_pg.add(to).write(*cand_parts.add(from));
        }
        cut = plan.cut;
        let nparts = plan.kept_indices.len() as c_int;
        drop(plan);
        let mut max_dir = 0u32;
        let previous_ref = &*previous;
        for i in 0..(previous_ref.nblocks as usize) {
            max_dir = max_dir.max(*previous_ref.blocks.add(i) + 1);
        }
        sift_host_derived_try_move_tail_loop(
            index, previous, &mut next, parts_pg, nparts, cut, span_cut, hw, max_dir, reusable, guard,
        )
    }
}
pub(super) unsafe fn derived_reclaim_at_pct(index: *mut sift_abi::HostRel, pct: u64) -> bool {
    unsafe {
        let (mut hw, mut nblocks) = (0u32, 0u32);
        let mut coarse = CTailCoarse::default();
        sift_host_derived_tail_coarse(index, false, 0, ptr::null_mut(), &mut hw, &mut nblocks, &mut coarse);
        if !reclaim_pct_due(coarse.total, nblocks, SIFT_TAIL_SHRINK_MIN_BLOCKS, pct) {
            return false;
        }
        let top = tail_rehome_start(index, hw, coarse.reusable);
        let (mut dummy_r, mut dummy_p) = (0u64, false);
        let avail = sift_host_derived_reclaimable_blocks(index, hw, top, &mut dummy_r, &mut dummy_p);
        reclaim_pct_due(avail, nblocks, SIFT_TAIL_SHRINK_MIN_BLOCKS, pct)
    }
}
