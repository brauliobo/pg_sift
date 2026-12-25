//! Direct Rust orchestration replacing `src/col/f2/derived/idle_tail.c`.

pub(crate) use crate::f2_fsm_manifest_ffi::fsm_rt_reclaim::sift_fsm_reclaim_maintenance;
pub(crate) use crate::f2_fsm_manifest_ffi::fsm_rt_release::sift_fsm_rehome_cut;
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_meta_hw;
pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_ops::sift_host_derived_tail_page_peek;
pub(crate) use crate::maint_pg_ffi::pace_crash::sift_maint_standby_blocks_tail;
pub(crate) use crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_fsm_effective_high_water;
pub(crate) use crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_fsm_is_meta_block;
pub(crate) use crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_fsm_move_meta_below;
pub(crate) use crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_fsm_reusable_blocks;
pub(crate) use crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_fsm_slab_rehome_start;

#[inline]
pub(crate) unsafe fn sift_fsm_alloc_below(
    index: *mut c_void,
    want: u64,
    cut: u32,
    meta: bool,
    to: *mut SiftExtentC,
    max: c_int,
) -> c_int {
    unsafe {
        crate::f2_fsm_manifest_ffi::fsm_rt_core::sift_fsm_alloc_below(
            index,
            want,
            cut,
            meta,
            to.cast(),
            max,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_uncommitted_guard_track_extents(
    guard: *mut c_void,
    to: *const SiftExtentC,
    n: c_int,
) {
    unsafe {
        crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_uncommitted_guard_track_extents(
            guard.cast(),
            to.cast(),
            n,
        )
    }
}
pub(crate) use super::reclaim::*;
pub(super) use crate::f2c_preagg_derived_ffi::derived_host_ops::{
    sift_host_derived_maint_can_write_pages, sift_host_derived_open_part_rec,
    sift_host_derived_part_tail_info, sift_host_derived_reclaim_pacer_defer,
    sift_host_derived_reclaimable_blocks, sift_host_derived_relocate_batch_exec,
    sift_host_derived_step_budget_spent, sift_host_derived_tail_blocks_from,
    sift_host_derived_tail_coarse, sift_host_derived_tail_shrink,
    sift_host_derived_u64set_build_from_parts, sift_host_derived_u64set_free,
};
pub(super) use crate::f2c_preagg_derived_ffi::derived_host_ops_ext::sift_host_derived_move_ready_tail;
pub(super) use crate::f2c_preagg_derived_ffi::derived_host_ops_ext::sift_host_derived_reclaim_pending;
pub(super) use crate::f2c_preagg_derived_ffi::derived_host_ops_ext::sift_host_derived_rehome_meta_slabs_pg;
pub(super) use crate::f2c_preagg_derived_ffi::derived_host_ops_ext::sift_host_derived_try_move_tail_loop;

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use crate::r3_f2_fm_ffi::fsm_release_guard::{
    sift_uncommitted_guard_abort_quiet, sift_uncommitted_guard_init,
};
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::derived_abi::{SiftDerivedLedger, SiftDerivedRecord};
use super::super::derived_io_read_ffi::sift_rs_derived_eval_tail_cut;
use super::super::derived_ledger_api::dir::derived_dir_touched_pages;
use super::super::derived_ledger_api::{CU64SetPrefix, sift_derived_get};
use super::super::derived_ops::{
    SiftExtentC, sift_rs_derived_batch_meta_need, sift_rs_derived_next_tail_cut,
    sift_rs_derived_part_hi_block, sift_rs_derived_tail_take_extents,
};
use super::super::derived_sched_tail_ffi::{
    SiftIdleTailCandC, sift_derived_classify_live_tail_page, sift_derived_compute_span_cut,
    sift_derived_live_tail_part_owns_hw, sift_derived_part_touches_tail_rs,
    sift_derived_plan_idle_tail_cands, sift_derived_reclaim_pct_due,
    sift_derived_tail_attempt_budget_ok, sift_derived_tail_attempt_write_pages,
    sift_derived_tail_cut_precheck,
};

pub(super) const SIFT_TAIL_SHRINK_MIN_BLOCKS: u64 = 4;
pub(super) const SIFT_TAIL_SHRINK_FREE_PCT: u64 = 3;
const SIFT_TAIL_PIECES_PCT: u64 = 5;
const SIFT_TAIL_MOVE_BLOCKS: u64 = 8192;
const SIFT_TAIL_MAX_PIECES: u32 = 4096;
pub(super) const SIFT_DERIVED_PRE_BLOAT_PCT: u64 = 25;
const SIFT_FSM_META_SLAB: u32 = 256;
const SIFT_EXTLIST_CAP: u32 = 1016;
const SIFT_PT_PACKED_PART: u16 = 43;
const SIFT_PT_FSM_SLABS: u16 = 48;
const SIFT_DERIVED_READY: u8 = 2;
pub(super) const SIFT_MSTEP_DONE: c_int = 0;
pub(super) const SIFT_MSTEP_MORE: c_int = 1;
pub(super) const SIFT_MSTEP_DEFERRED: c_int = 3;

/// C-ABI mirror of `SiftDerivedPreReclaim` (`src/col/f2/derived/derived.h`, 3 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDerivedPreReclaim {
    pub clean: bool,
    pub bloated: bool,
    pub quarantined_bloat: bool,
}

const _: () = assert!(size_of::<CDerivedPreReclaim>() == 3);

/// Compact part geometry extracted from `SiftPart` by `sift_host_derived_part_tail_info`.
#[repr(C)]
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
    pub extents: *const SiftExtentC,
    pub is_packed: bool,
    pub is_remote: bool,
    pub _pad: [u8; 6],
}

/// Compact coarse tail counts extracted from `SiftTailCoarse`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTailCoarse {
    pub reusable: u64,
    pub quarantine: u64,
    pub meta_free: u64,
    pub struct_pending: u64,
    pub beyond_hw: u64,
    pub total: u64,
}

