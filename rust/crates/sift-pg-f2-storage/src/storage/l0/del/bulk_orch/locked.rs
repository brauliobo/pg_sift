use crate::f2::storage::l0::del::bulk::sift_rs_del_apply_dv_delta;
use crate::f2::storage::l0::del::route_slab::{
    SiftR3DelSlabFlushArgs, sift_pend_del_wait_reason, sift_r3_del_slab_flush,
};
use crate::f2::storage::l0::delvec::sift_r3_dv_extents_push;
use crate::f2::storage::l0::ops::sift_r3_l0_manifest_lock_part_try;
use crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_reset;
use crate::f2::storage::root::pg_prims::mf_read_parts;
use crate::storage::l0::del::bulk_orch::api::*;
use crate::storage::l0::del::bulk_orch::*;
use sift_pg_base::zero::FromZeros;
pub(super) struct DelBulkLockedArgs<'a0> {
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) part_id: u64,
    pub(super) key_lo: *const u8,
    pub(super) key_hi: *const u8,
    pub(super) recs_in: *const CPendDelRec,
    pub(super) n_in: c_int,
    pub(super) fold: bool,
    pub(super) spec: *const sift_pg_base::abi::CSiftPartSpec,
    pub(super) mem: *mut c_void,
    pub(super) flush_out: Option<&'a0 mut u32>,
}
pub(super) unsafe fn del_bulk_locked(
    DelBulkLockedArgs {
        rel,
        mut part_id,
        mut key_lo,
        key_hi,
        recs_in,
        n_in,
        mut fold,
        spec,
        mem,
        flush_out,
    }: DelBulkLockedArgs<'_>,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let mut guard = UncommittedGuard::new(rel)?;
        let mut entry: CSiftPartitionEntry = FromZeros::new_zeroed();
        if !key_hi.is_null() {
            let mut ok = false;
            sift_r3_del_l0_lock_range_try(rel, part_id, key_lo, key_hi, &mut entry, &mut ok)?;
            if !ok {
                guard.disarm();
                return Ok(-1);
            }
        } else {
            check_st(
                sift_r3_l0_manifest_lock_part_try(
                    rel,
                    &mut part_id,
                    &mut key_lo,
                    (&raw mut entry).cast(),
                    &mut eb,
                ),
                &eb,
            )?;
        }
        let _lock = PartLockRelease {
            rel,
            part_id,
            active: true,
            is_pair: false,
        };
        let mut pend_rb = PendRollbackGuard {
            rel,
            part_id,
            key_lo,
            pend_head: INVALID_BLOCK_NUMBER,
            pend_base: INVALID_BLOCK_NUMBER,
            settled: INVALID_BLOCK_NUMBER,
            settled_pages: ptr::null(),
            nsettled_pages: 0,
            active: true,
        };
        let mut tv = CPartTailViewBuf([0; 264]);
        check_st(
            sift_r3_del_part_tail_read_try(
                rel,
                (&raw const entry).cast::<CPartitionEntryBuf>(),
                &mut tv,
                &mut eb,
            ),
            &eb,
        )?;
        if fold && tv.pd_head() != INVALID_BLOCK_NUMBER {
            let mut ready = false;
            sift_r3_pend_del_chain_ready_at(
                rel,
                (&raw const entry).cast(),
                ptr::null(),
                ptr::null(),
                0,
                0,
                SiftR3PendDelChainReadyAtArgs {
                    may_flush_slab: flush_out.is_some(),
                    urgent: false,
                    blocked_slab: ptr::null_mut(),
                    out: &mut ready,
                },
            )?;
            fold = ready;
        }
        if n_in == 0 && (!fold || tv.pd_head() == INVALID_BLOCK_NUMBER) {
            guard.disarm();
            pend_rb.active = false;
            return Ok(0);
        }
        let (mut pend, mut npend, mut pend_pages) = (ptr::null_mut(), 0, ptr::null_mut());
        let (mut npend_pages, mut settled_pages, mut nsettled_pages) = (0, ptr::null_mut(), 0);
        let mut settled = INVALID_BLOCK_NUMBER;
        if fold && tv.pd_head() != INVALID_BLOCK_NUMBER {
            check_st(
                sift_r3_pend_del_read_chain(
                    rel,
                    part_id,
                    tv.pd_head(),
                    &mut settled,
                    &mut npend,
                    &mut pend_pages,
                    SiftR3PendDelReadChainArgs {
                        npages_out: &mut npend_pages,
                        snap: ptr::null_mut(),
                        do_trim: true,
                        released: &mut settled_pages,
                        nreleased: &mut nsettled_pages,
                        out: &mut pend,
                        err: &mut eb,
                    },
                ),
                &eb,
            )?;
        }
        pend_rb.settled = settled;
        pend_rb.settled_pages = settled_pages;
        pend_rb.nsettled_pages = nsettled_pages;
        let comb = combine_recs(pend, npend, recs_in, n_in)?;
        let nsettle = if fold { comb.nkeep } else { 0 };
        let check_np = if fold && nsettled_pages == 0 {
            npend_pages
        } else {
            0
        };
        let (nin_recs, npin, pend_base) =
            compute_pend_settleable(rel, part_id, pend_pages, check_np, nsettle, settled)?;
        pend_rb.pend_base = pend_base;
        let mut done = vec![false; comb.n.max(1) as usize];
        let (mut resolved, mut slab_busy) = (0, false);
        if tv.l0_head() != INVALID_BLOCK_NUMBER {
            let mut absorbed = 0;
            sift_r3_del_slab_flush(SiftR3DelSlabFlushArgs {
                rel,
                part_id,
                key_lo,
                spec,
                tail: tv.l0_head(),
                recs: comb.recs,
                n: comb.n,
                done: done.as_mut_ptr(),
                out: &mut absorbed,
            })?;
            slab_busy = absorbed == SIFT_DEL_SLAB_BUSY;
            if slab_busy {
                if let Some(fl) = flush_out {
                    check_st(
                        sift_r3_del_pend_release_trimmed_try(SiftR3DelPendReleaseTrimmedTryArgs {
                            rel,
                            part_id,
                            key_lo,
                            settled: pend_rb.settled,
                            pages: settled_pages,
                            n: nsettled_pages,
                            quiet: false,
                            err: &mut eb,
                        }),
                        &eb,
                    )?;
                    *fl = tv.l0_head();
                    guard.disarm();
                    pend_rb.active = false;
                    return Ok(resolved);
                }
            }
            if absorbed >= 0 {
                resolved += absorbed;
                check_st(
                    sift_r3_del_manifest_find_key_try(
                        rel,
                        key_lo,
                        (&raw mut entry).cast::<CPartitionEntryBuf>(),
                        &mut eb,
                    ),
                    &eb,
                )?;
                check_st(
                    sift_r3_del_part_tail_read_try(
                        rel,
                        (&raw const entry).cast::<CPartitionEntryBuf>(),
                        &mut tv,
                        &mut eb,
                    ),
                    &eb,
                )?;
            }
        }
        let mut rm_ptr = ptr::null_mut();
        check_st(
            sift_r3_del_cdi_remap_load_try(rel, &entry, &tv, 0, &mut rm_ptr, &mut eb),
            &eb,
        )?;
        let rm_guard = RemapGuard(rm_ptr);
        let (parts, nparts) = mf_read_parts(rel, &entry)?;
        let mut updated: Vec<CPartDesc> = vec![FromZeros::new_zeroed(); nparts.max(1) as usize];
        let (mut nupdated, mut rel_ext, mut nrel) = (0, ptr::null_mut(), 0);
        append_pend_release_extents(
            &mut rel_ext,
            &mut nrel,
            pend_pages,
            npin,
            npend_pages,
            settled_pages,
            nsettled_pages,
        );
        let remapped = build_remapped_set(rm_ptr);
        let budgeted = n_in == 0 && sift_r3_del_maint_step_active();
        let remaining = (0..comb.n.max(0) as usize).filter(|&i| !done[i]).count() as i32;
        let (mut dv_gen_cur, mut gen_end) = (0u64, 0u64);
        let mut scan = PartScanArgs {
            rel,
            part_id,
            parts,
            nparts,
            comb: &comb,
            done: &mut done,
            remapped: &remapped,
            rm_ptr,
            budgeted,
            remaining,
        };
        scan_parts_until_budget(
            &mut scan,
            c"sift del bulk part".as_ptr(),
            |p, d, hit, pcx| {
                let mut push_ext = false;
                let app = try_prepare_dv_delta(d, &hit, pcx.cx)?;
                if !app.is_null() {
                    sift_rs_del_apply_dv_delta(rel, d, app, updated.as_mut_ptr(), &mut nupdated)?;
                } else if hit.nm > 0 {
                    {
                        let __a = WriteMergedDvArgs::new(
                            hit.ngranules,
                            hit.grows,
                            &mut dv_gen_cur,
                            &mut gen_end,
                            (nparts as usize - p) as u64,
                            guard.ptr,
                            updated.as_mut_ptr().add(nupdated as usize),
                        );
                        write_merged_dv(rel, part_id as u32, d, hit.dead_rows, hit.mk, hit.nm, __a)
                    }?;
                    nupdated += 1;
                    push_ext = true;
                }
                if hit.nm > 0 {
                    check_st(
                        sift_r3_del_derived_req_try(rel, pd_level(d) > 0, hit.nm, &mut eb),
                        &eb,
                    )?;
                }
                resolved += hit.nm;
                sift_r3_mcxt_switch(pcx.old);
                if push_ext {
                    sift_r3_dv_extents_push(rel, d, &mut rel_ext, &mut nrel)?;
                }
                sift_r3_del_mem_used(mem);
                sift_r3_rb_ctx_reset(pcx.cx);
                Ok(hit.nm)
            },
        )?;
        drop(rm_guard);
        let wait = sift_pend_del_wait_reason(rel, slab_busy);
        check_st(sift_r3_del_gate_try(0, &mut eb), &eb)?;
        let (waiting, nwaiting) =
            collect_unresolved_waiting(comb.recs, comb.n, &done, comb.running, wait, budgeted)?;
        build_stage_and_commit(
            crate::storage::l0::del::bulk_orch::BuildStageAndCommitArgs {
                rel,
                part_id,
                key_lo,
                entry: &entry,
                tv: &tv,
                updated: &updated,
                nupdated,
                rel_ext,
                nrel,
                fold,
                keep: comb.keep,
                nsettle,
                nin_recs,
                waiting,
                nwaiting,
                wait,
                suffix: ptr::null(),
                nsuffix: 0,
                tail_wait: 0,
                guard: &mut guard,
                pend_rb: &mut pend_rb,
            },
        )?;
        append_pd_recs(
            rel,
            part_id,
            key_lo,
            comb.keep.add(nsettle as usize),
            comb.nkeep - nsettle,
            0,
        )?;
        if !fold {
            append_pd_recs(rel, part_id, key_lo, waiting, nwaiting, wait)?;
        }
        sift_r3_del_mem_used(mem);
        sift_pg_base::guard::free_opt(parts);
        Ok(resolved)
    }
}
