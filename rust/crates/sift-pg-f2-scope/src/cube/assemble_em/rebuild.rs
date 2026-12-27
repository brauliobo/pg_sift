use super::*;

#[allow(clippy::too_many_arguments)]
unsafe fn rebuild_affected_em(
    job: *const crate::cube::abi::RustRefreshJob,
    snap: &SiftRefreshJobSnapC,
    sinfo: &SiftRefreshSpecInfoC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    affected: Option<&[i64]>,
    scan_bits: &[u64],
    pool_inline: u64,
    out_pool: *mut SiftScopePoolC,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *ok_out = false;
        let has_time = sinfo.time_leaf >= 0;
        let dual = (sinfo.flags & SIFT_SMETA_DUAL_EXCL) != 0;
        let filt = (sinfo.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0;
        let cur_cx = sift_host_current_mcxt();
        let mut em_cx = ptr::null_mut();
        let mut gcx = ptr::null_mut();
        crate::try_status!(sift_f2a_allocset_create(
            cur_cx,
            c"scope refresh em".as_ptr(),
            &mut em_cx,
            err
        ));
        let st = sift_f2a_allocset_create(em_cx, c"scope refresh em gran".as_ptr(), &mut gcx, err);
        if !st.is_ok() {
            sift_f2a_mcxt_delete(em_cx);
            return st;
        }

        let mut acc = ptr::null_mut();
        let st = sift_rs_f2a_em_begin(
            em_cx,
            sinfo.shape,
            sinfo.bin_cut_ptr,
            sinfo.em_budget,
            0,
            &mut acc,
            err,
        );
        if !st.is_ok() {
            sift_f2a_mcxt_delete(em_cx);
            return st;
        }

        let mut has_rows = false;
        let mut has_cube = false;
        sift_f2a_gran_source_caps(src, &mut has_rows, &mut has_cube);

        let mut status = SiftStatus::Ok;
        let mut aborted_no_rows = false;
        for (w, &bits_init) in scan_bits.iter().enumerate() {
            let mut bits = bits_init;
            while bits != 0 {
                let g = (w as u32) * 64 + bits.trailing_zeros();
                bits &= bits - 1;
                let prev_cx = sift_f2a_mcxt_switch(gcx);
                status = sift_host_check_interrupts(err);
                if status.is_ok() {
                    if !snap.part_ids.is_null() {
                        let pid = sift_scope_part_id_in(
                            snap.parts,
                            snap.base_order,
                            snap.part_ids,
                            snap.nparts,
                            g,
                        );
                        sift_em_set_part(acc, pid);
                    }
                    let mut h = MaybeUninit::<SiftScopeGranHeadC>::zeroed();
                    status = sift_f2a_gran_source_head(src, g, h.as_mut_ptr(), err);
                    if status.is_ok() {
                        let h = h.assume_init();
                        if h.nrows > 0 {
                            let single_mem = h.member.has_min_max
                                && h.member.nnull == 0
                                && h.member.min == h.member.max;
                            let all_live =
                                !filt || (h.has_filter_zone && h.filter.nnull == h.nrows);
                            let all_excl = filt && h.has_filter_zone && h.filter.nnull == 0;
                            let mut handled = false;
                            if single_mem
                                && affected.is_some_and(|a| a.binary_search(&h.member.min).is_err())
                            {
                                handled = true;
                            } else if single_mem
                                && !sinfo.row_filter
                                && has_cube
                                && (all_live || (dual && all_excl))
                            {
                                status = em_fold_whole(
                                    acc,
                                    src,
                                    g,
                                    &h,
                                    has_time,
                                    u8::from(all_excl),
                                    has_rows,
                                    &mut handled,
                                    err,
                                );
                                if status.is_ok() && handled {
                                    sift_f2a_rjob_add_stats(
                                        job.cast_mut(),
                                        0,
                                        0,
                                        0,
                                        u64::from(h.nrows),
                                    );
                                }
                            }
                            if status.is_ok() && !handled && (!all_excl || dual) && !has_rows {
                                aborted_no_rows = true;
                            } else if status.is_ok() && !handled && (!all_excl || dual) {
                                let mut rows = MaybeUninit::<SiftScopeRowsFullC>::zeroed();
                                let rows = {
                                    (*rows.as_mut_ptr()).want_filter = filt || sinfo.row_filter;
                                    rows.assume_init_mut()
                                };
                                let mut map = ptr::null();
                                status =
                                    sift_f2a_gran_source_rows_direct(src, g, rows, &mut map, err);
                                if status.is_ok() {
                                    let rb = rows.as_rows();

                                    sift_f2a_rjob_add_stats(
                                        job.cast_mut(),
                                        0,
                                        0,
                                        0,
                                        u64::from(rb.n),
                                    );
                                    for r in 0..rb.n {
                                        let ri = r as usize;
                                        let excl =
                                            !rb.excluded.is_null() && { *rb.excluded.add(ri) != 0 };
                                        if !rb.member_null.is_null() && *rb.member_null.add(ri) != 0
                                        {
                                            continue;
                                        }
                                        if excl && !dual {
                                            continue;
                                        }
                                        let mem = *rb.member.add(ri);
                                        if affected.is_some_and(|a| a.binary_search(&mem).is_err())
                                        {
                                            continue;
                                        }
                                        status = sift_rs_f2a_em_add_row_map(
                                            acc,
                                            mem,
                                            rb,
                                            r,
                                            map,
                                            u8::from(excl),
                                            err,
                                        );
                                        if !status.is_ok() {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                sift_f2a_mcxt_switch(prev_cx);
                sift_f2a_mcxt_reset(gcx);

                if !status.is_ok() || aborted_no_rows {
                    break;
                }
            }
            if !status.is_ok() || aborted_no_rows {
                break;
            }
        }

        if !status.is_ok() || aborted_no_rows {
            sift_em_drop(acc);
            sift_f2a_mcxt_delete(em_cx);

            return status;
        }

        let st = sift_rs_f2a_scpool_init(out_pool, cur_cx, pool_inline, err);
        if !st.is_ok() {
            sift_em_drop(acc);
            sift_f2a_mcxt_delete(em_cx);

            return st;
        }
        let mut wr = crate::f2::cube::pool_writer(out_pool, false);
        let mut ok = false;
        let st = sift_rs_f2a_em_finish(acc, ptr::from_mut(&mut wr), &mut ok, err);
        if !st.is_ok() || !ok {
            sift_scpool_close(out_pool);
        }
        sift_f2a_mcxt_delete(em_cx);
        if st.is_ok() {
            *ok_out = ok;
        }
        st
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn finish_em_merge_into_pool(
    sinfo: &SiftRefreshSpecInfoC,
    fresh: *const SiftScopeMetaC,
    added_grans: u64,
    pool_inline: u64,
    out_pool: *mut SiftScopePoolC,
    rebuilt_pool: &mut MaybeUninit<SiftScopePoolC>,
    have_rebuilt: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
    merge_fn: impl FnOnce(&[SiftScopeSectionC], *mut SiftScopeWriteC) -> SiftStatus,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut extras = Vec::with_capacity(2);
        if have_rebuilt {
            let rlen = (*rebuilt_pool.as_ptr()).len;
            if rlen > 0 {
                extras.push(sift_scpool_section(rebuilt_pool.as_ptr()));
            }
        }
        let fresh_em = (*fresh).entity_month;
        if added_grans > 0 && fresh_em.len > 0 && extras.len() < 2 {
            extras.push(fresh_em);
        }
        let cur_cx = sift_host_current_mcxt();
        let st = sift_rs_f2a_scpool_init(out_pool, cur_cx, pool_inline, err);
        if !st.is_ok() {
            if have_rebuilt {
                sift_scpool_close(rebuilt_pool.as_mut_ptr());
            }
            return st;
        }

        (*out_pool).borrow_source = if !sinfo.output.is_null() {
            (*sinfo.output).borrow_source
        } else {
            ptr::null()
        };

        let mut em_wr = crate::f2::cube::pool_writer(out_pool, true);
        let st = merge_fn(&extras, &mut em_wr);
        if have_rebuilt {
            sift_scpool_close(rebuilt_pool.as_mut_ptr());
        }
        if st.is_ok() {
            *ok_out = true;
        }
        st
    }
}

/// FFI entrypoint for `sift_refresh_part_local_em`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2a_refresh_part_local_em(
    job: *const crate::cube::abi::RustRefreshJob,
    fresh: *const SiftScopeMetaC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    added_grans: u64,
    pool_inline: u64,
    out_pool: *mut SiftScopePoolC,
    repair_all: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *ok_out = false;
        let mut snap = MaybeUninit::<SiftRefreshJobSnapC>::zeroed();
        let mut sinfo = MaybeUninit::<SiftRefreshSpecInfoC>::zeroed();
        let (snap, sinfo) = {
            sift_f2a_rjob_get(job, snap.as_mut_ptr());
            sift_f2a_rjob_spec_info(job, sinfo.as_mut_ptr());
            (snap.assume_init(), sinfo.assume_init())
        };
        let nwords = (u64::from(snap.all_lo).div_ceil(64) as usize).max(1);
        let mut scan_bits = vec![0u64; nwords];
        let mut any_live_dirty = false;
        for (p, pe) in sift_pg_base::guard::opt_slice(snap.parts, snap.nparts as usize)
            .iter()
            .enumerate()
        {
            if pe.part_gen == 0 || pe.base_granule_idx >= snap.all_lo {
                continue;
            }
            if !repair_all {
                let pid = *snap.part_ids.add(p);
                if pid == 0 || !sift_u64_in_sorted(snap.dirty_part_ids, snap.ndirty_part_ids, pid) {
                    continue;
                }
            }
            let end = (pe.base_granule_idx + pe.ngranules).min(snap.all_lo);
            for g in pe.base_granule_idx..end {
                bit_set(&mut scan_bits, g);
                any_live_dirty = true;
            }
        }
        let mut rebuilt_pool = MaybeUninit::<SiftScopePoolC>::zeroed();
        let mut have_rebuilt = false;
        if any_live_dirty {
            let st = rebuild_affected_em(
                job,
                &snap,
                &sinfo,
                src,
                None,
                &scan_bits,
                pool_inline,
                rebuilt_pool.as_mut_ptr(),
                &mut have_rebuilt,
                err,
            );
            if !st.is_ok() || !have_rebuilt {
                return st;
            }
        }

        finish_em_merge_into_pool(
            &sinfo,
            fresh,
            added_grans,
            pool_inline,
            out_pool,
            &mut rebuilt_pool,
            have_rebuilt,
            ok_out,
            err,
            |extras, em_wr| {
                if repair_all {
                    sift_rs_f2a_em_merge_sections(extras.as_ptr(), extras.len() as u32, em_wr, err)
                } else {
                    sift_rs_f2a_em_merge_filtered_parts(
                        &(*snap.old).entity_month,
                        ptr::null(),
                        0,
                        snap.dirty_part_ids,
                        snap.ndirty_part_ids,
                        extras.as_ptr(),
                        extras.len() as u32,
                        em_wr,
                        err,
                    )
                }
            },
        )
    }
}

/// FFI entrypoint for `sift_refresh_partial_em`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2a_refresh_partial_em(
    job: *const crate::cube::abi::RustRefreshJob,
    fresh: *const SiftScopeMetaC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    live_old_grans: u64,
    added_grans: u64,
    pool_inline: u64,
    out_pool: *mut SiftScopePoolC,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *ok_out = false;
        let mut snap = MaybeUninit::<SiftRefreshJobSnapC>::zeroed();
        let mut sinfo = MaybeUninit::<SiftRefreshSpecInfoC>::zeroed();
        let (snap, sinfo) = {
            sift_f2a_rjob_get(job, snap.as_mut_ptr());
            sift_f2a_rjob_spec_info(job, sinfo.as_mut_ptr());
            (snap.assume_init(), sinfo.assume_init())
        };
        let oldr = &*snap.old;
        if !snap.part_ids.is_null() && snap.ndirty_part_ids > 0 {
            let mut has_parts = false;
            crate::try_status!(sift_rs_f2a_em_has_parts(
                &oldr.entity_month,
                &mut has_parts,
                err
            ));
            if has_parts {
                return sift_rs_f2a_refresh_part_local_em(
                    job,
                    fresh,
                    src,
                    added_grans,
                    pool_inline,
                    out_pool,
                    false,
                    ok_out,
                    err,
                );
            }
        }

        let mut old_entries = 0u32;
        crate::try_status!(sift_rs_f2a_em_nentries(
            &oldr.entity_month,
            &mut old_entries,
            err
        ));
        let mut affected = Vec::new();
        let mut cok = false;
        let st = em_collect_affected_ents(&snap, fresh, added_grans, &mut affected, &mut cok, err);
        if !st.is_ok() || !cok {
            return st;
        }
        if affected.len() > EM_AFFECTED_CAP
            || (live_old_grans > 256
                && old_entries > 0
                && (affected.len() as u64) * 4 > u64::from(old_entries))
        {
            return SiftStatus::Ok;
        }

        let mut rebuilt_pool = MaybeUninit::<SiftScopePoolC>::zeroed();
        let mut have_rebuilt = false;
        if !affected.is_empty() {
            let nwords = (u64::from(snap.all_lo).div_ceil(64) as usize).max(1);
            let mut scan_bits = vec![0u64; nwords];
            let mut mok = false;
            crate::try_status!(em_mark_affected_granules(
                &snap,
                src,
                &affected,
                live_old_grans,
                &mut scan_bits,
                &mut mok,
                err,
            ));
            if mok {
                crate::try_status!(rebuild_affected_em(
                    job,
                    &snap,
                    &sinfo,
                    src,
                    Some(&affected),
                    &scan_bits,
                    pool_inline,
                    rebuilt_pool.as_mut_ptr(),
                    &mut have_rebuilt,
                    err,
                ));
            }
            if !mok || !have_rebuilt {
                if have_rebuilt {
                    sift_scpool_close(rebuilt_pool.as_mut_ptr());
                }
                return SiftStatus::Ok;
            }
        }

        finish_em_merge_into_pool(
            &sinfo,
            fresh,
            added_grans,
            pool_inline,
            out_pool,
            &mut rebuilt_pool,
            have_rebuilt,
            ok_out,
            err,
            |extras, em_wr| {
                sift_rs_f2a_em_merge_filtered(
                    &oldr.entity_month,
                    if affected.is_empty() {
                        ptr::null()
                    } else {
                        affected.as_ptr()
                    },
                    affected.len() as u32,
                    extras.as_ptr(),
                    extras.len() as u32,
                    em_wr,
                    err,
                )
            },
        )
    }
}

/* ---- In-place section patching (sift_refresh_try_patch) ---- */