const _: () = assert!(size_of::<CTailCoarse>() == 48);

unsafe extern "C" {

    pub(super) fn sift_xid_unassignable() -> bool;

}

pub(super) use crate::core_runtime::spool_ffi::sift_spool_close;

unsafe fn live_tail_part(
    index: *mut c_void,
    previous: *const SiftDerivedLedger,
    hw: u32,
    skip_gen_from: u64,
    tail_dir: &mut bool,
) -> *const c_void {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_LIVE_TAIL_PART,
    );
    *tail_dir = false;
    // SAFETY: zero live `Drop` locals across PG buffer/part reads.
    unsafe {
        let mut ptype = 0u16;
        let mut pgen = 0u64;
        sift_host_derived_tail_page_peek(index, hw - 1, &mut ptype, &mut pgen);
        let pn = (*previous).n;
        let rgens = if pn > 0 {
            let p = host_alloc_bytes((pn as usize) * size_of::<u64>(), false).cast::<u64>();
            let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed();
            for i in 0..pn {
                let r = sift_derived_get(previous, i, item.as_mut_ptr());
                p.add(i as usize).write((*r).link.derived_gen);
            }
            p
        } else {
            ptr::null_mut()
        };
        let mut rec_idx: c_int = 0;
        let act = sift_derived_classify_live_tail_page(
            ptype,
            pgen,
            skip_gen_from,
            hw,
            (*previous).blocks,
            (*previous).nblocks,
            rgens,
            pn,
            &mut rec_idx,
        );
        if !rgens.is_null() {
            sift_host_free(rgens.cast());
        }
        if act == 1 {
            *tail_dir = true;
            return ptr::null();
        }
        if act == 2 {
            let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed();
            let rec = sift_derived_get(previous, rec_idx, item.as_mut_ptr());
            let part = sift_host_derived_open_part_rec(index, rec);
            let mut pi = CPartTailInfo::default();
            sift_host_derived_part_tail_info(part, &mut pi);
            if sift_derived_live_tail_part_owns_hw(
                ptype,
                hw,
                pi.is_packed,
                pi.is_remote,
                pi.stream_hi,
                pi.header_blk,
                pi.extlist_pages,
                pi.nextlist_pages,
            ) {
                return part;
            }
            if pi.is_packed || pi.is_remote {
                return ptr::null();
            }
        }
        if act != 0
            && ptype != SIFT_PT_PACKED_PART
            && ptype != SIFT_PT_FSM_SLABS
            && sift_fsm_is_meta_block(index, hw - 1)
        {
            *tail_dir = true;
        }
        ptr::null()
    }
}

