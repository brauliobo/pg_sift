//! Pure-Rust bulk-delete orchestration replacing `src/host_pg/f2_del_pg_bulk_ext.c`.
//! Uses RAII `Drop` guards for `VacReadGuard`, uncommitted extent guards,
//! partition locks, temporary `MemoryContext`s, and `SiftMemTracker` lifecycles.

pub(super) mod api;
mod lf;
mod locked;

use std::collections::HashSet;

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;

use crate::c_host::{sift_host_free, sift_host_limit_get};
use crate::f2d_storage_ffi::abi::{CExtent, CPartDesc};
use crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry;
use crate::f2d_storage_ffi::pg_prims::{
    sift_f2_pg_check_interrupts_try, sift_f2_pg_maint_step_budget_spent,
};
use crate::r3_f2_fm_ffi::col_delta_idx::CSiftCdRemapMap;
use crate::r3_f2_gp_ffi::build_ffi::build::sift_r3_bld_manifest_new_gen_try;
use crate::r3_f2_gp_ffi::del_ops_ffi::bulk_helpers::{
    sift_rs_del_combine_recs, sift_rs_del_locate_part, sift_rs_del_part_may_hold,
    sift_rs_del_unresolved_waiting_alloc,
};
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::{
    CPendDelSnap, sift_r3_pend_del_read_chain, sift_r3_pend_del_settleable, sift_r3_pend_del_stamp,
    sift_r3_pend_del_trim_settled,
};
use crate::r3_f2_gp_ffi::del_ops_ffi::route_slab::sift_r3_pend_del_chain_ready_at;
use crate::r3_f2_gp_ffi::del_ops_ffi::{
    CPartTailViewBuf, CPartitionEntryBuf, CPendDelRec, sift_r3_del_manifest_find_entry_try,
    sift_r3_del_manifest_find_key_try, sift_r3_del_part_lock_held, sift_r3_del_part_tail_read_try,
    sift_r3_del_pd_append_try,
};
use crate::r3_f2_gp_ffi::delvec_ffi::{
    CChainStamp, CDvAppend, CDvImage, CDvMark, CDvStream, sift_r3_dv_image_merge,
    sift_r3_dv_prepare_delta, sift_r3_dv_stamp, sift_r3_dv_write_streams_try,
};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::l0_ffi::sift_r3_l0_manifest_route_check_try;
use crate::r3_f2_gp_ffi::l0_ffi::slab_flush::sift_r3_l0_slab_flush_at;

use api::*;

const SIFT_DEL_LOCKFREE_RETRIES: i64 = 4;
use crate::f2::storage::abi::consts::SIFT_DEL_SLAB_BUSY;
use crate::f2::storage::abi::consts::SIFT_PD_CHAIN_ALL;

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
    let mut eb = SiftErrBuf::zeroed();
    let mut out = CombinedRecs {
        recs: ptr::null_mut(),
        keep: ptr::null_mut(),
        nkeep: 0,
        running: ptr::null_mut(),
        n: 0,
    };
    check_st(
        unsafe {
            sift_rs_del_combine_recs(
                pend,
                npend,
                recs_in,
                n_in,
                &mut out.recs,
                &mut out.keep,
                &mut out.nkeep,
                &mut out.running,
                &mut out.n,
                &mut eb,
            )
        },
        &eb,
    )?;
    Ok(out)
}

pub(super) unsafe fn build_remapped_set(rm: *const CSiftCdRemapMap) -> HashSet<u64> {
    let mut set = HashSet::new();
    if !rm.is_null() {
        let r = unsafe { &*rm };
        for i in 0..r.n.max(0) as usize {
            set.insert(unsafe { (*r.slot.add(i)).part_gen });
        }
    }
    set
}

pub(super) unsafe fn route_check(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    out_entry: &mut CSiftPartitionEntry,
) -> Result<bool, SiftError> {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    check_st(
        unsafe {
            sift_r3_l0_manifest_route_check_try(
                rel,
                part_id,
                key_lo,
                key_hi,
                (out_entry as *mut CSiftPartitionEntry).cast(),
                &mut ok,
                &mut eb,
            )
        },
        &eb,
    )?;
    Ok(ok)
}

