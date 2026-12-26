use super::api::*;
use super::*;
use crate::f2d_storage_ffi::pg_prims::{VacReadGuard, mf_read_parts};
use crate::r3_f2_gp_ffi::del_ops_ffi::bulk_helpers::{
    sift_rs_del_apply_dv_delta, sift_rs_del_lf_raced,
};
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::sift_r3_pend_del_tail_suffix;
use crate::r3_f2_gp_ffi::del_ops_ffi::route_slab::sift_pend_del_wait_reason;
use crate::r3_f2_gp_ffi::delvec_ffi::{
    CDvAppend, sift_r3_dv_extents_push, sift_r3_dv_image_header,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_ctx_reset;

struct LfWork {
    out: CPartDesc,
    append: *mut CDvAppend,
    orig_stream_len: u32,
    marks: c_int,
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn lf_attempt(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    recs_in: *const CPendDelRec,
    n_in: c_int,
    fold: bool,
    mem: *mut c_void,
    resolved_out: &mut c_int,
    range_changed: &mut bool,
) -> Result<bool, SiftError> {
    let mut guard = unsafe { UncommittedGuard::new(rel)? };
    let vac_guard = Some(unsafe { VacReadGuard::begin(rel)? });
    let mut eb = SiftErrBuf::zeroed();

    let mut entry: CSiftPartitionEntry = unsafe { zeroed() };
    let mut tv = CPartTailViewBuf([0; 264]);
    let mut ver = 0u64;
    let mut cd_appends = 0u64;
    let mut snap_ok = false;
    check_st(
        unsafe {
            sift_r3_del_lf_snapshot_try(
                rel,
                part_id,
                key_lo,
                &mut entry,
                &mut tv,
                &mut ver,
                &mut cd_appends,
                &mut snap_ok,
                &mut eb,
            )
        },
        &eb,
    )?;
    if !snap_ok || tv.l0_head() != INVALID_BLOCK_NUMBER {
        return Ok(false);
    }

    let mut fold_pd = false;
    let mut pend = ptr::null_mut();
    let mut npend = 0;
    let mut pend_pages = ptr::null_mut();
    let mut npend_pages = 0;
    let mut settled = INVALID_BLOCK_NUMBER;
    let mut snap: CPendDelSnap = unsafe { zeroed() };

    if fold && tv.pd_head() != INVALID_BLOCK_NUMBER {
        let mut ready = false;
        check_st(
            unsafe {
                sift_r3_pend_del_chain_ready_at(
                    rel,
                    (&raw const entry).cast(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    0,
                    false,
                    false,
                    ptr::null_mut(),
                    &mut ready,
                    &mut eb,
                )
            },
            &eb,
        )?;
        if !ready {
            if n_in == 0 {
                *resolved_out = 0;
                return Ok(true);
            }
        } else {
            fold_pd = true;
            check_st(
                unsafe {
                    sift_r3_pend_del_read_chain(
                        rel,
                        part_id,
                        tv.pd_head(),
                        &mut settled,
                        &mut npend,
                        &mut pend_pages,
                        &mut npend_pages,
                        &mut snap,
                        false,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut pend,
                        &mut eb,
                    )
                },
                &eb,
            )?;
        }
    } else if n_in == 0 {
        *resolved_out = 0;
        return Ok(true);
    }

    let comb = unsafe { combine_recs(pend, npend, recs_in, n_in)? };
    let mut rm_ptr = ptr::null_mut();
    check_st(
        unsafe { sift_r3_del_cdi_remap_load_try(rel, &entry, &tv, ver, &mut rm_ptr, &mut eb) },
        &eb,
    )?;
    let rm_guard = RemapGuard(rm_ptr);
    let (parts, nparts) = unsafe { mf_read_parts(rel, &entry)? };

    let remapped = unsafe { build_remapped_set(rm_ptr) };
    let mut done = vec![false; comb.n.max(1) as usize];
    let mut work: Vec<LfWork> = (0..nparts.max(0))
        .map(|_| LfWork {
            out: unsafe { zeroed() },
            append: ptr::null_mut(),
            orig_stream_len: 0,
            marks: 0,
        })
        .collect();

    let budgeted = n_in == 0 && unsafe { sift_r3_del_maint_step_active() };
    let mut resolved = 0;
    let mut dv_gen_cur = 0u64;
    let mut gen_end = 0u64;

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
    unsafe {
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
                        write_merged_dv(
                            rel,
                            part_id as u32,
                            d,
                            hit.dead_rows,
                            hit.mk,
                            hit.nm,
                            hit.ngranules,
                            hit.grows,
                            &mut dv_gen_cur,
                            &mut gen_end,
                            (nparts as usize - p) as u64,
                            guard.ptr,
                            &mut w.out,
                        )?;
                    }
                    resolved += hit.nm;
                }
                sift_r3_mcxt_switch(pcx.old);
                sift_r3_del_mem_used(mem);
                sift_r3_rb_ctx_reset(pcx.cx);
                Ok(hit.nm)
            },
        )?;
    }
    drop(rm_guard);

    if fold_pd {
        check_st(unsafe { sift_r3_del_gate_try(0, &mut eb) }, &eb)?;
    }
    if n_in > 0 {
        check_st(unsafe { sift_r3_del_gate_try(1, &mut eb) }, &eb)?;
    }
    let wait = unsafe { sift_pend_del_wait_reason(rel, false) };
    let (waiting, nwaiting) = unsafe {
        collect_unresolved_waiting(comb.recs, comb.n, &done, comb.running, wait, budgeted)?
    };
    drop(vac_guard);

    check_st(
        unsafe { sift_r3_del_lock_pair_try(rel, part_id, true, &mut eb) },
        &eb,
    )?;
    let lock_guard = PartLockRelease {
        rel,
        part_id,
        active: true,
        is_pair: true,
    };

    let mut now_entry: CSiftPartitionEntry = unsafe { zeroed() };
    let mut now_tv = CPartTailViewBuf([0; 264]);
    let mut raced = false;
    if !key_hi.is_null() && !unsafe { route_check(rel, part_id, key_lo, key_hi, &mut now_entry)? } {
        *range_changed = true;
        raced = true;
    }
    if !raced && !unsafe { del_entry_tail(rel, part_id, key_lo, &mut now_entry, &mut now_tv)? } {
        raced = true;
    }
    if !raced {
        let mut is_idx = false;
        let mut now_cd = 0u64;
        unsafe { sift_r3_del_rel_is_index_appends(rel, part_id, &mut is_idx, &mut now_cd) };
        check_st(
            unsafe {
                sift_rs_del_lf_raced(
                    now_entry.manifest_blk,
                    entry.manifest_blk,
                    now_entry.manifest_gen,
                    entry.manifest_gen,
                    tv_tail_blk(&now_tv),
                    tv_tail_blk(&tv),
                    now_tv.l0_head(),
                    fold_pd || fold,
                    now_tv.pd_head(),
                    tv.pd_head(),
                    now_entry.flags,
                    entry.flags,
                    is_idx,
                    tv_tail_seq(&now_tv),
                    tv_tail_seq(&tv),
                    now_cd,
                    cd_appends,
                    &mut raced,
                    &mut eb,
                )
            },
            &eb,
        )?;
    }
    for p in 0..nparts.max(0) as usize {
        if raced {
            break;
        }
        if work[p].orig_stream_len != 0 {
            let mut st_dv: CChainStamp = unsafe { zeroed() };
            check_st(
                unsafe { sift_r3_dv_stamp(rel, (*parts.add(p)).dv_blk, &mut st_dv, &mut eb) },
                &eb,
            )?;
            if st_dv.pages != work[p].orig_stream_len {
                raced = true;
            }
        }
    }
    let mut suffix = ptr::null_mut();
    let mut nsuffix = 0;
    if !raced && fold_pd {
        let mut suf_ok = false;
        check_st(
            unsafe {
                sift_r3_pend_del_tail_suffix(
                    rel,
                    part_id,
                    &snap,
                    pend,
                    npend,
                    &mut suffix,
                    &mut nsuffix,
                    &mut suf_ok,
                    &mut eb,
                )
            },
            &eb,
        )?;
        if !suf_ok {
            raced = true;
        }
    }
    if raced {
        drop(lock_guard);
        drop(guard);
        return Ok(false);
    }

    let mut settled_pages = ptr::null_mut();
    let mut nsettled_pages = 0;
    let mut nsettle = 0;
    let mut npin = 0;
    let mut nin_recs = 0;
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
            check_st(
                unsafe {
                    sift_r3_pend_del_trim_settled(
                        rel,
                        part_id as u32,
                        settled,
                        &mut settled_pages,
                        &mut nsettled_pages,
                        &mut new_s,
                        &mut eb,
                    )
                },
                &eb,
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
        let (ir, np, pb) = unsafe {
            compute_pend_settleable(rel, part_id, pend_pages, check_np, nsettle, settled)?
        };
        nin_recs = ir;
        npin = np;
        pend_rb.pend_base = pb;
    }

    let mut updated: Vec<CPartDesc> = vec![unsafe { zeroed() }; nparts.max(1) as usize];
    let mut nupdated = 0;
    let mut rel_ext = ptr::null_mut();
    let mut nrel = 0;
    if fold_pd {
        unsafe {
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
    }

    for p in 0..nparts.max(0) as usize {
        let w = &work[p];
        if w.marks == 0 {
            continue;
        }
        let d = unsafe { parts.add(p) };
        check_st(
            unsafe { sift_r3_del_derived_req_try(rel, pd_level(d) > 0, w.marks, &mut eb) },
            &eb,
        )?;
        if !w.append.is_null() {
            check_st(
                unsafe {
                    sift_rs_del_apply_dv_delta(
                        rel,
                        d,
                        w.append,
                        updated.as_mut_ptr(),
                        &mut nupdated,
                        &mut eb,
                    )
                },
                &eb,
            )?;
        } else {
            updated[nupdated as usize] = w.out;
            nupdated += 1;
            check_st(
                unsafe { sift_r3_dv_extents_push(rel, d, &mut rel_ext, &mut nrel, &mut eb) },
                &eb,
            )?;
        }
    }

    unsafe {
        build_stage_and_commit(
            rel,
            part_id,
            key_lo,
            &now_entry,
            &now_tv,
            &updated,
            nupdated,
            rel_ext,
            nrel,
            fold_pd,
            comb.keep,
            nsettle,
            nin_recs,
            waiting,
            nwaiting,
            wait,
            suffix,
            nsuffix,
            snap.tail_wait,
            &mut guard,
            &mut pend_rb,
        )?;
    }
    if !fold_pd {
        unsafe {
            append_pd_recs(rel, part_id, key_lo, comb.keep, comb.nkeep, 0)?;
            append_pd_recs(rel, part_id, key_lo, waiting, nwaiting, wait)?;
        }
    }
    unsafe { sift_r3_del_mem_used(mem) };
    drop(lock_guard);
    *resolved_out = resolved;
    Ok(true)
}