/// Checks whether `p` has any block `>= cut` (`sift_derived_part_touches_tail`).
///
/// # Safety
/// `p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_part_touches_tail(
    p: *const c_void,
    cut: u32,
    pwant: *mut u64,
) -> bool {
    let mut pi = CPartTailInfo::default();
    // SAFETY: `p` is valid.
    unsafe {
        sift_host_derived_part_tail_info(p, &mut pi);
        let want = sift_host_derived_tail_blocks_from(pi.extents, pi.total_extents, cut);
        if !pwant.is_null() {
            pwant.write(want);
        }
        sift_derived_part_touches_tail_rs(
            pi.header_blk,
            want,
            pi.extlist_pages,
            pi.nextlist_pages,
            cut,
        )
    }
}

/// Allocates sub-extents covering `pwant` blocks from `to[..nto]` (`sift_derived_tail_take_extents`).
///
/// # Safety
/// `to`, `to_at`, `to_used`, and `pnto` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_tail_take_extents(
    to: *const SiftExtentC,
    nto: c_int,
    to_at: *mut c_int,
    to_used: *mut u32,
    pwant: u64,
    pnto: *mut c_int,
) -> *mut SiftExtentC {
    let mut pto: *mut SiftExtentC = ptr::null_mut();
    let mut n: c_int = 0;
    if pwant > 0 {
        // SAFETY: allocates `(nto + 1)` extents in host context and slices from `to`.
        unsafe {
            let cap = (nto + 1).max(1) as usize;
            pto = host_alloc_bytes(cap * size_of::<SiftExtentC>(), false).cast::<SiftExtentC>();
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_derived_tail_take_extents(
                    to,
                    nto,
                    to_at,
                    to_used,
                    pwant,
                    pto,
                    cap as c_int,
                    &mut n,
                    eb,
                )
            });
        }
    }
    // SAFETY: `pnto` is writable.
    unsafe { pnto.write(n) };
    pto
}

/// Computes highest block owned by `p` (`sift_derived_part_hi_block`).
///
/// # Safety
/// `p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_part_hi_block(p: *const c_void) -> u32 {
    let mut pi = CPartTailInfo::default();
    let mut hi = 0u32;
    // SAFETY: `p` is valid.
    unsafe {
        sift_host_derived_part_tail_info(p, &mut pi);
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_part_hi_block(
                pi.header_blk,
                pi.stream_hi,
                pi.extlist_pages,
                pi.nextlist_pages,
                &mut hi,
                eb,
            )
        });
    }
    hi
}

pub(super) unsafe fn tail_rehome_start(index: *mut c_void, hw: u32, reusable: u64) -> u32 {
    // SAFETY: `index` is valid.
    unsafe {
        let mut top = sift_fsm_slab_rehome_start(index, hw);
        if top == INVALID_BLOCK_NUMBER && reusable > 0 && reusable < u64::from(hw) {
            top = sift_fsm_slab_rehome_start(index, hw - (reusable as u32));
        }
        top
    }
}

