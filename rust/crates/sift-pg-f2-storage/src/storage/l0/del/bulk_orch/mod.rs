use sift_pg_base::zero::FromZeros;
pub(crate) mod api;
mod lf;
mod locked;
use crate::c::sift_host_limit_get;
use crate::f2::manifest::col_delta_idx::CSiftCdRemapMap;
use crate::f2::storage::abi::base::{CExtent, CPartDesc};
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::build::core::build::sift_r3_bld_manifest_new_gen_try;
use crate::f2::storage::l0::del::bulk::{
    SiftRsDelCombineRecsArgs, SiftRsDelLocatePartArgs, SiftRsDelUnresolvedWaitingAllocArgs,
    sift_rs_del_combine_recs, sift_rs_del_locate_part, sift_rs_del_part_may_hold,
    sift_rs_del_unresolved_waiting_alloc,
};
use crate::f2::storage::l0::del::pend::{
    CPendDelSnap, SiftR3PendDelReadChainArgs, sift_r3_pend_del_read_chain,
    sift_r3_pend_del_settleable, sift_r3_pend_del_stamp, sift_r3_pend_del_trim_settled,
};
use crate::f2::storage::l0::del::route_slab::{
    SiftR3PendDelChainReadyAtArgs, sift_r3_pend_del_chain_ready_at,
};
use crate::f2::storage::l0::del::{
    CPartTailViewBuf, CPartitionEntryBuf, CPendDelRec, SiftR3DelPdAppendTryArgs,
    sift_r3_del_manifest_find_entry_try, sift_r3_del_manifest_find_key_try,
    sift_r3_del_part_lock_held, sift_r3_del_part_tail_read_try, sift_r3_del_pd_append_try,
};
use crate::f2::storage::l0::delvec::{
    CChainStamp, CDvAppend, CDvImage, CDvMark, CDvStream, SiftR3DvImageMergeArgs,
    sift_r3_dv_image_merge, sift_r3_dv_prepare_delta, sift_r3_dv_stamp,
    sift_r3_dv_write_streams_try,
};
use crate::f2::storage::l0::ops::sift_r3_l0_manifest_route_check_try;
use crate::f2::storage::l0::ops::slab_flush::sift_r3_l0_slab_flush_at;
use crate::f2::storage::root::pg_prims::{
    sift_f2_pg_check_interrupts_try, sift_f2_pg_maint_step_budget_spent,
};
use crate::storage::l0::del::bulk_orch::api::*;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;
use std::collections::HashSet;
const SIFT_DEL_LOCKFREE_RETRIES: i64 = 4;
use crate::f2::storage::abi::consts::{SIFT_DEL_SLAB_BUSY, SIFT_PD_CHAIN_ALL};
pub(super) struct CombinedRecs {
    pub recs: *mut CPendDelRec,
    pub keep: *mut CPendDelRec,
    pub nkeep: c_int,
    pub running: *mut bool,
    pub n: c_int,
}
pub(super) unsafe fn combine_recs(
    pend: *const CPendDelRec,
    npend: c_int,
    recs_in: *const CPendDelRec,
    n_in: c_int,
) -> Result<CombinedRecs, SiftError> {
    let mut out = CombinedRecs {
        recs: ptr::null_mut(),
        keep: ptr::null_mut(),
        nkeep: 0,
        running: ptr::null_mut(),
        n: 0,
    };
    unsafe {
        sift_rs_del_combine_recs(SiftRsDelCombineRecsArgs {
            pend,
            npend,
            recs_in,
            n_in,
            recs_out: &mut out.recs,
            keep_out: &mut out.keep,
            nkeep_out: &mut out.nkeep,
            running_out: &mut out.running,
            out_n: &mut out.n,
        })
    }?;
    Ok(out)
}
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
pub(super) unsafe fn route_check(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    out_entry: &mut CSiftPartitionEntry,
) -> Result<bool, SiftError> {
    let mut ok = false;
    let mut eb = SiftErrBuf::default();
    check_st(
        unsafe {
            sift_r3_l0_manifest_route_check_try(
                rel,
                part_id,
                key_lo,
                key_hi,
                core::ptr::from_mut(out_entry).cast(),
                &mut ok,
                &mut eb,
            )
        },
        &eb,
    )?;
    Ok(ok)
}
pub(super) unsafe fn del_entry_tail(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    e: &mut CSiftPartitionEntry,
    tv: &mut CPartTailViewBuf,
) -> Result<bool, SiftError> {
    unsafe {
        let mut found = false;
        let mut eb = SiftErrBuf::default();
        check_st(
            sift_r3_del_manifest_find_entry_try(
                rel,
                part_id,
                key_lo,
                core::ptr::from_mut(e).cast::<CPartitionEntryBuf>(),
                &mut found,
                &mut eb,
            ),
            &eb,
        )?;
        if !found {
            return Ok(false);
        }
        check_st(
            sift_r3_del_part_tail_read_try(
                rel,
                core::ptr::from_ref(e).cast::<CPartitionEntryBuf>(),
                tv,
                &mut eb,
            ),
            &eb,
        )?;
        Ok(true)
    }
}
pub(super) struct PartLocateHit {
    pub nm: c_int,
    pub mk: *mut CDvMark,
    pub dead_rows: *const CDvImage,
    pub ngranules: u32,
    pub grows: *mut u16,
    pub unaborted: bool,
}
pub(super) struct LocatePartIfCandidateArgs<'a0, 'a1> {
    pub(super) rel: *mut HostRel,
    pub(super) d: *const CPartDesc,
    pub(super) part_id: u64,
    pub(super) recs: *const CPendDelRec,
    pub(super) n: c_int,
    pub(super) done: &'a0 mut [bool],
    pub(super) remapped: &'a1 HashSet<u64>,
    pub(super) rm_ptr: *const CSiftCdRemapMap,
    pub(super) part_cx: *mut sift_abi::HostMemCtx,
}
pub(super) unsafe fn locate_part_if_candidate(
    LocatePartIfCandidateArgs {
        rel,
        d,
        part_id,
        recs,
        n,
        done,
        remapped,
        rm_ptr,
        part_cx,
    }: LocatePartIfCandidateArgs<'_, '_>,
) -> Result<Option<PartLocateHit>, SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        check_st(sift_f2_pg_check_interrupts_try(&mut eb), &eb)?;
        if !remapped.contains(&((*d).part_gen)) {
            let mut may = true;
            (sift_rs_del_part_may_hold(
                recs,
                n,
                done.as_ptr(),
                pd_full(d).tid_min,
                pd_full(d).tid_max,
                &mut may,
            ))?;
            if !may {
                return Ok(None);
            }
        }
        sift_r3_mcxt_switch(part_cx);
        let mut hit = PartLocateHit {
            nm: 0,
            mk: ptr::null_mut(),
            dead_rows: ptr::null(),
            ngranules: 0,
            grows: ptr::null_mut(),
            unaborted: false,
        };
        (sift_rs_del_locate_part(SiftRsDelLocatePartArgs {
            rel,
            d,
            part_id,
            recs,
            n,
            done: done.as_mut_ptr(),
            mk_out: &mut hit.mk,
            dead_out: (&raw mut hit.dead_rows),
            rm: rm_ptr.cast(),
            ngranules_out: &mut hit.ngranules,
            grows_out: &mut hit.grows,
            unaborted_out: &mut hit.unaborted,
            nm_out: &mut hit.nm,
        }))?;
        Ok(Some(hit))
    }
}
pub(super) struct WriteMergedDvArgs<'a0, 'a1> {
    pub(super) ngranules: u32,
    pub(super) grows: *const u16,
    pub(super) dv_gen_cur: &'a0 mut u64,
    pub(super) gen_end: &'a1 mut u64,
    pub(super) nwant: u64,
    pub(super) guard: *mut c_void,
    pub(super) outp: *mut CPartDesc,
}
impl<'a0, 'a1> WriteMergedDvArgs<'a0, 'a1> {
    #[inline(always)]
    pub(super) fn new(
        ngranules: u32,
        grows: *const u16,
        dv_gen_cur: &'a0 mut u64,
        gen_end: &'a1 mut u64,
        nwant: u64,
        guard: *mut c_void,
        outp: *mut CPartDesc,
    ) -> Self {
        Self {
            ngranules,
            grows,
            dv_gen_cur,
            gen_end,
            nwant,
            guard,
            outp,
        }
    }
}

