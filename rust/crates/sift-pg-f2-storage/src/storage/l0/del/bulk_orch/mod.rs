pub(crate) mod api;
mod lf;
mod locked;
use crate::abi::sift_types::CSiftPartDesc;
use crate::c::limit_of;
use crate::f2::manifest::col_delta_idx::CSiftCdRemapMap;
use crate::f2::manifest::mf::rt_read::route_check_inner;
use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::build::core::pg::build::sift_r3_bld_manifest_new_gen_try;
use crate::f2::storage::l0::del::bulk::{
    CombinedRecs, PartLocateHit, collect_unresolved_waiting, combine_recs, sift_rs_del_locate_part_with_cs,
};
use crate::f2::storage::l0::del::delete::CandSet;
use crate::f2::storage::l0::del::pend::{
    CPendDelSnap, SiftR3PendDelReadChainArgs, sift_r3_pend_del_read_chain, sift_r3_pend_del_settleable,
    sift_r3_pend_del_stamp, sift_r3_pend_del_trim_settled,
};
use crate::f2::storage::l0::del::route_slab::sift_r3_pend_del_chain_ready_at;
use crate::f2::storage::l0::del::{
    CPartTailViewBuf, CPartitionEntryBuf, CPendDelRec, del_manifest_find_entry, sift_r3_del_manifest_find_key_try,
    sift_r3_del_part_tail_read_try, sift_r3_del_pd_append_try,
};
use crate::f2::storage::l0::delvec::{
    CChainStamp, CDvAppend, CDvStream, sift_r3_dv_image_merge, sift_r3_dv_prepare_delta, sift_r3_dv_stamp,
    sift_r3_dv_write_streams_try,
};
use crate::f2::storage::l0::ops::slab_flush::flush_slab;
use crate::f2::storage::root::pg_prims::{sift_f2_pg_check_interrupts_try, sift_f2_pg_maint_step_budget_spent};
use crate::manifest::mf::rt_parts::visit_parts;
use crate::storage::l0::del::bulk_orch::api::*;
use core::ffi::c_int;
use core::ops::ControlFlow;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::BoundBytes;
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, PartLock};
use std::collections::HashSet;
const SIFT_DEL_LOCKFREE_RETRIES: i64 = 4;
use crate::f2::storage::abi::consts::{SIFT_DEL_SLAB_BUSY, SIFT_PD_CHAIN_ALL};
pub(super) unsafe fn build_remapped_set(rm: *const CSiftCdRemapMap) -> HashSet<u64> {
    unsafe {
        let mut set = HashSet::new();
        if !rm.is_null() {
            let r = &*rm;
            for i in 0..r.n.max(0) as usize {
                set.insert((*r.slot.add(i)).part_gen);
            }
        }
        set
    }
}
pub(super) unsafe fn del_entry_tail(
    rel: &HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    e: &mut CSiftPartitionEntry,
    tv: &mut CPartTailViewBuf,
) -> Result<bool, SiftError> {
    unsafe {
        let found = del_manifest_find_entry(
            rel,
            part_id,
            key_lo.as_ptr(),
            core::ptr::from_mut(e).cast::<CPartitionEntryBuf>(),
        )?;
        if !found {
            return Ok(false);
        }
        sift_r3_del_part_tail_read_try(rel, core::ptr::from_ref(e).cast::<CPartitionEntryBuf>(), tv)?;
        Ok(true)
    }
}
pub(super) unsafe fn write_merged_dv(
    rel: &HostRel,
    part_id: u32,
    d: &CSiftPartDesc,
    hit: &PartLocateHit<'_>,
    dv_gen_cur: &mut u64,
    gen_end: &mut u64,
    nwant: u64,
    guard: &mut crate::manifest::fsm::release_guard::UncommittedGuard,
) -> Result<CSiftPartDesc, SiftError> {
    unsafe {
        if *dv_gen_cur == *gen_end {
            let g0 = sift_r3_bld_manifest_new_gen_try(rel.as_ptr(), nwant as c_int)?;
            *dv_gen_cur = g0;
            *gen_end = g0 + nwant;
        }
        let dv_gen = *dv_gen_cur;
        *dv_gen_cur += 1;
        let (bytes, len) = sift_r3_dv_image_merge(hit.dead_rows, hit.marks, d.part_gen, dv_gen, hit.grows)?;
        let stream = CDvStream { dv_gen, bytes, len, _pad: 0 };
        let mut next = *d;
        next.dv_blk = INVALID_BLOCK_NUMBER;
        sift_r3_dv_write_streams_try(rel, part_id, &[stream], &mut [&mut next], Some(guard))?;
        Ok(next)
    }
}
pub(super) unsafe fn compute_pend_settleable(
    rel: &HostRel,
    part_id: u64,
    pend_pages: *const u32,
    check_np: c_int,
    nsettle: c_int,
    settled: u32,
) -> Result<(c_int, c_int, u32), SiftError> {
    unsafe {
        let (mut nin_recs, mut npin) = (0, 0);
        (sift_r3_pend_del_settleable(rel, part_id, pend_pages, check_np, nsettle, &mut nin_recs, &mut npin))?;
        let pend_base = if npin > 0 { *pend_pages.add((npin - 1) as usize) } else { settled };
        Ok((nin_recs, npin, pend_base))
    }
}
pub(super) unsafe fn append_pend_release_extents(
    rel_ext: &mut *mut CExtent,
    nrel: &mut c_int,
    pend_pages: *const u32,
    npin: c_int,
    npend_pages: c_int,
    settled_pages: &[u32],
) -> Result<(), SiftError> {
    unsafe {
        let mut init_exts = Vec::new();
        for i in npin..npend_pages {
            init_exts.push(CExtent { start: *pend_pages.add(i as usize), nblocks: 1 });
        }
        for &start in settled_pages {
            init_exts.push(CExtent { start, nblocks: 1 });
        }
        if !init_exts.is_empty() {
            if let Some(mut dst) =
                sift_pg_core::sys::root::extent::ReleaseExtents::from_raw(rel_ext as *mut *mut CExtent, nrel)
            {
                dst.append(&init_exts)?;
            }
        }
    }
    Ok(())
}