/// Evaluates whether a derived index can relocate its tail below `*cut_out` (`sift_derived_tail_cut`).
///
/// # Safety
/// `index` and `cut_out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_tail_cut(
    index: *mut c_void,
    _previous: *const SiftDerivedLedger,
    hw: u32,
    cut_out: *mut u32,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG/FSM calls.
    unsafe {
        let mut nblocks = 0u32;
        let _ = sift_host_derived_meta_hw(index, &mut nblocks);
        let eff_hw = sift_fsm_effective_high_water(index, hw, nblocks);
        let mut reusable = 0u64;
        let mut has_pending = false;
        let mut top = tail_rehome_start(index, hw, 0);
        let avail =
            sift_host_derived_reclaimable_blocks(index, hw, top, &mut reusable, &mut has_pending);
        top = tail_rehome_start(index, hw, reusable);
        let avail = if top != INVALID_BLOCK_NUMBER {
            sift_host_derived_reclaimable_blocks(index, hw, top, &mut reusable, &mut has_pending)
        } else {
            avail
        };
        if !sift_derived_tail_cut_precheck(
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
            let mut dummy_r = 0u64;
            let mut dummy_p = false;
            sift_host_derived_reclaimable_blocks(index, hw, top, &mut dummy_r, &mut dummy_p)
        } else {
            0
        };
        let rcut = if top != INVALID_BLOCK_NUMBER {
            sift_fsm_rehome_cut(index, top, eff_hw)
        } else {
            INVALID_BLOCK_NUMBER
        };
        let mut ok = false;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_eval_tail_cut(
                eff_hw,
                reusable,
                avail2,
                top,
                rcut,
                SIFT_TAIL_SHRINK_MIN_BLOCKS,
                SIFT_TAIL_PIECES_PCT,
                SIFT_TAIL_SHRINK_FREE_PCT,
                SIFT_TAIL_MOVE_BLOCKS,
                cut_out,
                &mut ok,
                eb,
            )
        });
        ok
    }
}

/// Attempt loop body called under PG_TRY from `sift_host_derived_try_move_tail_loop`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
unsafe fn alloc_u32_triples(np: usize) -> [*mut u32; 3] {
    if np == 0 {
        return [ptr::null_mut(); 3];
    }
    let bytes = np * size_of::<u32>();
    // SAFETY: allocates 3 PG-managed u32 arrays of `np` elements.
    unsafe {
        [
            host_alloc_bytes(bytes, false).cast::<u32>(),
            host_alloc_bytes(bytes, false).cast::<u32>(),
            host_alloc_bytes(bytes, false).cast::<u32>(),
        ]
    }
}