pub(super) unsafe fn write_merged_dv(
    rel: *mut HostRel,
    part_id: u32,
    d: *const CPartDesc,
    img: *const CDvImage,
    v: *const CDvMark,
    nm: c_int,
    WriteMergedDvArgs {
        ngranules,
        grows,
        dv_gen_cur,
        gen_end,
        nwant,
        guard,
        outp,
    }: WriteMergedDvArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        if *dv_gen_cur == *gen_end {
            let mut g0 = 0u64;
            check_st(
                sift_r3_bld_manifest_new_gen_try(rel, nwant as i32, &mut g0, &mut eb),
                &eb,
            )?;
            *dv_gen_cur = g0;
            *gen_end = g0 + nwant;
        }
        let dv_gen = *dv_gen_cur;
        *dv_gen_cur += 1;
        let (mut bytes, mut len) = (ptr::null_mut(), 0u32);
        sift_r3_dv_image_merge(SiftR3DvImageMergeArgs {
            img,
            marks: v,
            n: nm,
            part_gen: (*d).part_gen,
            dv_gen,
            ngranules,
            granule_rows: grows,
            len: &mut len,
            out: &mut bytes,
        })?;
        let stream = CDvStream {
            dv_gen,
            bytes,
            len,
            _pad: 0,
        };
        *outp = *d;
        (*outp).dv_blk = INVALID_BLOCK_NUMBER;
        let mut descs_arr = [outp];
        check_st(
            sift_r3_dv_write_streams_try(
                rel,
                part_id,
                &stream,
                descs_arr.as_mut_ptr(),
                1,
                guard,
                &mut eb,
            ),
            &eb,
        )
    }
}
pub(super) unsafe fn compute_pend_settleable(
    rel: *mut HostRel,
    part_id: u64,
    pend_pages: *const u32,
    check_np: c_int,
    nsettle: c_int,
    settled: u32,
) -> Result<(c_int, c_int, u32), SiftError> {
    unsafe {
        let (mut nin_recs, mut npin) = (0, 0);
        (sift_r3_pend_del_settleable(
            rel,
            part_id,
            pend_pages,
            check_np,
            nsettle,
            &mut nin_recs,
            &mut npin,
        ))?;
        let pend_base = if npin > 0 {
            *pend_pages.add((npin - 1) as usize)
        } else {
            settled
        };
        Ok((nin_recs, npin, pend_base))
    }
}
pub(super) unsafe fn collect_unresolved_waiting(
    recs: *const CPendDelRec,
    n: c_int,
    done: &[bool],
    running: *const bool,
    wait: u16,
    budgeted: bool,
) -> Result<(*mut CPendDelRec, c_int), SiftError> {
    let (mut waiting, mut nwaiting) = (ptr::null_mut(), 0);
    unsafe {
        sift_rs_del_unresolved_waiting_alloc(SiftRsDelUnresolvedWaitingAllocArgs {
            recs,
            n,
            done: done.as_ptr(),
            running,
            wait,
            budget_spent: budgeted && sift_f2_pg_maint_step_budget_spent(),
            out_ptr: &mut waiting,
            out_n: &mut nwaiting,
        })
    }?;
    Ok((waiting, nwaiting))
}
pub(super) unsafe fn append_pend_release_extents(
    rel_ext: &mut *mut CExtent,
    nrel: &mut c_int,
    pend_pages: *const u32,
    npin: c_int,
    npend_pages: c_int,
    settled_pages: *const u32,
    nsettled_pages: c_int,
) {
    unsafe {
        let mut init_exts = Vec::new();
        for i in npin..npend_pages {
            init_exts.push(CExtent {
                start: *pend_pages.add(i as usize),
                nblocks: 1,
            });
        }
        for i in 0..nsettled_pages {
            init_exts.push(CExtent {
                start: *settled_pages.add(i as usize),
                nblocks: 1,
            });
        }
        if !init_exts.is_empty() {
            sift_pg_core::sys::root::extent::sift_ext_append(
                (rel_ext as *mut *mut CExtent).cast(),
                nrel,
                init_exts.as_ptr().cast(),
                init_exts.len() as i32,
            );
        }
    }
}
struct StageFoldPendArgs<'a0, 'a1, 'a2> {
    rel: *mut HostRel,
    part_id: u64,
    tv: &'a0 CPartTailViewBuf,
    ed: &'a1 mut CDelCommitEdit,
    pend_base: u32,
    keep: *const CPendDelRec,
    nsettle: c_int,
    nin_recs: c_int,
    waiting: *const CPendDelRec,
    nwaiting: c_int,
    wait: u16,
    suffix: *const CPendDelRec,
    nsuffix: c_int,
    suffix_wait: u16,
    pend_head_out: &'a2 mut u32,
}
unsafe fn stage_fold_pend(
    StageFoldPendArgs {
        rel,
        part_id,
        tv,
        ed,
        pend_base,
        keep,
        nsettle,
        nin_recs,
        waiting,
        nwaiting,
        wait,
        suffix,
        nsuffix,
        suffix_wait,
        pend_head_out,
    }: StageFoldPendArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let mut blk = INVALID_BLOCK_NUMBER;
        check_st(
            sift_r3_del_pend_settle_try(
                rel,
                part_id,
                pend_base,
                keep.add(nin_recs.max(0) as usize),
                nsettle - nin_recs,
                &mut blk,
                &mut eb,
            ),
            &eb,
        )?;
        ed.new_pend_del_blk = blk;
        *pend_head_out = blk;
        if nwaiting > 0 {
            check_st(
                sift_r3_del_pend_chain_try(
                    rel,
                    part_id,
                    blk,
                    waiting,
                    nwaiting,
                    wait,
                    SiftR3DelPendChainTryArgs::new(&mut blk, &mut eb),
                ),
                &eb,
            )?;
            ed.new_pend_del_blk = blk;
            *pend_head_out = blk;
        }
        if nsuffix > 0 {
            check_st(
                sift_r3_del_pend_chain_try(
                    rel,
                    part_id,
                    blk,
                    suffix,
                    nsuffix,
                    suffix_wait,
                    SiftR3DelPendChainTryArgs::new(&mut blk, &mut eb),
                ),
                &eb,
            )?;
            ed.new_pend_del_blk = blk;
            *pend_head_out = blk;
        }
        ed.set_pend_del = ed.new_pend_del_blk != tv.pd_head();
        if ed.set_pend_del && ed.new_pend_del_blk != INVALID_BLOCK_NUMBER {
            let mut pst = CChainStamp::default();
            sift_r3_pend_del_stamp(
                rel,
                part_id,
                ed.new_pend_del_blk,
                SIFT_PD_CHAIN_ALL,
                &mut pst,
            )?;
            ed.new_pend_del_pages = pst.pages;
            ed.new_pend_del_recs = pst.count;
        }
        Ok(())
    }
}
unsafe fn commit_edit_and_disarm(
    rel: *mut HostRel,
    entry: &CSiftPartitionEntry,
    tv: &CPartTailViewBuf,
    ed: &CDelCommitEdit,
    guard: &mut UncommittedGuard,
    pend_rb: &mut PendRollbackGuard,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    let mut committed = false;
    let cres = unsafe { sift_r3_del_commit_edit_try(rel, entry, tv, ed, &mut committed, &mut eb) };
    if committed {
        guard.disarm();
        pend_rb.active = false;
    }
    check_st(cres, &eb)?;
    guard.disarm();
    pend_rb.active = false;
    Ok(())
}
pub(super) unsafe fn append_pd_recs(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    recs: *const CPendDelRec,
    n: c_int,
    waiting: u16,
) -> Result<(), SiftError> {
    if n <= 0 {
        return Ok(());
    }
    let mut eb = SiftErrBuf::default();
    let mut pages_ign = 0;
    check_st(
        unsafe {
            sift_r3_del_pd_append_try(SiftR3DelPdAppendTryArgs {
                rel,
                part_id,
                key_lo,
                recs,
                n,
                waiting,
                out_pages: &mut pages_ign,
                err: &mut eb,
            })
        },
        &eb,
    )
}
pub(crate) struct BuildStageAndCommitArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part_id: u64,
    pub(crate) key_lo: *const u8,
    pub(crate) entry: &'a0 CSiftPartitionEntry,
    pub(crate) tv: &'a1 CPartTailViewBuf,
    pub(crate) updated: &'a2 [CPartDesc],
    pub(crate) nupdated: c_int,
    pub(crate) rel_ext: *const CExtent,
    pub(crate) nrel: c_int,
    pub(crate) fold: bool,
    pub(crate) keep: *const CPendDelRec,
    pub(crate) nsettle: c_int,
    pub(crate) nin_recs: c_int,
    pub(crate) waiting: *const CPendDelRec,
    pub(crate) nwaiting: c_int,
    pub(crate) wait: u16,
    pub(crate) suffix: *const CPendDelRec,
    pub(crate) nsuffix: c_int,
    pub(crate) tail_wait: u16,
    pub(crate) guard: &'a3 mut UncommittedGuard,
    pub(crate) pend_rb: &'a4 mut PendRollbackGuard,
}
unsafe fn build_stage_and_commit(
    BuildStageAndCommitArgs {
        rel,
        part_id,
        key_lo,
        entry,
        tv,
        updated,
        nupdated,
        rel_ext,
        nrel,
        fold,
        keep,
        nsettle,
        nin_recs,
        waiting,
        nwaiting,
        wait,
        suffix,
        nsuffix,
        tail_wait,
        guard,
        pend_rb,
    }: BuildStageAndCommitArgs<'_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let mut ed = CDelCommitEdit {
            part_id,
            key_lo,
            update_parts: updated.as_ptr(),
            nupdate: nupdated,
            release: rel_ext,
            nrelease: nrel,
            set_pend_del: false,
            new_pend_del_blk: INVALID_BLOCK_NUMBER,
            new_pend_del_pages: 0,
            new_pend_del_recs: 0,
        };
        if fold {
            stage_fold_pend(StageFoldPendArgs {
                rel,
                part_id,
                tv,
                ed: &mut ed,
                pend_base: pend_rb.pend_base,
                keep,
                nsettle,
                nin_recs,
                waiting,
                nwaiting,
                wait,
                suffix,
                nsuffix,
                suffix_wait: tail_wait,
                pend_head_out: &mut pend_rb.pend_head,
            })?;
        }
        commit_edit_and_disarm(rel, entry, tv, &ed, guard, pend_rb)
    }
}
pub(super) struct PartScanArgs<'a> {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub parts: *const CPartDesc,
    pub nparts: c_int,
    pub comb: &'a CombinedRecs,
    pub done: &'a mut [bool],
    pub remapped: &'a HashSet<u64>,
    pub rm_ptr: *const CSiftCdRemapMap,
    pub budgeted: bool,
    pub remaining: c_int,
}
pub(super) unsafe fn try_prepare_dv_delta(
    d: *const CPartDesc,
    hit: &PartLocateHit,
    dst_cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut CDvAppend, SiftError> {
    unsafe {
        if hit.nm <= 0 || hit.unaborted || !dvd_part_takes(d) {
            return Ok(ptr::null_mut());
        }
        let mut app = ptr::null_mut();
        (sift_r3_dv_prepare_delta(d, hit.dead_rows.cast(), hit.mk, hit.nm, dst_cx, &mut app))?;
        Ok(app)
    }
}
unsafe fn scan_parts_until_budget<F>(
    args: &mut PartScanArgs<'_>,
    cx_name: *const core::ffi::c_char,
    mut on_hit: F,
) -> Result<(), SiftError>
where
    F: FnMut(usize, *const CPartDesc, PartLocateHit, &CxScopeGuard) -> Result<c_int, SiftError>,
{
    unsafe {
        let pcx = CxScopeGuard::create_inactive(cx_name)?;
        for p in 0..args.nparts.max(0) as usize {
            if args.remaining <= 0 || (args.budgeted && sift_f2_pg_maint_step_budget_spent()) {
                break;
            }
            let d = args.parts.add(p);
            let Some(hit) = locate_part_if_candidate(LocatePartIfCandidateArgs {
                rel: args.rel,
                d,
                part_id: args.part_id,
                recs: args.comb.recs,
                n: args.comb.n,
                done: args.done,
                remapped: args.remapped,
                rm_ptr: args.rm_ptr,
                part_cx: pcx.cx,
            })?
            else {
                continue;
            };
            let dec = on_hit(p, d, hit, &pcx)?;
            args.remaining -= dec;
        }
        Ok(())
    }
}
pub(crate) struct DelBulkRangeOrchArgs {
    pub(crate) rel: *mut HostRel,
    pub(crate) part_id: u64,
    pub(crate) key_lo: *const u8,
    pub(crate) key_hi: *const u8,
    pub(crate) recs_in: *const CPendDelRec,
    pub(crate) n_in: c_int,
    pub(crate) fold: bool,
    pub(crate) spec: *const sift_pg_base::abi::CSiftPartSpec,
}
pub(crate) unsafe fn del_bulk_range_orch(
    DelBulkRangeOrchArgs {
        rel,
        part_id,
        key_lo,
        key_hi,
        recs_in,
        n_in,
        fold,
        spec,
    }: DelBulkRangeOrchArgs,
) -> Result<c_int, SiftError> {
    unsafe {
        let nested = sift_r3_del_part_lock_held(rel, part_id);
        let max_retries =
            sift_host_limit_get(c"del_lockfree_retries".as_ptr(), SIFT_DEL_LOCKFREE_RETRIES) as i32;
        if n_in == 0 {
            let mut entry: CSiftPartitionEntry = FromZeros::new_zeroed();
            let mut tv = CPartTailViewBuf([0; 264]);
            if del_entry_tail(rel, part_id, key_lo, &mut entry, &mut tv)?
                && tv.pd_head() == INVALID_BLOCK_NUMBER
            {
                return Ok(0);
            }
        }
        let mut eb = SiftErrBuf::default();
        let old = sift_r3_mcxt_current();
        let mut mem = ptr::null_mut();
        let mut root_cx = ptr::null_mut();
        check_st(
            sift_r3_del_mem_begin_try(c"f2_bulkdelete".as_ptr(), &mut mem, &mut root_cx, &mut eb),
            &eb,
        )?;
        sift_r3_mcxt_switch(root_cx);
        let _mem_guard = MemGuard { old, mem };
        let mut resolved = 0;
        if !nested && (n_in > 0 || fold) && !spec.is_null() {
            let mut fell_back_l0 = false;
            for attempt in 0..max_retries {
                if attempt > 0 {
                    check_st(sift_f2_pg_check_interrupts_try(&mut eb), &eb)?;
                    if n_in == 0
                        && sift_r3_del_maint_step_active()
                        && sift_f2_pg_maint_step_budget_spent()
                    {
                        return Ok(0);
                    }
                }
                let mut probe: CSiftPartitionEntry = FromZeros::new_zeroed();
                let mut tv = CPartTailViewBuf([0; 264]);
                if !key_hi.is_null() && !route_check(rel, part_id, key_lo, key_hi, &mut probe)? {
                    return Ok(-1);
                }
                if !del_entry_tail(rel, part_id, key_lo, &mut probe, &mut tv)? {
                    return Ok(if !key_hi.is_null() { -1 } else { 0 });
                }
                if tv.l0_head() != INVALID_BLOCK_NUMBER {
                    fell_back_l0 = true;
                    break;
                }
                if n_in == 0 && tv.pd_head() == INVALID_BLOCK_NUMBER {
                    return Ok(0);
                }
                let mut range_changed = false;
                let ok = {
                    let _acx = CxScopeGuard::enter(c"sift del bulk attempt".as_ptr())?;
                    crate::storage::l0::del::bulk_orch::lf::lf_attempt(
                        crate::storage::l0::del::bulk_orch::lf::LfAttemptArgs {
                            rel,
                            part_id,
                            key_lo,
                            key_hi,
                            recs_in,
                            n_in,
                            fold,
                            mem,
                            resolved_out: &mut resolved,
                            range_changed: &mut range_changed,
                        },
                    )?
                };
                if range_changed {
                    return Ok(-1);
                }
                if ok {
                    return Ok(resolved);
                }
            }
            if !fell_back_l0 && n_in == 0 && sift_r3_del_maint_step_active() {
                return Ok(0);
            }
        }
        for tries in 0..=max_retries {
            let mut flush = INVALID_BLOCK_NUMBER;
            let allow_flush = !nested && key_hi.is_null() && tries < max_retries;
            resolved = {
                let _lcx = CxScopeGuard::enter(c"sift del bulk locked".as_ptr())?;
                crate::storage::l0::del::bulk_orch::locked::del_bulk_locked(
                    crate::storage::l0::del::bulk_orch::locked::DelBulkLockedArgs {
                        rel,
                        part_id,
                        key_lo,
                        key_hi,
                        recs_in,
                        n_in,
                        fold,
                        spec,
                        mem,
                        flush_out: allow_flush.then_some(&mut flush),
                    },
                )?
            };
            if resolved < 0
                || flush == INVALID_BLOCK_NUMBER
                || (n_in == 0 && sift_f2_pg_maint_step_budget_spent())
            {
                break;
            }
            let mut flushed_ign = false;
            sift_r3_l0_slab_flush_at(rel, part_id, key_lo, spec, flush, &mut flushed_ign)?;
        }
        Ok(resolved)
    }
}