unsafe fn stage_fold_pend(
    rel: &HostRel,
    part_id: u64,
    tv: &CPartTailViewBuf,
    ed: &mut CDelCommitEdit,
    pend_base: u32,
    keep: &[CPendDelRec],
    waiting: &[CPendDelRec],
    wait: u16,
    suffix: &[CPendDelRec],
    suffix_wait: u16,
    pend_head_out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let mut blk = sift_r3_del_pend_settle_try(rel, part_id, pend_base, keep)?;
        ed.new_pend_del_blk = blk;
        *pend_head_out = blk;
        if !waiting.is_empty() {
            blk = sift_r3_del_pend_chain_try(rel, part_id, blk, waiting, wait)?;
            ed.new_pend_del_blk = blk;
            *pend_head_out = blk;
        }
        if !suffix.is_empty() {
            blk = sift_r3_del_pend_chain_try(rel, part_id, blk, suffix, suffix_wait)?;
            ed.new_pend_del_blk = blk;
            *pend_head_out = blk;
        }
        ed.set_pend_del = ed.new_pend_del_blk != tv.pd_head();
        if ed.set_pend_del && ed.new_pend_del_blk != INVALID_BLOCK_NUMBER {
            let mut pst = CChainStamp::default();
            sift_r3_pend_del_stamp(rel, part_id, ed.new_pend_del_blk, SIFT_PD_CHAIN_ALL, &mut pst)?;
            ed.new_pend_del_pages = pst.pages;
            ed.new_pend_del_recs = pst.count;
        }
        Ok(())
    }
}
unsafe fn commit_edit_and_disarm(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    tv: &CPartTailViewBuf,
    ed: &CDelCommitEdit,
    guard: &mut BulkDeleteGuard,
    pend_rb: &mut PendRollbackGuard<'_>,
) -> Result<(), SiftError> {
    let mut committed = false;
    let cres = unsafe { sift_r3_del_commit_edit_try(rel, entry, tv, ed, &mut committed) };
    if committed {
        guard.disarm();
        pend_rb.active = false;
    }
    cres?;
    guard.disarm();
    pend_rb.active = false;
    Ok(())
}
pub(super) fn append_pd_recs(
    rel: &HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    recs: &[CPendDelRec],
    waiting: u16,
) -> Result<(), SiftError> {
    if recs.is_empty() {
        return Ok(());
    }
    sift_r3_del_pd_append_try(rel, part_id, key_lo, recs, waiting).map(|_| ())
}

