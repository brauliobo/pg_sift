use crate::f2::storage::l0::del::bulk::{
    SiftRsDelLfRacedArgs, sift_rs_del_apply_dv_delta, sift_rs_del_lf_raced,
};
use crate::f2::storage::l0::del::pend::{
    SiftR3PendDelTailSuffixArgs, sift_r3_pend_del_tail_suffix,
};
use crate::f2::storage::l0::del::route_slab::sift_pend_del_wait_reason;
use crate::f2::storage::l0::delvec::{CDvAppend, sift_r3_dv_extents_push, sift_r3_dv_image_header};
use crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_reset;
use crate::f2::storage::root::pg_prims::{VacReadGuard, mf_read_parts};
use crate::storage::l0::del::bulk_orch::api::*;
use crate::storage::l0::del::bulk_orch::*;
use sift_pg_base::zero::FromZeros;
struct LfWork {
    out: CPartDesc,
    append: *mut CDvAppend,
    orig_stream_len: u32,
    marks: c_int,
}
pub(super) struct LfAttemptArgs<'a0, 'a1> {
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) part_id: u64,
    pub(super) key_lo: *const u8,
    pub(super) key_hi: *const u8,
    pub(super) recs_in: *const CPendDelRec,
    pub(super) n_in: c_int,
    pub(super) fold: bool,
    pub(super) mem: *mut c_void,
    pub(super) resolved_out: &'a0 mut c_int,
    pub(super) range_changed: &'a1 mut bool,
}
pub(super) unsafe fn lf_attempt(
    LfAttemptArgs {
        rel,
        part_id,
        key_lo,
        key_hi,
        recs_in,
        n_in,
        fold,
        mem,
        resolved_out,
        range_changed,
    }: LfAttemptArgs<'_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut guard = UncommittedGuard::new(rel)?;
        let vac_guard = Some(VacReadGuard::begin(rel)?);
        let mut eb = SiftErrBuf::default();
        let mut entry: CSiftPartitionEntry = FromZeros::new_zeroed();
        let mut tv = CPartTailViewBuf([0; 264]);
        let (mut ver, mut cd_appends, mut snap_ok) = (0u64, 0u64, false);
        check_st(
            sift_r3_del_lf_snapshot_try(SiftR3DelLfSnapshotTryArgs {
                rel,
                part_id,
                key_lo,
                entry_out: &mut entry,
                tv_out: &mut tv,
                ver_out: &mut ver,
                cd_appends_out: &mut cd_appends,
                ok_out: &mut snap_ok,
                err: &mut eb,
            }),
            &eb,
        )?;
        if !snap_ok || tv.l0_head() != INVALID_BLOCK_NUMBER {
            return Ok(false);
        }
        let (mut fold_pd, mut pend, mut npend) = (false, ptr::null_mut(), 0);
        let (mut pend_pages, mut npend_pages) = (ptr::null_mut(), 0);
        let (mut settled, mut snap) = (INVALID_BLOCK_NUMBER, CPendDelSnap::default());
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
                    may_flush_slab: false,
                    urgent: false,
                    blocked_slab: ptr::null_mut(),
                    out: &mut ready,
                },
            )?;
            if !ready {
                if n_in == 0 {
                    *resolved_out = 0;
                    return Ok(true);
                }
            } else {
                fold_pd = true;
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
                            snap: &mut snap,
                            do_trim: false,
                            released: ptr::null_mut(),
                            nreleased: ptr::null_mut(),
                            out: &mut pend,
                            err: &mut eb,
                        },
                    ),
                    &eb,
                )?;
            }
        } else if n_in == 0 {
            *resolved_out = 0;
            return Ok(true);
        }
        let comb = combine_recs(pend, npend, recs_in, n_in)?;
        let mut rm_ptr = ptr::null_mut();
        check_st(
            sift_r3_del_cdi_remap_load_try(rel, &entry, &tv, ver, &mut rm_ptr, &mut eb),
            &eb,
        )?;
        let rm_guard = RemapGuard(rm_ptr);
        let (parts, nparts) = mf_read_parts(rel, &entry)?;
        let remapped = build_remapped_set(rm_ptr);
        let mut done = vec![false; comb.n.max(1) as usize];
        let mut work: Vec<LfWork> = (0..nparts.max(0))
            .map(|_| LfWork {
                out: FromZeros::new_zeroed(),
                append: ptr::null_mut(),
                orig_stream_len: 0,
                marks: 0,
            })
            .collect();
        let budgeted = n_in == 0 && sift_r3_del_maint_step_active();
        let (mut resolved, mut dv_gen_cur, mut gen_end) = (0, 0u64, 0u64);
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
            remaining: comb.n,
        };
        scan_parts_until_budget(
            &mut scan,
            c"sift del bulk lockfree part".as_ptr(),
            |p, d, hit, pcx| {
                if hit.nm > 0 {
                    let w = &mut work[p];
                    w.marks = hit.nm;
                    if !hit.dead_rows.is_null() {
                        w.orig_stream_len =
                            (*sift_r3_dv_image_header(hit.dead_rows.cast())).stream_len;
                    }
                    w.append = try_prepare_dv_delta(d, &hit, pcx.old)?;
                    if w.append.is_null() {
                        {
                            let __a = WriteMergedDvArgs::new(
                                hit.ngranules,
                                hit.grows,
                                &mut dv_gen_cur,
                                &mut gen_end,
                                (nparts as usize - p) as u64,
                                guard.ptr,
                                &mut w.out,
                            );
                            write_merged_dv(
                                rel,
                                part_id as u32,
                                d,
                                hit.dead_rows,
                                hit.mk,
                                hit.nm,
                                __a,
                            )
                        }?;
                    }
                    resolved += hit.nm;
                }
                sift_r3_mcxt_switch(pcx.old);
                sift_r3_del_mem_used(mem);
                sift_r3_rb_ctx_reset(pcx.cx);
                Ok(hit.nm)
            },
        )?;
        drop(rm_guard);
        if fold_pd {
            check_st(sift_r3_del_gate_try(0, &mut eb), &eb)?;
        }
        if n_in > 0 {
            check_st(sift_r3_del_gate_try(1, &mut eb), &eb)?;
        }
        let wait = sift_pend_del_wait_reason(rel, false);
        let (waiting, nwaiting) =
            collect_unresolved_waiting(comb.recs, comb.n, &done, comb.running, wait, budgeted)?;
        drop(vac_guard);
        check_st(sift_r3_del_lock_pair_try(rel, part_id, true, &mut eb), &eb)?;
        let lock_guard = PartLockRelease {
            rel,
            part_id,
            active: true,
            is_pair: true,
        };
        let mut now_entry: CSiftPartitionEntry = FromZeros::new_zeroed();
        let mut now_tv = CPartTailViewBuf([0; 264]);
        let mut raced = false;
        if !key_hi.is_null() && !route_check(rel, part_id, key_lo, key_hi, &mut now_entry)? {
            *range_changed = true;
            raced = true;
        }
        if !raced && !del_entry_tail(rel, part_id, key_lo, &mut now_entry, &mut now_tv)? {
            raced = true;
        }
        if !raced {
            let (mut is_idx, mut now_cd) = (false, 0u64);
            sift_r3_del_rel_is_index_appends(rel, part_id, &mut is_idx, &mut now_cd);
            sift_rs_del_lf_raced(SiftRsDelLfRacedArgs {
                now_manifest_blk: now_entry.manifest_blk,
                v_manifest_blk: entry.manifest_blk,
                now_manifest_gen: now_entry.manifest_gen,
                v_manifest_gen: entry.manifest_gen,
                now_tail_blk: tv_tail_blk(&now_tv),
                v_tail_blk: tv_tail_blk(&tv),
                now_l0_head: now_tv.l0_head(),
                check_pd: fold_pd || fold,
                now_pd_head: now_tv.pd_head(),
                v_pd_head: tv.pd_head(),
                now_flags: now_entry.flags,
                v_flags: entry.flags,
                is_index: is_idx,
                now_tail_seq: tv_tail_seq(&now_tv),
                v_tail_seq: tv_tail_seq(&tv),
                now_cd_appends: now_cd,
                v_cd_appends: cd_appends,
                raced_out: &mut raced,
            })?;
        }
        for p in 0..nparts.max(0) as usize {
            if raced {
                break;
            }
            if work[p].orig_stream_len != 0 {
                let mut st_dv = CChainStamp::default();
                sift_r3_dv_stamp(rel, (*parts.add(p)).dv_blk, &mut st_dv)?;
                if st_dv.pages != work[p].orig_stream_len {
                    raced = true;
                }
            }
        }
        let (mut suffix, mut nsuffix) = (ptr::null_mut(), 0);
        if !raced && fold_pd {
            let mut suf_ok = false;
            sift_r3_pend_del_tail_suffix(SiftR3PendDelTailSuffixArgs {
                rel,
                part_id,
                s: &snap,
                prefix: pend,
                nprefix: npend,
                suffix: &mut suffix,
                nsuffix: &mut nsuffix,
                out_ok: &mut suf_ok,
            })?;
            if !suf_ok {
                raced = true;
            }
        }
        if raced {
            drop(lock_guard);
            drop(guard);
            return Ok(false);
        }
        let (mut settled_pages, mut nsettled_pages, mut nsettle) = (ptr::null_mut(), 0, 0);
        let (mut npin, mut nin_recs) = (0, 0);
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
        if fold_pd {
            if settled != INVALID_BLOCK_NUMBER {
                let mut new_s = INVALID_BLOCK_NUMBER;
                sift_r3_pend_del_trim_settled(
                    rel,
                    part_id as u32,
                    settled,
                    &mut settled_pages,
                    &mut nsettled_pages,
                    &mut new_s,
                )?;
                settled = new_s;
            }
            pend_rb.settled = settled;
            pend_rb.settled_pages = settled_pages;
            pend_rb.nsettled_pages = nsettled_pages;
            nsettle = comb.nkeep;
            let check_np = if nsettled_pages == 0 && nsuffix == 0 {
                npend_pages
            } else {
                0
            };
            let (ir, np, pb) =
                compute_pend_settleable(rel, part_id, pend_pages, check_np, nsettle, settled)?;
            nin_recs = ir;
            npin = np;
            pend_rb.pend_base = pb;
        }
        let mut updated: Vec<CPartDesc> = vec![FromZeros::new_zeroed(); nparts.max(1) as usize];
        let (mut nupdated, mut rel_ext, mut nrel) = (0, ptr::null_mut(), 0);
        if fold_pd {
            append_pend_release_extents(
                &mut rel_ext,
                &mut nrel,
                pend_pages,
                npin,
                npend_pages,
                settled_pages,
                nsettled_pages,
            );
        }
        for p in 0..nparts.max(0) as usize {
            let w = &work[p];
            if w.marks == 0 {
                continue;
            }
            let d = parts.add(p);
            check_st(
                sift_r3_del_derived_req_try(rel, pd_level(d) > 0, w.marks, &mut eb),
                &eb,
            )?;
            if !w.append.is_null() {
                sift_rs_del_apply_dv_delta(rel, d, w.append, updated.as_mut_ptr(), &mut nupdated)?;
            } else {
                updated[nupdated as usize] = w.out;
                nupdated += 1;
                sift_r3_dv_extents_push(rel, d, &mut rel_ext, &mut nrel)?;
            }
        }
        build_stage_and_commit(
            crate::storage::l0::del::bulk_orch::BuildStageAndCommitArgs {
                rel,
                part_id,
                key_lo,
                entry: &now_entry,
                tv: &now_tv,
                updated: &updated,
                nupdated,
                rel_ext,
                nrel,
                fold: fold_pd,
                keep: comb.keep,
                nsettle,
                nin_recs,
                waiting,
                nwaiting,
                wait,
                suffix,
                nsuffix,
                tail_wait: snap.tail_wait,
                guard: &mut guard,
                pend_rb: &mut pend_rb,
            },
        )?;
        if !fold_pd {
            append_pd_recs(rel, part_id, key_lo, comb.keep, comb.nkeep, 0)?;
            append_pd_recs(rel, part_id, key_lo, waiting, nwaiting, wait)?;
        }
        sift_r3_del_mem_used(mem);
        drop(lock_guard);
        *resolved_out = resolved;
        Ok(true)
    }
}
