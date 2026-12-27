use super::*;

#[allow(clippy::too_many_arguments)]
unsafe fn rebuild_affected_em(
    job: *const c_void,
    snap: &SiftRefreshJobSnapC,
    sinfo: &SiftRefreshSpecInfoC,
    src: *const c_void,
    affected: Option<&[i64]>,
    scan_bits: &[u64],
    pool_inline: u64,
    out_pool: *mut SiftScopePoolC,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *ok_out = false;
    let has_time = sinfo.time_leaf >= 0;
    let dual = (sinfo.flags & SIFT_SMETA_DUAL_EXCL) != 0;
    let filt = (sinfo.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0;
    // SAFETY: gets current context and creates `em_cx` and `gcx`.
    let cur_cx = unsafe { sift_host_current_mcxt() };
    let mut em_cx: *mut HostMemCtx = ptr::null_mut();
    let mut gcx: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: creates `em_cx`.
    crate::try_status!(unsafe {
        sift_f2a_allocset_create(cur_cx, c"scope refresh em".as_ptr(), &mut em_cx, err)
    });
    // SAFETY: creates `gcx`.
    let st = unsafe {
        sift_f2a_allocset_create(em_cx, c"scope refresh em gran".as_ptr(), &mut gcx, err)
    };
    if !st.is_ok() {
        // SAFETY: deletes `em_cx`.
        unsafe { sift_f2a_mcxt_delete(em_cx) };
        return st;
    }

    let mut acc = ptr::null_mut();
    // SAFETY: begins entity-month accumulator.
    let st = unsafe {
        sift_rs_f2a_em_begin(
            em_cx,
            sinfo.shape,
            sinfo.bin_cut_ptr,
            sinfo.em_budget,
            0,
            &mut acc,
            err,
        )
    };
    if !st.is_ok() {
        // SAFETY: deletes `em_cx`.
        unsafe { sift_f2a_mcxt_delete(em_cx) };
        return st;
    }

    let mut has_rows = false;
    let mut has_cube = false;
    // SAFETY: queries `src` capabilities.
    unsafe { sift_f2a_gran_source_caps(src.cast(), &mut has_rows, &mut has_cube) };

    let mut status = SiftStatus::Ok;
    let mut aborted_no_rows = false;
    for (w, &bits_init) in scan_bits.iter().enumerate() {
        let mut bits = bits_init;
        while bits != 0 {
            let g = (w as u32) * 64 + bits.trailing_zeros();
            bits &= bits - 1;
            // SAFETY: switches into `gcx`.
            let prev_cx = unsafe { sift_f2a_mcxt_switch(gcx) };
            // SAFETY: checks interrupts.
            status = unsafe { sift_host_check_interrupts(err) };
            if status.is_ok() {
                if !snap.part_ids.is_null() {
                    // SAFETY: sets owning partition id for `g`.
                    let pid = unsafe {
                        sift_scope_part_id_in(
                            snap.parts,
                            snap.base_order,
                            snap.part_ids,
                            snap.nparts,
                            g,
                        )
                    };
                    // SAFETY: updates accumulator partition ID.
                    unsafe { sift_em_set_part(acc, pid) };
                }
                let mut h = MaybeUninit::<SiftScopeGranHeadC>::zeroed();
                // SAFETY: reads granule head `g`.
                status = unsafe { sift_f2a_gran_source_head(src, g, h.as_mut_ptr(), err) };
                if status.is_ok() {
                    // SAFETY: initialized above.
                    let h = unsafe { h.assume_init() };
                    if h.nrows > 0 {
                        let single_mem = h.member.has_min_max
                            && h.member.nnull == 0
                            && h.member.min == h.member.max;
                        let all_live = !filt || (h.has_filter_zone && h.filter.nnull == h.nrows);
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
                            // SAFETY: folds whole single-member granule.
                            status = unsafe {
                                em_fold_whole(
                                    acc,
                                    src,
                                    g,
                                    &h,
                                    has_time,
                                    u8::from(all_excl),
                                    has_rows,
                                    &mut handled,
                                    err,
                                )
                            };
                            if status.is_ok() && handled {
                                // SAFETY: bumps optional SIFT_TESTING counter.
                                unsafe {
                                    sift_f2a_rjob_add_stats(
                                        (job.cast_mut()).cast(),
                                        0,
                                        0,
                                        0,
                                        u64::from(h.nrows),
                                    )
                                };
                            }
                        }
                        if status.is_ok() && !handled && (!all_excl || dual) && !has_rows {
                            aborted_no_rows = true;
                        } else if status.is_ok() && !handled && (!all_excl || dual) {
                            let mut rows = MaybeUninit::<SiftScopeRowsFullC>::zeroed();
                            // SAFETY: sets `want_filter`.
                            let rows = unsafe {
                                (*rows.as_mut_ptr()).want_filter = filt || sinfo.row_filter;
                                rows.assume_init_mut()
                            };
                            let mut map = ptr::null();
                            // SAFETY: decodes granule rows.
                            status = unsafe {
                                sift_f2a_gran_source_rows_direct(src, g, rows, &mut map, err)
                            };
                            if status.is_ok() {
                                let rb = rows.as_rows();
                                // SAFETY: bumps optional SIFT_TESTING counter.
                                unsafe {
                                    sift_f2a_rjob_add_stats(
                                        (job.cast_mut()).cast(),
                                        0,
                                        0,
                                        0,
                                        u64::from(rb.n),
                                    )
                                };
                                for r in 0..rb.n {
                                    let ri = r as usize;
                                    let excl = !rb.excluded.is_null() && {
                                        // SAFETY: `ri < rb.n`.
                                        unsafe { *rb.excluded.add(ri) != 0 }
                                    };
                                    if !rb.member_null.is_null()
                                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                        && unsafe { *rb.member_null.add(ri) != 0 }
                                    {
                                        continue;
                                    }
                                    if excl && !dual {
                                        continue;
                                    }
                                    // SAFETY: `ri < rb.n`.
                                    let mem = unsafe { *rb.member.add(ri) };
                                    if affected.is_some_and(|a| a.binary_search(&mem).is_err()) {
                                        continue;
                                    }
                                    // SAFETY: folds row into accumulator.
                                    status = unsafe {
                                        sift_rs_f2a_em_add_row_map(
                                            acc,
                                            mem,
                                            rb,
                                            r,
                                            map,
                                            u8::from(excl),
                                            err,
                                        )
                                    };
                                    if !status.is_ok() {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // SAFETY: restores context and resets `gcx`.
            unsafe {
                sift_f2a_mcxt_switch(prev_cx);
                sift_f2a_mcxt_reset(gcx);
            }
            if !status.is_ok() || aborted_no_rows {
                break;
            }
        }
        if !status.is_ok() || aborted_no_rows {
            break;
        }
    }

    if !status.is_ok() || aborted_no_rows {
        // SAFETY: drops accumulator and deletes `em_cx`.
        unsafe {
            sift_em_drop(acc);
            sift_f2a_mcxt_delete(em_cx);
        }
        return status;
    }

    // SAFETY: initializes `out_pool` and finishes accumulator into it.
    let st = unsafe { sift_rs_f2a_scpool_init(out_pool, cur_cx, pool_inline, err) };
    if !st.is_ok() {
        // SAFETY: drops accumulator and deletes `em_cx`.
        unsafe {
            sift_em_drop(acc);
            sift_f2a_mcxt_delete(em_cx);
        }
        return st;
    }
    let mut wr = crate::f2::cube::pool_writer(out_pool, false);
    let mut ok = false;
    // SAFETY: finishes accumulator.
    let st = unsafe {
        sift_rs_f2a_em_finish(acc, ptr::from_mut(&mut wr).cast::<c_void>(), &mut ok, err)
    };
    if !st.is_ok() || !ok {
        // SAFETY: closes `out_pool`.
        unsafe { sift_scpool_close(out_pool) };
    }
    // SAFETY: deletes `em_cx`.
    unsafe { sift_f2a_mcxt_delete(em_cx) };
    if st.is_ok() {
        *ok_out = ok;
    }
    st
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
    let mut extras = Vec::with_capacity(2);
    if have_rebuilt {
        // SAFETY: `rebuilt_pool` was initialized.
        let rlen = unsafe { (*rebuilt_pool.as_ptr()).len };
        if rlen > 0 {
            // SAFETY: captures section view of `rebuilt_pool`.
            extras.push(unsafe { sift_scpool_section(rebuilt_pool.as_ptr()) });
        }
    }
    // SAFETY: `fresh` is valid.
    let fresh_em = unsafe { (*fresh).entity_month };
    if added_grans > 0 && fresh_em.len > 0 && extras.len() < 2 {
        extras.push(fresh_em);
    }
    // SAFETY: initializes `out_pool`.
    let cur_cx = unsafe { sift_host_current_mcxt() };
    // SAFETY: initializes `out_pool` in current context.
    let st = unsafe { sift_rs_f2a_scpool_init(out_pool, cur_cx, pool_inline, err) };
    if !st.is_ok() {
        if have_rebuilt {
            // SAFETY: closes `rebuilt_pool`.
            unsafe { sift_scpool_close(rebuilt_pool.as_mut_ptr()) };
        }
        return st;
    }
    // SAFETY: sets borrow source on `out_pool`.
    unsafe {
        (*out_pool).borrow_source = if !sinfo.output.is_null() {
            (*sinfo.output).borrow_source
        } else {
            ptr::null()
        };
    }
    let mut em_wr = crate::f2::cube::pool_writer(out_pool, true);
    let st = merge_fn(&extras, &mut em_wr);
    if have_rebuilt {
        // SAFETY: closes `rebuilt_pool`.
        unsafe { sift_scpool_close(rebuilt_pool.as_mut_ptr()) };
    }
    if st.is_ok() {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
    }
    st
}

/// FFI entrypoint for `sift_refresh_part_local_em`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2a_refresh_part_local_em(
    job: *const c_void,
    fresh: *const SiftScopeMetaC,
    src: *const c_void,
    added_grans: u64,
    pool_inline: u64,
    out_pool: *mut SiftScopePoolC,
    repair_all: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes `*ok_out`.
    unsafe { *ok_out = false };
    let mut snap = MaybeUninit::<SiftRefreshJobSnapC>::zeroed();
    let mut sinfo = MaybeUninit::<SiftRefreshSpecInfoC>::zeroed();
    // SAFETY: reads job snapshot and spec info.
    let (snap, sinfo) = unsafe {
        sift_f2a_rjob_get(job.cast(), snap.as_mut_ptr());
        sift_f2a_rjob_spec_info(job.cast(), sinfo.as_mut_ptr());
        (snap.assume_init(), sinfo.assume_init())
    };
    let nwords = (u64::from(snap.all_lo).div_ceil(64) as usize).max(1);
    let mut scan_bits = vec![0u64; nwords];
    let mut any_live_dirty = false;
    for (p, pe) in unsafe { sift_pg_base::guard::opt_slice(snap.parts, snap.nparts as usize) }
        .iter()
        .enumerate()
    {
        if pe.part_gen == 0 || pe.base_granule_idx >= snap.all_lo {
            continue;
        }
        if !repair_all {
            // SAFETY: `p < snap.nparts`.
            let pid = unsafe { *snap.part_ids.add(p) };
            // SAFETY: checks if `pid` is dirty.
            if pid == 0
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                || !unsafe { sift_u64_in_sorted(snap.dirty_part_ids, snap.ndirty_part_ids, pid) }
            {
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
        // SAFETY: rebuilds entity-month summary for dirty live granules.
        let st = unsafe {
            rebuild_affected_em(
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
            )
        };
        if !st.is_ok() || !have_rebuilt {
            return st;
        }
    }
    // SAFETY: initializes `out_pool` and merges extras/old into it.
    unsafe {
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
                    // SAFETY: merges rebuilt + fresh sections.
                    sift_rs_f2a_em_merge_sections(
                        extras.as_ptr(),
                        extras.len() as u32,
                        em_wr.cast::<c_void>(),
                        err,
                    )
                } else {
                    // SAFETY: merges old (filtering dirty parts) with extras.
                    sift_rs_f2a_em_merge_filtered_parts(
                        &(*snap.old).entity_month,
                        ptr::null(),
                        0,
                        snap.dirty_part_ids,
                        snap.ndirty_part_ids,
                        extras.as_ptr(),
                        extras.len() as u32,
                        em_wr.cast::<c_void>(),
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
    job: *const c_void,
    fresh: *const SiftScopeMetaC,
    src: *const c_void,
    live_old_grans: u64,
    added_grans: u64,
    pool_inline: u64,
    out_pool: *mut SiftScopePoolC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes `*ok_out`.
    unsafe { *ok_out = false };
    let mut snap = MaybeUninit::<SiftRefreshJobSnapC>::zeroed();
    let mut sinfo = MaybeUninit::<SiftRefreshSpecInfoC>::zeroed();
    // SAFETY: reads job snapshot and spec info.
    let (snap, sinfo) = unsafe {
        sift_f2a_rjob_get(job.cast(), snap.as_mut_ptr());
        sift_f2a_rjob_spec_info(job.cast(), sinfo.as_mut_ptr());
        (snap.assume_init(), sinfo.assume_init())
    };
    // SAFETY: `snap.old` is valid.
    let oldr = unsafe { &*snap.old };
    if !snap.part_ids.is_null() && snap.ndirty_part_ids > 0 {
        let mut has_parts = false;
        // SAFETY: checks if old entity_month carries partition tags.
        crate::try_status!(unsafe {
            sift_rs_f2a_em_has_parts(&oldr.entity_month, &mut has_parts, err)
        });
        if has_parts {
            // SAFETY: delegates to partition-local refresh.
            return unsafe {
                sift_rs_f2a_refresh_part_local_em(
                    job,
                    fresh,
                    src,
                    added_grans,
                    pool_inline,
                    out_pool,
                    false,
                    ok_out,
                    err,
                )
            };
        }
    }

    let mut old_entries = 0u32;
    // SAFETY: counts old entries.
    crate::try_status!(unsafe {
        sift_rs_f2a_em_nentries(&oldr.entity_month, &mut old_entries, err)
    });
    let mut affected = Vec::new();
    let mut cok = false;
    // SAFETY: collects affected entities.
    let st = unsafe {
        em_collect_affected_ents(&snap, fresh, added_grans, &mut affected, &mut cok, err)
    };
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
        // SAFETY: marks granules containing affected entities.
        crate::try_status!(unsafe {
            em_mark_affected_granules(
                &snap,
                src,
                &affected,
                live_old_grans,
                &mut scan_bits,
                &mut mok,
                err,
            )
        });
        if mok {
            // SAFETY: rebuilds entity-month entries for `affected`.
            crate::try_status!(unsafe {
                rebuild_affected_em(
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
                )
            });
        }
        if !mok || !have_rebuilt {
            if have_rebuilt {
                // SAFETY: closes `rebuilt_pool`.
                unsafe { sift_scpool_close(rebuilt_pool.as_mut_ptr()) };
            }
            return SiftStatus::Ok;
        }
    }
    // SAFETY: initializes `out_pool` and merges filtered old + extras.
    unsafe {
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
                // SAFETY: merges old (filtering `affected`) with `extras`.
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
                    em_wr.cast::<c_void>(),
                    err,
                )
            },
        )
    }
}

/* ---- In-place section patching (sift_refresh_try_patch) ---- */