unsafe fn build_stage_and_commit(
    rel: &HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    entry: &CSiftPartitionEntry,
    tv: &CPartTailViewBuf,
    updated: &[CSiftPartDesc],
    rel_ext: *const CExtent,
    nrel: c_int,
    fold: bool,
    keep: &[CPendDelRec],
    waiting: &[CPendDelRec],
    wait: u16,
    suffix: &[CPendDelRec],
    tail_wait: u16,
    guard: &mut BulkDeleteGuard,
    pend_rb: &mut PendRollbackGuard<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let mut ed = CDelCommitEdit {
            part_id,
            key_lo: key_lo.as_ptr(),
            update_parts: updated.as_ptr(),
            nupdate: updated.len() as c_int,
            release: rel_ext,
            nrelease: nrel,
            set_pend_del: false,
            new_pend_del_blk: INVALID_BLOCK_NUMBER,
            new_pend_del_pages: 0,
            new_pend_del_recs: 0,
        };
        if fold {
            stage_fold_pend(
                rel,
                part_id,
                tv,
                &mut ed,
                pend_rb.pend_base,
                keep,
                waiting,
                wait,
                suffix,
                tail_wait,
                &mut pend_rb.pend_head,
            )?;
        }
        commit_edit_and_disarm(rel, entry, tv, &ed, guard, pend_rb)
    }
}
pub(super) struct PartScanArgs<'a> {
    pub rel: &'a HostRel,
    pub part_id: u64,
    pub entry: &'a CSiftPartitionEntry,
    pub comb: &'a CombinedRecs<'a>,
    pub done: &'a mut [bool],
    pub remapped: &'a HashSet<u64>,
    pub remap: Option<&'a CSiftCdRemapMap>,
    pub budgeted: bool,
    pub remaining: c_int,
}
pub(super) unsafe fn try_prepare_dv_delta(
    d: &CSiftPartDesc,
    hit: &PartLocateHit<'_>,
    dst_cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut CDvAppend, SiftError> {
    unsafe {
        if hit.marks.is_empty() || hit.unaborted || !dvd_part_takes(d) {
            return Ok(ptr::null_mut());
        }
        let image = hit.dead_rows.ok_or_else(|| SiftError::invariant("deletion vector missing for delta"))?;
        sift_r3_dv_prepare_delta(d, image, hit.marks, dst_cx)
    }
}
unsafe fn scan_parts_until_budget<F>(
    args: &mut PartScanArgs<'_>,
    cx_name: *const core::ffi::c_char,
    mut on_hit: F,
) -> Result<(), SiftError>
where
    F: FnMut(u64, &CSiftPartDesc, PartLocateHit<'_>, &CxScopeGuard) -> Result<c_int, SiftError>,
{
    unsafe {
        let pcx = CxScopeGuard::create_inactive(cx_name)?;
        let cs = CandSet::build(args.comb.recs);
        let mut left = u64::from(args.entry.nparts);
        visit_parts(args.rel, &*ptr::from_ref(args.entry).cast(), &mut |part| {
            if args.remaining <= 0 || (args.budgeted && sift_f2_pg_maint_step_budget_spent()) {
                return Ok(ControlFlow::Break(()));
            }
            let d = &*ptr::from_ref(part).cast::<CSiftPartDesc>();
            sift_pg_base::host_result!(sift_f2_pg_check_interrupts_try())?;
            let remapped = args.remapped.contains(&d.part_gen);
            if remapped || cs.may_hold(args.done, d.tid_min, d.tid_max) {
                let (lo, hi) = if remapped { (0, 0) } else { (d.tid_min, d.tid_max) };
                pcx.switch();
                args.remaining -= sift_rs_del_locate_part_with_cs(
                    args.rel,
                    d,
                    args.part_id,
                    &cs,
                    lo,
                    hi,
                    args.done,
                    args.remap,
                    |hit| on_hit(left, d, hit, &pcx),
                )?;
                crate::storage::common::pg_mcxt_reset(pcx.cx);
            }
            left -= 1;
            Ok(ControlFlow::Continue(()))
        })
    }
}

pub(crate) unsafe fn del_bulk_range_orch(
    rel: &HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    key_hi: Option<&BoundBytes>,
    recs_in: &[CPendDelRec],
    fold: bool,
    spec: Option<&sift_pg_base::abi::CSiftPartSpec>,
) -> Result<c_int, SiftError> {
    unsafe {
        let nested = PartLock::Change.of(rel, part_id).held(LockMode::EXCLUSIVE);
        let max_retries = limit_of(c"del_lockfree_retries", SIFT_DEL_LOCKFREE_RETRIES) as c_int;
        if recs_in.is_empty() {
            let mut entry: CSiftPartitionEntry = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut tv = CPartTailViewBuf([0; 264]);
            if del_entry_tail(rel, part_id, key_lo, &mut entry, &mut tv)? && tv.pd_head() == INVALID_BLOCK_NUMBER {
                return Ok(0);
            }
        }
        let mut tracker = sift_pg_base::abi::engine::CMemTracker::default();
        let mut mem = MemGuard::enter(&mut tracker)?;
        let mut resolved = 0;
        if !nested && (!recs_in.is_empty() || fold) && spec.is_some() {
            let mut fell_back_l0 = false;
            for attempt in 0..max_retries {
                if attempt > 0 {
                    sift_pg_base::host_result!(sift_f2_pg_check_interrupts_try())?;
                    if recs_in.is_empty()
                        && (crate::host::bindings().maint.sift_maint_step_active)()
                        && sift_f2_pg_maint_step_budget_spent()
                    {
                        return Ok(0);
                    }
                }
                let mut probe: CSiftPartitionEntry = sift_pg_base::zero::FromZeros::new_zeroed();
                let mut tv = CPartTailViewBuf([0; 264]);
                if key_hi.is_some() && !route_check_inner(rel, part_id, key_lo, key_hi)?.1 {
                    return Ok(-1);
                }
                if !del_entry_tail(rel, part_id, key_lo, &mut probe, &mut tv)? {
                    return Ok(if key_hi.is_some() { -1 } else { 0 });
                }
                if tv.l0_head() != INVALID_BLOCK_NUMBER {
                    fell_back_l0 = true;
                    break;
                }
                if recs_in.is_empty() && tv.pd_head() == INVALID_BLOCK_NUMBER {
                    return Ok(0);
                }
                let mut range_changed = false;
                let ok = {
                    let _acx = CxScopeGuard::enter(c"sift del bulk attempt".as_ptr())?;
                    crate::storage::l0::del::bulk_orch::lf::lf_attempt(
                        rel,
                        part_id,
                        key_lo,
                        key_hi,
                        recs_in,
                        fold,
                        &mut mem,
                        &mut resolved,
                        &mut range_changed,
                    )?
                };
                if range_changed {
                    return Ok(-1);
                }
                if ok {
                    return Ok(resolved);
                }
            }
            if !fell_back_l0 && recs_in.is_empty() && (crate::host::bindings().maint.sift_maint_step_active)() {
                return Ok(0);
            }
        }
        for tries in 0..=max_retries {
            let allow_flush = !nested && key_hi.is_none() && tries < max_retries;
            let result = {
                let _lcx = CxScopeGuard::enter(c"sift del bulk locked".as_ptr())?;
                locked::del_bulk_locked(rel, part_id, key_lo, key_hi, recs_in, fold, spec, &mut mem, allow_flush)?
            };
            match result {
                locked::LockedDelete::Done(n) => return Ok(n),
                locked::LockedDelete::Flush(head, layout) => {
                    if recs_in.is_empty() && sift_f2_pg_maint_step_budget_spent() {
                        return Ok(0);
                    }
                    flush_slab(rel, part_id, key_lo, layout, head)?;
                }
            }
        }
        Ok(resolved)
    }
}
