use super::api::*;
use super::*;
use crate::f2d_storage_ffi::pg_prims::mf_read_parts;
use crate::r3_f2_gp_ffi::del_ops_ffi::bulk_helpers::sift_rs_del_apply_dv_delta;
use crate::r3_f2_gp_ffi::del_ops_ffi::route_slab::{
    sift_pend_del_wait_reason, sift_r3_del_slab_flush,
};
use crate::r3_f2_gp_ffi::delvec_ffi::sift_r3_dv_extents_push;
use crate::r3_f2_gp_ffi::l0_ffi::sift_r3_l0_manifest_lock_part_try;
use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_ctx_reset;

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn del_bulk_locked(
    rel: *mut c_void,
    mut part_id: u64,
    mut key_lo: *const u8,
    key_hi: *const u8,
    recs_in: *const CPendDelRec,
    n_in: c_int,
    mut fold: bool,
    spec: *const c_void,
    mem: *mut c_void,
    flush_out: Option<&mut u32>,
) -> Result<c_int, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut guard = unsafe { UncommittedGuard::new(rel)? };
    let mut entry: CSiftPartitionEntry = unsafe { zeroed() };

    if !key_hi.is_null() {
        let mut ok = false;
        check_st(
            unsafe {
                sift_r3_del_l0_lock_range_try(
                    rel, part_id, key_lo, key_hi, &mut entry, &mut ok, &mut eb,
                )
            },
            &eb,
        )?;
        if !ok {
            guard.disarm();
            return Ok(-1);
        }
    } else {
        check_st(
            unsafe {
                sift_r3_l0_manifest_lock_part_try(
                    rel,
                    &mut part_id,
                    &mut key_lo,
                    (&raw mut entry).cast(),
                    &mut eb,
                )
            },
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
        unsafe {
            sift_r3_del_part_tail_read_try(
                rel,
                (&raw const entry).cast::<CPartitionEntryBuf>(),
                &mut tv,
                &mut eb,
            )
        },
        &eb,
    )?;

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
                    flush_out.is_some(),
                    false,
                    ptr::null_mut(),
                    &mut ready,
                    &mut eb,
                )
            },
            &eb,
        )?;
        fold = ready;
    }
    if n_in == 0 && (!fold || tv.pd_head() == INVALID_BLOCK_NUMBER) {
        guard.disarm();
        pend_rb.active = false;
        return Ok(0);
    }

    let mut pend = ptr::null_mut();
    let mut npend = 0;
    let mut pend_pages = ptr::null_mut();
    let mut npend_pages = 0;
    let mut settled_pages = ptr::null_mut();
    let mut nsettled_pages = 0;
    let mut settled = INVALID_BLOCK_NUMBER;
    if fold && tv.pd_head() != INVALID_BLOCK_NUMBER {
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
                    ptr::null_mut(),
                    true,
                    &mut settled_pages,
                    &mut nsettled_pages,
                    &mut pend,
                    &mut eb,
                )
            },
            &eb,
        )?;
    }
    pend_rb.settled = settled;
    pend_rb.settled_pages = settled_pages;
    pend_rb.nsettled_pages = nsettled_pages;

    let comb = unsafe { combine_recs(pend, npend, recs_in, n_in)? };
    let nsettle = if fold { comb.nkeep } else { 0 };
    let check_np = if fold && nsettled_pages == 0 {
        npend_pages
    } else {
        0
    };
    let (nin_recs, npin, pend_base) =
        unsafe { compute_pend_settleable(rel, part_id, pend_pages, check_np, nsettle, settled)? };
    pend_rb.pend_base = pend_base;

    let mut done = vec![false; comb.n.max(1) as usize];
    let mut resolved = 0;
    let mut slab_busy = false;
    if tv.l0_head() != INVALID_BLOCK_NUMBER {
        let mut absorbed = 0;
        check_st(
            unsafe {
                sift_r3_del_slab_flush(
                    rel,
                    part_id,
                    key_lo,
                    spec,
                    tv.l0_head(),
                    comb.recs,
                    comb.n,
                    done.as_mut_ptr(),
                    &mut absorbed,
                    &mut eb,
                )
            },
            &eb,
        )?;
        slab_busy = absorbed == SIFT_DEL_SLAB_BUSY;
        if slab_busy {
            if let Some(fl) = flush_out {
                check_st(
                    unsafe {
                        sift_r3_del_pend_release_trimmed_try(
                            rel,
                            part_id,
                            key_lo,
                            pend_rb.settled,
                            settled_pages,
                            nsettled_pages,
                            false,
                            &mut eb,
                        )
                    },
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
                unsafe {
                    sift_r3_del_manifest_find_key_try(
                        rel,
                        key_lo,
                        (&raw mut entry).cast::<CPartitionEntryBuf>(),
                        &mut eb,
                    )
                },
                &eb,
            )?;
            check_st(
                unsafe {
                    sift_r3_del_part_tail_read_try(
                        rel,
                        (&raw const entry).cast::<CPartitionEntryBuf>(),
                        &mut tv,
                        &mut eb,
                    )
                },
                &eb,
            )?;
        }
    }

    let mut rm_ptr = ptr::null_mut();
    check_st(
        unsafe { sift_r3_del_cdi_remap_load_try(rel, &entry, &tv, 0, &mut rm_ptr, &mut eb) },
        &eb,
    )?;
    let rm_guard = RemapGuard(rm_ptr);
    let (parts, nparts) = unsafe { mf_read_parts(rel, &entry)? };

    let mut updated: Vec<CPartDesc> = vec![unsafe { zeroed() }; nparts.max(1) as usize];
    let mut nupdated = 0;
    let mut rel_ext = ptr::null_mut();
    let mut nrel = 0;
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

    let remapped = unsafe { build_remapped_set(rm_ptr) };
    let budgeted = n_in == 0 && unsafe { sift_r3_del_maint_step_active() };
    let remaining = (0..comb.n.max(0) as usize).filter(|&i| !done[i]).count() as c_int;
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
        remaining,
    };
    unsafe {
        scan_parts_until_budget(
            &mut scan,
            c"sift del bulk part".as_ptr(),
            |p, d, hit, pcx| {
                let mut push_ext = false;
                let app = try_prepare_dv_delta(d, &hit, pcx.cx)?;
                if !app.is_null() {
                    check_st(
                        sift_rs_del_apply_dv_delta(
                            rel,
                            d,
                            app,
                            updated.as_mut_ptr(),
                            &mut nupdated,
                            &mut eb,
                        ),
                        &eb,
                    )?;
                } else if hit.nm > 0 {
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
                        updated.as_mut_ptr().add(nupdated as usize),
                    )?;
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
                    check_st(
                        sift_r3_dv_extents_push(rel, d, &mut rel_ext, &mut nrel, &mut eb),
                        &eb,
                    )?;
                }
                sift_r3_del_mem_used(mem);
                sift_r3_rb_ctx_reset(pcx.cx);
                Ok(hit.nm)
            },
        )?;
    }
    drop(rm_guard);

    let wait = unsafe { sift_pend_del_wait_reason(rel, slab_busy) };
    check_st(unsafe { sift_r3_del_gate_try(0, &mut eb) }, &eb)?;
    let (waiting, nwaiting) = unsafe {
        collect_unresolved_waiting(comb.recs, comb.n, &done, comb.running, wait, budgeted)?
    };

    unsafe {
        build_stage_and_commit(
            rel,
            part_id,
            key_lo,
            &entry,
            &tv,
            &updated,
            nupdated,
            rel_ext,
            nrel,
            fold,
            comb.keep,
            nsettle,
            nin_recs,
            waiting,
            nwaiting,
            wait,
            ptr::null(),
            0,
            0,
            &mut guard,
            &mut pend_rb,
        )?;
    }
    unsafe {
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
        if !parts.is_null() {
            sift_host_free(parts.cast());
        }
    }
    Ok(resolved)
}