pub(super) unsafe fn del_entry_tail(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    e: &mut CSiftPartitionEntry,
    tv: &mut CPartTailViewBuf,
) -> Result<bool, SiftError> {
    let mut found = false;
    let mut eb = SiftErrBuf::zeroed();
    check_st(
        unsafe {
            sift_r3_del_manifest_find_entry_try(
                rel,
                part_id,
                key_lo,
                (e as *mut CSiftPartitionEntry).cast::<CPartitionEntryBuf>(),
                &mut found,
                &mut eb,
            )
        },
        &eb,
    )?;
    if !found {
        return Ok(false);
    }
    check_st(
        unsafe {
            sift_r3_del_part_tail_read_try(
                rel,
                (e as *const CSiftPartitionEntry).cast::<CPartitionEntryBuf>(),
                tv,
                &mut eb,
            )
        },
        &eb,
    )?;
    Ok(true)
}

pub(super) struct PartLocateHit {
    pub nm: c_int,
    pub mk: *mut CDvMark,
    pub dead_rows: *const CDvImage,
    pub ngranules: u32,
    pub grows: *mut u16,
    pub unaborted: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn locate_part_if_candidate(
    rel: *mut c_void,
    d: *const CPartDesc,
    part_id: u64,
    recs: *const CPendDelRec,
    n: c_int,
    done: &mut [bool],
    remapped: &HashSet<u64>,
    rm_ptr: *const CSiftCdRemapMap,
    part_cx: *mut c_void,
) -> Result<Option<PartLocateHit>, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    check_st(unsafe { sift_f2_pg_check_interrupts_try(&mut eb) }, &eb)?;
    if !remapped.contains(&unsafe { (*d).part_gen }) {
        let mut may = true;
        check_st(
            unsafe {
                sift_rs_del_part_may_hold(
                    recs,
                    n,
                    done.as_ptr(),
                    pd_full(d).tid_min,
                    pd_full(d).tid_max,
                    &mut may,
                    &mut eb,
                )
            },
            &eb,
        )?;
        if !may {
            return Ok(None);
        }
    }
    unsafe { sift_r3_mcxt_switch(part_cx) };
    let mut hit = PartLocateHit {
        nm: 0,
        mk: ptr::null_mut(),
        dead_rows: ptr::null(),
        ngranules: 0,
        grows: ptr::null_mut(),
        unaborted: false,
    };
    check_st(
        unsafe {
            sift_rs_del_locate_part(
                rel,
                d,
                part_id,
                recs,
                n,
                done.as_mut_ptr(),
                &mut hit.mk,
                (&raw mut hit.dead_rows).cast(),
                rm_ptr.cast(),
                &mut hit.ngranules,
                &mut hit.grows,
                &mut hit.unaborted,
                &mut hit.nm,
                &mut eb,
            )
        },
        &eb,
    )?;
    Ok(Some(hit))
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn write_merged_dv(
    rel: *mut c_void,
    part_id: u32,
    d: *const CPartDesc,
    img: *const CDvImage,
    v: *const CDvMark,
    nm: c_int,
    ngranules: u32,
    grows: *const u16,
    dv_gen_cur: &mut u64,
    gen_end: &mut u64,
    nwant: u64,
    guard: *mut c_void,
    outp: *mut CPartDesc,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    if *dv_gen_cur == *gen_end {
        let mut g0 = 0u64;
        check_st(
            unsafe { sift_r3_bld_manifest_new_gen_try(rel, nwant as c_int, &mut g0, &mut eb) },
            &eb,
        )?;
        *dv_gen_cur = g0;
        *gen_end = g0 + nwant;
    }
    let dv_gen = *dv_gen_cur;
    *dv_gen_cur += 1;
    let mut bytes = ptr::null_mut();
    let mut len = 0u32;
    check_st(
        unsafe {
            sift_r3_dv_image_merge(
                img,
                v,
                nm,
                (*d).part_gen,
                dv_gen,
                ngranules,
                grows,
                &mut len,
                &mut bytes,
                &mut eb,
            )
        },
        &eb,
    )?;
    let stream = CDvStream {
        dv_gen,
        bytes,
        len,
        _pad: 0,
    };
    unsafe {
        *outp = *d;
        (*outp).dv_blk = INVALID_BLOCK_NUMBER;
    }
    let mut descs_arr = [outp];
    check_st(
        unsafe {
            sift_r3_dv_write_streams_try(
                rel,
                part_id,
                &stream,
                descs_arr.as_mut_ptr(),
                1,
                guard,
                &mut eb,
            )
        },
        &eb,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn compute_pend_settleable(
    rel: *mut c_void,
    part_id: u64,
    pend_pages: *const u32,
    check_np: c_int,
    nsettle: c_int,
    settled: u32,
) -> Result<(c_int, c_int, u32), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut nin_recs = 0;
    let mut npin = 0;
    check_st(
        unsafe {
            sift_r3_pend_del_settleable(
                rel,
                part_id,
                pend_pages,
                check_np,
                nsettle,
                &mut nin_recs,
                &mut npin,
                &mut eb,
            )
        },
        &eb,
    )?;
    let pend_base = if npin > 0 {
        unsafe { *pend_pages.add((npin - 1) as usize) }
    } else {
        settled
    };
    Ok((nin_recs, npin, pend_base))
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn collect_unresolved_waiting(
    recs: *const CPendDelRec,
    n: c_int,
    done: &[bool],
    running: *const bool,
    wait: u16,
    budgeted: bool,
) -> Result<(*mut CPendDelRec, c_int), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut waiting = ptr::null_mut();
    let mut nwaiting = 0;
    check_st(
        unsafe {
            sift_rs_del_unresolved_waiting_alloc(
                recs,
                n,
                done.as_ptr(),
                running,
                wait,
                budgeted && sift_f2_pg_maint_step_budget_spent(),
                &mut waiting,
                &mut nwaiting,
                &mut eb,
            )
        },
        &eb,
    )?;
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
    let mut init_exts = Vec::new();
    for i in npin..npend_pages {
        init_exts.push(CExtent {
            start: unsafe { *pend_pages.add(i as usize) },
            nblocks: 1,
        });
    }
    for i in 0..nsettled_pages {
        init_exts.push(CExtent {
            start: unsafe { *settled_pages.add(i as usize) },
            nblocks: 1,
        });
    }
    if !init_exts.is_empty() {
        unsafe {
            crate::flip7_core_root::extent::sift_ext_append(
                (rel_ext as *mut *mut CExtent).cast(),
                nrel,
                init_exts.as_ptr().cast(),
                init_exts.len() as c_int,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn stage_fold_pend(
    rel: *mut c_void,
    part_id: u64,
    tv: &CPartTailViewBuf,
    ed: &mut CDelCommitEdit,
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
    pend_head_out: &mut u32,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut blk = INVALID_BLOCK_NUMBER;
    check_st(
        unsafe {
            sift_r3_del_pend_settle_try(
                rel,
                part_id,
                pend_base,
                keep.add(nin_recs.max(0) as usize),
                nsettle - nin_recs,
                &mut blk,
                &mut eb,
            )
        },
        &eb,
    )?;
    ed.new_pend_del_blk = blk;
    *pend_head_out = blk;
    if nwaiting > 0 {
        check_st(
            unsafe {
                sift_r3_del_pend_chain_try(
                    rel, part_id, blk, waiting, nwaiting, wait, &mut blk, &mut eb,
                )
            },
            &eb,
        )?;
        ed.new_pend_del_blk = blk;
        *pend_head_out = blk;
    }
    if nsuffix > 0 {
        check_st(
            unsafe {
                sift_r3_del_pend_chain_try(
                    rel,
                    part_id,
                    blk,
                    suffix,
                    nsuffix,
                    suffix_wait,
                    &mut blk,
                    &mut eb,
                )
            },
            &eb,
        )?;
        ed.new_pend_del_blk = blk;
        *pend_head_out = blk;
    }
    ed.set_pend_del = ed.new_pend_del_blk != tv.pd_head();
    if ed.set_pend_del && ed.new_pend_del_blk != INVALID_BLOCK_NUMBER {
        let mut pst: CChainStamp = unsafe { zeroed() };
        check_st(
            unsafe {
                sift_r3_pend_del_stamp(
                    rel,
                    part_id,
                    ed.new_pend_del_blk,
                    SIFT_PD_CHAIN_ALL,
                    &mut pst,
                    &mut eb,
                )
            },
            &eb,
        )?;
        ed.new_pend_del_pages = pst.pages;
        ed.new_pend_del_recs = pst.count;
    }
    Ok(())
}

unsafe fn commit_edit_and_disarm(
    rel: *mut c_void,
    entry: &CSiftPartitionEntry,
    tv: &CPartTailViewBuf,
    ed: &CDelCommitEdit,
    guard: &mut UncommittedGuard,
    pend_rb: &mut PendRollbackGuard,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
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
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    recs: *const CPendDelRec,
    n: c_int,
    waiting: u16,
) -> Result<(), SiftError> {
    if n <= 0 {
        return Ok(());
    }
    let mut eb = SiftErrBuf::zeroed();
    let mut pages_ign = 0;
    check_st(
        unsafe {
            sift_r3_del_pd_append_try(
                rel,
                part_id,
                key_lo,
                recs,
                n,
                waiting,
                &mut pages_ign,
                &mut eb,
            )
        },
        &eb,
    )
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_stage_and_commit(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    entry: &CSiftPartitionEntry,
    tv: &CPartTailViewBuf,
    updated: &[CPartDesc],
    nupdated: c_int,
    rel_ext: *const CExtent,
    nrel: c_int,
    fold: bool,
    keep: *const CPendDelRec,
    nsettle: c_int,
    nin_recs: c_int,
    waiting: *const CPendDelRec,
    nwaiting: c_int,
    wait: u16,
    suffix: *const CPendDelRec,
    nsuffix: c_int,
    tail_wait: u16,
    guard: &mut UncommittedGuard,
    pend_rb: &mut PendRollbackGuard,
) -> Result<(), SiftError> {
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
        unsafe {
            stage_fold_pend(
                rel,
                part_id,
                tv,
                &mut ed,
                pend_rb.pend_base,
                keep,
                nsettle,
                nin_recs,
                waiting,
                nwaiting,
                wait,
                suffix,
                nsuffix,
                tail_wait,
                &mut pend_rb.pend_head,
            )?;
        }
    }
    unsafe { commit_edit_and_disarm(rel, entry, tv, &ed, guard, pend_rb) }
}

pub(super) struct PartScanArgs<'a> {
    pub rel: *mut c_void,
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
    dst_cx: *mut c_void,
) -> Result<*mut CDvAppend, SiftError> {
    if hit.nm <= 0 || hit.unaborted || !unsafe { dvd_part_takes(d) } {
        return Ok(ptr::null_mut());
    }
    let mut app = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    check_st(
        unsafe {
            sift_r3_dv_prepare_delta(
                d,
                hit.dead_rows.cast(),
                hit.mk,
                hit.nm,
                dst_cx,
                &mut app,
                &mut eb,
            )
        },
        &eb,
    )?;
    Ok(app)
}

unsafe fn scan_parts_until_budget<F>(
    args: &mut PartScanArgs<'_>,
    cx_name: *const core::ffi::c_char,
    mut on_hit: F,
) -> Result<(), SiftError>
where
    F: FnMut(usize, *const CPartDesc, PartLocateHit, &CxScopeGuard) -> Result<c_int, SiftError>,
{
    let pcx = unsafe { CxScopeGuard::create_inactive(cx_name)? };
    for p in 0..args.nparts.max(0) as usize {
        if args.remaining <= 0 || (args.budgeted && unsafe { sift_f2_pg_maint_step_budget_spent() })
        {
            break;
        }
        let d = unsafe { args.parts.add(p) };
        let Some(hit) = (unsafe {
            locate_part_if_candidate(
                args.rel,
                d,
                args.part_id,
                args.comb.recs,
                args.comb.n,
                args.done,
                args.remapped,
                args.rm_ptr,
                pcx.cx,
            )?
        }) else {
            continue;
        };
        let dec = on_hit(p, d, hit, &pcx)?;
        args.remaining -= dec;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn del_bulk_range_orch(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    recs_in: *const CPendDelRec,
    n_in: c_int,
    fold: bool,
    spec: *const c_void,
) -> Result<c_int, SiftError> {
    let nested = unsafe { sift_r3_del_part_lock_held(rel, part_id) };
    let max_retries = unsafe {
        sift_host_limit_get(c"del_lockfree_retries".as_ptr(), SIFT_DEL_LOCKFREE_RETRIES) as c_int
    };
    if n_in == 0 {
        let mut entry: CSiftPartitionEntry = unsafe { zeroed() };
        let mut tv = CPartTailViewBuf([0; 264]);
        if unsafe { del_entry_tail(rel, part_id, key_lo, &mut entry, &mut tv)? }
            && tv.pd_head() == INVALID_BLOCK_NUMBER
        {
            return Ok(0);
        }
    }

    let mut eb = SiftErrBuf::zeroed();
    let old = unsafe { sift_r3_mcxt_current() };
    let mut mem = ptr::null_mut();
    let mut root_cx = ptr::null_mut();
    check_st(
        unsafe {
            sift_r3_del_mem_begin_try(c"f2_bulkdelete".as_ptr(), &mut mem, &mut root_cx, &mut eb)
        },
        &eb,
    )?;
    unsafe { sift_r3_mcxt_switch(root_cx) };
    let _mem_guard = MemGuard { old, mem };

    let mut resolved = 0;
    if !nested && (n_in > 0 || fold) && !spec.is_null() {
        let mut fell_back_l0 = false;
        for attempt in 0..max_retries {
            if attempt > 0 {
                check_st(unsafe { sift_f2_pg_check_interrupts_try(&mut eb) }, &eb)?;
                if n_in == 0
                    && unsafe { sift_r3_del_maint_step_active() }
                    && unsafe { sift_f2_pg_maint_step_budget_spent() }
                {
                    return Ok(0);
                }
            }
            let mut probe: CSiftPartitionEntry = unsafe { zeroed() };
            let mut tv = CPartTailViewBuf([0; 264]);
            if !key_hi.is_null()
                && !unsafe { route_check(rel, part_id, key_lo, key_hi, &mut probe)? }
            {
                return Ok(-1);
            }
            if !unsafe { del_entry_tail(rel, part_id, key_lo, &mut probe, &mut tv)? } {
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
                let _acx = unsafe { CxScopeGuard::enter(c"sift del bulk attempt".as_ptr())? };
                unsafe {
                    lf::lf_attempt(
                        rel,
                        part_id,
                        key_lo,
                        key_hi,
                        recs_in,
                        n_in,
                        fold,
                        mem,
                        &mut resolved,
                        &mut range_changed,
                    )?
                }
            };
            if range_changed {
                return Ok(-1);
            }
            if ok {
                return Ok(resolved);
            }
        }
        if !fell_back_l0 && n_in == 0 && unsafe { sift_r3_del_maint_step_active() } {
            return Ok(0);
        }
    }

    for tries in 0..=max_retries {
        let mut flush = INVALID_BLOCK_NUMBER;
        let allow_flush = !nested && key_hi.is_null() && tries < max_retries;
        resolved = {
            let _lcx = unsafe { CxScopeGuard::enter(c"sift del bulk locked".as_ptr())? };
            unsafe {
                locked::del_bulk_locked(
                    rel,
                    part_id,
                    key_lo,
                    key_hi,
                    recs_in,
                    n_in,
                    fold,
                    spec,
                    mem,
                    allow_flush.then_some(&mut flush),
                )?
            }
        };
        if resolved < 0
            || flush == INVALID_BLOCK_NUMBER
            || (n_in == 0 && unsafe { sift_f2_pg_maint_step_budget_spent() })
        {
            break;
        }
        let mut flushed_ign = false;
        check_st(
            unsafe {
                sift_r3_l0_slab_flush_at(
                    rel,
                    part_id,
                    key_lo,
                    spec,
                    flush,
                    &mut flushed_ign,
                    &mut eb,
                )
            },
            &eb,
        )?;
    }

    Ok(resolved)
}