pub unsafe extern "C" fn sift_rs_derived_move_tail_attempts(
    index: *mut c_void,
    previous: *const SiftDerivedLedger,
    next: *mut SiftDerivedLedger,
    parts: *mut *const c_void,
    mut nparts: c_int,
    mut cut: u32,
    span_cut: u32,
    hw: u32,
    max_dir: u32,
    reusable: u64,
    guard: *mut c_void,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG/FSM calls.
    unsafe {
        for _attempt in 0..16 {
            let mut kept: c_int = 0;
            let mut want_data = 0u64;
            let mut want_meta = 0u32;
            for i in 0..nparts {
                let p = *parts.add(i as usize);
                let mut pwant = 0u64;
                if !sift_derived_part_touches_tail(p, cut, &mut pwant) {
                    continue;
                }
                let mut pi = CPartTailInfo::default();
                sift_host_derived_part_tail_info(p, &mut pi);
                parts.add(kept as usize).write(p);
                kept += 1;
                want_data += pwant;
                want_meta += 1 + (pi.nextlist_pages as u32);
            }
            nparts = kept;
            if nparts == 0 && max_dir <= cut {
                break;
            }
            let moved_gens = sift_host_derived_u64set_build_from_parts(parts, nparts);
            let dir_meta = derived_dir_touched_pages(
                previous,
                (*next).records,
                moved_gens.cast::<CU64SetPrefix>(),
                cut,
            );
            sift_host_derived_u64set_free(moved_gens);
            want_meta += dir_meta;
            if sift_derived_tail_attempt_budget_ok(
                want_meta,
                SIFT_FSM_META_SLAB,
                hw,
                cut,
                SIFT_TAIL_SHRINK_MIN_BLOCKS as u32,
                want_data,
                reusable,
            ) {
                let wpages = sift_derived_tail_attempt_write_pages(want_data, nparts, dir_meta);
                if !sift_host_derived_maint_can_write_pages(index, wpages) {
                    break;
                }
                let mut nto: c_int = 0;
                let mut to: *mut SiftExtentC = ptr::null_mut();
                if want_data > 0 {
                    let max = want_data.min(u64::from(SIFT_TAIL_MAX_PIECES)) as c_int;
                    to = host_alloc_bytes((max as usize) * size_of::<SiftExtentC>(), false)
                        .cast::<SiftExtentC>();
                    nto = sift_fsm_alloc_below(index, want_data, cut, false, to, max);
                    if nto > 0 {
                        sift_uncommitted_guard_track_extents(guard, to, nto);
                    }
                }
                if want_data == 0 || nto > 0 {
                    let np = nparts.max(0) as usize;
                    let [te, eo, il] = alloc_u32_triples(np);
                    for i in 0..np {
                        let mut pi = CPartTailInfo::default();
                        sift_host_derived_part_tail_info(*parts.add(i), &mut pi);
                        te.add(i).write(pi.total_extents);
                        eo.add(i).write(pi.extents_off);
                        il.add(i).write(pi.inline_meta_len);
                    }
                    let mut final_meta = dir_meta;
                    pg_rs_call(ptr::null_mut(), |eb| {
                        sift_rs_derived_batch_meta_need(
                            te,
                            eo,
                            il,
                            nparts,
                            dir_meta,
                            nto as u32,
                            SIFT_PAGE_PAYLOAD as u32,
                            size_of::<SiftExtentC>() as u32,
                            SIFT_EXTLIST_CAP,
                            &mut final_meta,
                            eb,
                        )
                    });
                    if !te.is_null() {
                        sift_host_free(te.cast());
                        sift_host_free(eo.cast());
                        sift_host_free(il.cast());
                    }
                    if final_meta <= SIFT_FSM_META_SLAB
                        && sift_fsm_move_meta_below(index, cut, final_meta)
                    {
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
            let mut next_cut = cut;
            let mut cont = false;
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_derived_next_tail_cut(
                    cut,
                    span_cut,
                    hw,
                    SIFT_TAIL_SHRINK_MIN_BLOCKS as u32,
                    &mut next_cut,
                    &mut cont,
                    eb,
                )
            });
            if !cont {
                break;
            }
            cut = next_cut;
        }
        false
    }
}

/// Relocates live tail parts below a shrink cut (`sift_derived_move_idle_tail`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_move_idle_tail(
    index: *mut c_void,
    previous: *const SiftDerivedLedger,
    guard: *mut c_void,
    skip_gen_from: u64,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_MOVE_IDLE_TAIL,
    );
    // SAFETY: zero live `Drop` locals across PG/FSM calls.
    unsafe {
        let mut nblocks = 0u32;
        let raw_hw = sift_host_derived_meta_hw(index, &mut nblocks);
        let hw = sift_fsm_effective_high_water(index, raw_hw, nblocks);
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
        let reusable = sift_fsm_reusable_blocks(index);
        let span_cut = sift_derived_compute_span_cut(
            hw,
            reusable,
            SIFT_TAIL_SHRINK_MIN_BLOCKS,
            SIFT_TAIL_MOVE_BLOCKS,
        );
        let mut next = *previous;
        next.input = ptr::null_mut();
        next.records = if next.n > 0 {
            let p = host_alloc_bytes((next.n as usize) * size_of::<SiftDerivedRecord>(), false)
                .cast::<SiftDerivedRecord>();
            for i in 0..next.n {
                let _ = sift_derived_get(previous, i, p.add(i as usize));
            }
            p
        } else {
            ptr::null_mut()
        };
        let mut live_info = CPartTailInfo::default();
        if !part.is_null() {
            sift_host_derived_part_tail_info(part, &mut live_info);
        }
        let mut cands_vec: Vec<SiftIdleTailCandC> = Vec::new();
        let mut cand_parts_vec: Vec<*const c_void> = Vec::new();
        let mut seen = std::collections::HashSet::<u64>::new();
        for i in 0..(next.n as usize) {
            let r = &*next.records.add(i);
            if r.link.derived_gen == 0 || !seen.insert(r.link.derived_gen) {
                continue;
            }
            let p = if !part.is_null() && r.link.derived_gen == live_info.part_gen {
                part
            } else {
                sift_host_derived_open_part_rec(index, r)
            };
            if !sift_derived_part_touches_tail(p, cut, ptr::null_mut()) {
                continue;
            }
            let mut pi = CPartTailInfo::default();
            sift_host_derived_part_tail_info(p, &mut pi);
            cand_parts_vec.push(p);
            cands_vec.push(SiftIdleTailCandC {
                part_gen: pi.part_gen,
                hi_block: sift_derived_part_hi_block(p),
                is_immovable: pi.is_packed
                    || pi.is_remote
                    || (skip_gen_from != 0 && pi.part_gen >= skip_gen_from),
                is_live_part: !part.is_null() && p == part,
                pad: [0; 2],
            });
        }
        drop(seen);
        let live_blocks = if !part.is_null() && live_info.total_extents > 0 {
            sift_host_derived_tail_blocks_from(live_info.extents, live_info.total_extents, cut)
        } else {
            0
        };
        let nc = cands_vec.len();
        let mut kept_idx = vec![0 as c_int; nc.max(1)];
        let mut nparts: c_int = 0;
        let ok = sift_derived_plan_idle_tail_cands(
            cands_vec.as_ptr(),
            nc as c_int,
            live_blocks,
            &mut cut,
            hw,
            SIFT_TAIL_SHRINK_MIN_BLOCKS as u32,
            kept_idx.as_mut_ptr(),
            &mut nparts,
        );
        if !ok {
            return false;
        }
        let parts_pg = if nparts > 0 {
            let p = host_alloc_bytes((nparts as usize) * size_of::<*const c_void>(), false)
                .cast::<*const c_void>();
            for i in 0..(nparts as usize) {
                p.add(i).write(cand_parts_vec[kept_idx[i] as usize]);
            }
            p
        } else {
            ptr::null_mut()
        };
        drop(cands_vec);
        drop(cand_parts_vec);
        drop(kept_idx);
        let mut max_dir = 0u32;
        for i in 0..((*previous).nblocks as usize) {
            max_dir = max_dir.max(*(*previous).blocks.add(i) + 1);
        }
        sift_host_derived_try_move_tail_loop(
            index, previous, &mut next, parts_pg, nparts, cut, span_cut, hw, max_dir, reusable,
            guard,
        )
    }
}

pub(super) unsafe fn derived_reclaim_at_pct(index: *mut c_void, pct: u64) -> bool {
    // SAFETY: `index` is valid.
    unsafe {
        let mut hw = 0u32;
        let mut nblocks = 0u32;
        let mut coarse = CTailCoarse::default();
        sift_host_derived_tail_coarse(
            index,
            false,
            0,
            ptr::null_mut(),
            &mut hw,
            &mut nblocks,
            &mut coarse,
        );
        if !sift_derived_reclaim_pct_due(coarse.total, nblocks, SIFT_TAIL_SHRINK_MIN_BLOCKS, pct) {
            return false;
        }
        let top = tail_rehome_start(index, hw, coarse.reusable);
        let mut dummy_r = 0u64;
        let mut dummy_p = false;
        let avail =
            sift_host_derived_reclaimable_blocks(index, hw, top, &mut dummy_r, &mut dummy_p);
        sift_derived_reclaim_pct_due(avail, nblocks, SIFT_TAIL_SHRINK_MIN_BLOCKS, pct)
    }
}
