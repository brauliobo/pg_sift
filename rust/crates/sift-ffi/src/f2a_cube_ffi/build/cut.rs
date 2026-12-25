use super::*;

#[inline]
unsafe fn sel_run_at(
    runs: *const SiftMemberRunC,
    sel: *const u32,
    i: usize,
    excl: u16,
) -> SiftMemberRunC {
    // SAFETY: `i < nruns`.
    let s = unsafe { *sel.add(i) };
    if !runs.is_null() {
        // SAFETY: `s` is a valid run index.
        unsafe { *runs.add(s as usize) }
    } else {
        SiftMemberRunC {
            start: s as u16,
            len: 1,
            excl,
            uid: u16::MAX,
        }
    }
}

unsafe fn member_rows(
    m: *mut SiftMembershipsC,
    sel: *mut u32,
    n_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2a_bld_phase_visit(6) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let group = unsafe { (*m).head >> 31 };
    let mut n = 0usize;
    loop {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let head = unsafe { (*m).head };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *sel.add(n) = (head & (i32::MAX as u64)) as u32 };
        n += 1;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        crate::try_status!(unsafe { sift_rs_f2a_sbld_member_next(m, err) });
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if (unsafe { (*m).head } >> 31) != group || n >= SIFT_GRANULE_ROWS {
            break;
        }
    }
    *n_out = n as u32;
    SiftStatus::Ok
}

unsafe fn offer_run_topk(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    rows: &SiftScopeRowsC,
    gidx: u32,
    rn: &SiftMemberRunC,
    excl: bool,
) {
    if sp.time_leaf < 0 || (sp.flags & SIFT_SMETA_MULTISET) != 0 {
        return;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nrings = unsafe { *v.nrings } as usize;
    let start = u32::from(rn.start);
    let end = start + u32::from(rn.len);
    for r in start..end {
        let ri = r as usize;
        // SAFETY: `r < rows.n`.
        unsafe {
            if rows.time_null.is_null() || *rows.time_null.add(ri) == 0 {
                let ts = *rows.time.add(ri);
                if sift_topk_wants((*k).ring, ts) {
                    sift_topk_offer_excl((*k).ring, ts, gidx, r, excl);
                }
            }
            for q in 1..nrings {
                if ((rows.want_extra >> (q - 1)) & 1) != 0
                    && (rows.extra_null[q - 1].is_null() || *rows.extra_null[q - 1].add(ri) == 0)
                {
                    let ev = *rows.extra[q - 1].add(ri);
                    let rq = (*k).ring.add(q);
                    if sift_topk_wants(rq, ev) {
                        sift_topk_offer_excl(rq, ev, gidx, r, excl);
                    }
                }
            }
        }
    }
}

unsafe fn fold_member_cube(
    b: *mut c_void,
    k: *mut KeyAccC,
    mf: *mut SiftMemberFoldC,
    excl: bool,
    thin: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: constructs `SiftScopeGranCubeC` view into `mf`.
    let mfr = unsafe { &mut *mf };
    let gc = SiftScopeGranCubeC {
        all: if excl { &mfr.excl_all } else { &mfr.all },
        months: if excl {
            if mfr.excl_months.n > 0 {
                &mfr.excl_months
            } else {
                ptr::null()
            }
        } else if mfr.months.n > 0 {
            &mfr.months
        } else {
            ptr::null()
        },
        days: if excl {
            if mfr.excl_days.n > 0 {
                &mfr.excl_days
            } else {
                ptr::null()
            }
        } else if mfr.days.n > 0 {
            &mfr.days
        } else {
            ptr::null()
        },
        map: ptr::null(),
    };
    if !thin.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        crate::try_status!(unsafe { sift_rs_f2a_scube_merge(thin, &mfr.all, ptr::null(), err) });
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_rs_f2a_sbld_fold_gran_cube(b, k, &gc, excl, err) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn cut_apply_excl_run(
    b: *mut c_void,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    rows: *const SiftScopeRowsC,
    map: *const SiftScopeDictMapC,
    gidx: u32,
    rn: &SiftMemberRunC,
    folds: *mut SiftMemberFoldC,
    seen: *mut u32,
    pgen: u32,
    dual: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let keep_dual = dual && (sp.flags & SIFT_SMETA_NULL_FILTERED) == 0;
    if !folds.is_null() {
        let uid = usize::from(rn.uid);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { *seen.add(uid) } != pgen {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *seen.add(uid) = pgen };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let mf = unsafe { folds.add(uid) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            crate::try_status!(unsafe { fold_member_cube(b, k, mf, true, ptr::null_mut(), err) });
            if keep_dual {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let coded = !unsafe { (*k).members_unknown };
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                crate::try_status!(unsafe {
                    sift_rs_f2a_sbld_member_note(k, (*mf).member, coded, err)
                });
            }
        }
        if keep_dual {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { offer_run_topk(v, sp, k, &*rows, gidx, rn, true) };
        }
        return SiftStatus::Ok;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe {
        sift_rs_f2a_sbld_cut_excl_rows(b, k, rows, map, u32::from(rn.start), u32::from(rn.len), err)
    });
    if keep_dual {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mem = unsafe { *(*rows).member.add(usize::from(rn.start)) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let coded = !unsafe { (*k).members_unknown };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        crate::try_status!(unsafe { sift_rs_f2a_sbld_member_note(k, mem, coded, err) });
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { offer_run_topk(v, sp, k, &*rows, gidx, rn, true) };
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn granule_cut(
    b: *mut c_void,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    src: *const c_void,
    gidx: u32,
    h: &SiftScopeGranHeadC,
    skip_ord: u32,
    touched_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2a_bld_phase_visit(7) };
    *touched_out = false;
    let dual = (sp.flags & SIFT_SMETA_DUAL_EXCL) != 0;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut want_em = unsafe { em_want(v, gidx) };

    if sp.key_shard_n > 1
        && h.member.has_min_max
        && h.member.nnull == 0
        && h.member.min == h.member.max
        && !(want_em && sbld_em_in_shard(sp, h.member.min))
    {
        let mut chk = crate::f2a_cube_ffi::empty_owners();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe { spm_owners_res(v.pm, h.member.min, &mut chk, err) });
        let mut need = false;
        while !need {
            let mut o = 0u32;
            let mut more = false;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            crate::try_status!(unsafe { spm_next_res(&mut chk, &mut o, &mut more, err) });
            if !more {
                break;
            }
            need = o != skip_ord && sbld_key_in_shard(sp, o);
        }
        if !need {
            return SiftStatus::Ok;
        }
    }

    let mut rows_full = MaybeUninit::<SiftScopeRowsFullC>::zeroed();
    // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
    let rows_full = unsafe { rows_full.assume_init_mut() };
    let mut map: *const SiftScopeDictMapC = ptr::null();
    rows_full.want_filter =
        sp.row_filter || (sp.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nrings = unsafe { *v.nrings };
    for r in 1..(nrings as usize) {
        if (sp.flags & SIFT_SMETA_MULTISET) == 0 && h.extra_topk[r - 1].has_min_max {
            rows_full.want_extra |= 1u8 << (r - 1);
        }
    }
    crate::try_status!(
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2a_gran_source_rows(src, gidx, *v.caller_ptr, rows_full, &mut map, err) }
    );
    let rows = rows_full.as_rows();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    want_em = want_em && unsafe { sift_em_live(*v.em_ptr) };
    if rows.n == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *v.stats_core.add(ST_ROW_DECODES) += 1 };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { sbld_mpost_want(v, gidx) }
        && (sp.flags & SIFT_SMETA_CLUSTERED_PP) == 0
        && !(h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max)
    {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe {
            sift_rs_f2a_mpost_note_rows(
                v.mpost,
                *v.cur_part_id,
                gidx,
                rows.member,
                rows.member_null,
                rows.n,
                h,
                err,
            )
        });
    }

    let mut mset = SiftMembershipsC {
        cx: v.gran_cx,
        file: ptr::null_mut(),
        items: ptr::null_mut(),
        runs: ptr::null_mut(),
        mtab: ptr::null_mut(),
        nuniq: 0,
        nruns: 0,
        capruns: 0,
        n: 0,
        cap: 0,
        pad0: 0,
        total: 0,
        row_total: 0,
        pos: 0,
        head: u64::MAX,
        peak: 0,
        sorted: false,
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        no_uid: unsafe { *v.budget } < 512 * 1024,
        pad1: [0; 6],
        last_key: 0,
    };
    let mut first_ord = u32::MAX;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut one_key = unsafe { (*v.mask_ptr).is_null() };

    let first_owned_row = rows_full.first_owned_row;
    let mut r = if !want_em
        && rows_full.has_first_owners
        && rows_full.first_owners_pm == v.pm.cast::<c_void>().cast_const()
    {
        first_owned_row
    } else {
        0
    };
    let mut status = SiftStatus::Ok;
    while status.is_ok() && r < rows.n {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !rows.member_null.is_null() && unsafe { *rows.member_null.add(r as usize) != 0 } {
            r += 1;
            continue;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let excl = !rows.excluded.is_null() && unsafe { *rows.excluded.add(r as usize) != 0 };
        if excl && !dual {
            r += 1;
            continue;
        }
        let start = r;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let m = unsafe { *rows.member.add(r as usize) };
        let mut len = 1u32;
        while r + len < rows.n {
            let ri = (r + len) as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !rows.member_null.is_null() && unsafe { *rows.member_null.add(ri) != 0 } {
                break;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let e2 = !rows.excluded.is_null() && unsafe { *rows.excluded.add(ri) != 0 };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if e2 != excl || unsafe { *rows.member.add(ri) } != m {
                break;
            }
            len += 1;
        }
        if want_em && sbld_em_in_shard(sp, m) {
            for j in start..(start + len) {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe {
                    sift_rs_f2a_em_add_row_map(*v.em_ptr, m, rows, j, map, u8::from(excl), err)
                };
                if !status.is_ok() {
                    break;
                }
            }
            if !status.is_ok() {
                break;
            }
        }
        let mut owners = if rows_full.has_first_owners
            && rows_full.first_owners_pm == v.pm.cast::<c_void>().cast_const()
            && start == first_owned_row
        {
            SiftScopeOwnersC {
                pm: v.pm,
                pos: rows_full.first_owners_pos,
                end: rows_full.first_owners_end,
            }
        } else {
            let mut ow = crate::f2a_cube_ffi::empty_owners();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe { spm_owners_res(v.pm, m, &mut ow, err) };
            if !status.is_ok() {
                break;
            }
            ow
        };
        let mut run_idx = u32::MAX;
        loop {
            let mut ord = 0u32;
            let mut more = false;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe { spm_next_res(&mut owners, &mut ord, &mut more, err) };
            if !status.is_ok() || !more {
                break;
            }
            if first_ord == u32::MAX {
                first_ord = ord;
            } else if ord != first_ord {
                one_key = false;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if ord != skip_ord && unsafe { key_takes(v, sp, ord, gidx) } {
                if mset.no_uid {
                    for j in start..(start + len) {
                        status =
                            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                            unsafe { sift_rs_f2a_sbld_member_put(&mut mset, ord, j, excl, err) };
                        if !status.is_ok() {
                            break;
                        }
                    }
                } else {
                    if run_idx == u32::MAX {
                        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                        let uid = unsafe { sift_sbld_run_uid(&mut mset, m) };
                        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                        run_idx = unsafe { sift_sbld_run_put(&mut mset, start, len, uid, excl) };
                    }
                    status =
                        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                        unsafe { sift_rs_f2a_sbld_member_put(&mut mset, ord, run_idx, excl, err) };
                }
                if !status.is_ok() {
                    break;
                }
            }
        }
        r += len;
    }

    if !status.is_ok() {
        if !mset.file.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_host_buffile_close(mset.file) };
        }
        return status;
    }
    if mset.total == 0 {
        *touched_out = true;
        return SiftStatus::Ok;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    status = unsafe { sift_rs_f2a_sbld_member_sort(&mut mset, err) };
    if !status.is_ok() {
        if !mset.file.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_host_buffile_close(mset.file) };
        }
        return status;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2a_bld_testing_memberships(b, mset.row_total, !mset.file.is_null()) };

    let sel = if !mset.items.is_null() {
        mset.items.cast::<u32>()
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { palloc_in(v.gran_cx, size_of::<u32>() * SIFT_GRANULE_ROWS, false) }.cast::<u32>()
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let gp = mset.peak.max(sift_f2a_mcxt_mem_allocated(v.gran_cx, true))
            + size_of::<SiftMembershipsC>();
        *v.gran_peak = (*v.gran_peak).max(gp);
    }

    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let budget = unsafe { *v.budget };
    let sh_terms =
        usize::from(sp.shape.ndims) + usize::from(sp.shape.nrollups) + usize::from(sp.shape.nmeas);
    let fold_est =
        (mset.nuniq as usize) * (65536 + sh_terms * 65536 * if sp.time_leaf >= 0 { 8 } else { 1 });
    let fold_members = mset.nuniq > 0
        && mset.nuniq <= 64
        && rows.n >= mset.nuniq * 2
        && budget >= 512 * 1024
        && fold_est <= budget / 4;

    let mut folds: *mut SiftMemberFoldC = ptr::null_mut();
    let mut seen: *mut u32 = ptr::null_mut();
    let mut seen_gen = 0u32;
    if fold_members {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        status = unsafe {
            sift_rs_f2a_sbld_fold_members(
                b, rows, map, mset.runs, mset.nruns, mset.nuniq, &mut folds, err,
            )
        };
        if status.is_ok() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            seen = unsafe { palloc_in(v.gran_cx, size_of::<u32>() * (mset.nuniq as usize), true) }
                .cast::<u32>();
        }
    }

    while status.is_ok() && mset.head != u64::MAX {
        let ord = (mset.head >> 32) as u32;
        // SAFETY: cuts if full, resolves key acc, and switches partition.
        let k = match unsafe { sbld_prepare_key(b, ord, err) } {
            Ok(v) => v,
            Err(st) => {
                status = st;
                break;
            }
        };
        if (mset.head >> 31) == u64::from(ord) * 2 {
            let pgen = if fold_members {
                seen_gen += 1;
                seen_gen
            } else {
                0
            };
            while status.is_ok() && (mset.head >> 31) == u64::from(ord) * 2 {
                let mut nruns = 0u32;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe { member_rows(&mut mset, sel, &mut nruns, err) };
                if !status.is_ok() {
                    break;
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe { key_ensure_l1_excl(v, sp, k, err) };
                if !status.is_ok() {
                    break;
                }
                for i in 0..(nruns as usize) {
                    // SAFETY: resolves excluded run `i`.
                    let rn = unsafe { sel_run_at(mset.runs, sel, i, 1) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        cut_apply_excl_run(
                            b, v, sp, k, rows, map, gidx, &rn, folds, seen, pgen, dual, err,
                        )
                    };
                    if !status.is_ok() {
                        break;
                    }
                }
            }
            if !status.is_ok() {
                break;
            }
        }
        if (mset.head >> 32) != u64::from(ord) {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_f2a_sbld_ref_append(k, gidx, SIFT_SCOPE_INLINE_SCAN) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe { close_ref(b, v, k, err) };
            continue;
        }

        let mut nruns = 0u32;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        status = unsafe { member_rows(&mut mset, sel, &mut nruns, err) };
        if !status.is_ok() {
            break;
        }
        let pgen = if fold_members {
            seen_gen += 1;
            seen_gen
        } else {
            0
        };
        let mut nkey_inc = 0u32;
        for i in 0..(nruns as usize) {
            nkey_inc += if !mset.runs.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                u32::from(unsafe { (*mset.runs.add(*sel.add(i) as usize)).len })
            } else {
                1
            };
        }
        let stored = (sp.store_l0 && (one_key || nkey_inc == h.nrows))
            || (mset.head >> 32) == u64::from(ord)
            || (nkey_inc != h.nrows && nkey_inc >= scope_min_slice_rows(h.nrows));
        let independent = stored && scope_independent_slices(sp.flags, sp.time_leaf);
        if independent {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            status = unsafe { sift_rs_f2a_sbld_flush_l1(b, k, false, err) };
            if !status.is_ok() {
                break;
            }
        }
        let mut thin = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        status = unsafe { scube_init_inner(thin.as_mut_ptr(), sp.shape, err) };
        if !status.is_ok() {
            break;
        }
        loop {
            for i in 0..(nruns as usize) {
                // SAFETY: resolves included run `i`.
                let rn = unsafe { sel_run_at(mset.runs, sel, i, 0) };
                let rn = &rn;
                if fold_members {
                    let uid = usize::from(rn.uid);
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    if unsafe { *seen.add(uid) } != pgen {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { *seen.add(uid) = pgen };
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let mf = unsafe { folds.add(uid) };
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        status = unsafe {
                            fold_member_cube(
                                b,
                                k,
                                mf,
                                false,
                                if stored {
                                    thin.as_mut_ptr()
                                } else {
                                    ptr::null_mut()
                                },
                                err,
                            )
                        };
                        if !status.is_ok() {
                            break;
                        }
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let coded = !unsafe { (*k).members_unknown };
                        status =
                            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                            unsafe { sift_rs_f2a_sbld_member_note(k, (*mf).member, coded, err) };
                        if !status.is_ok() {
                            break;
                        }
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { offer_run_topk(v, sp, k, rows, gidx, rn, false) };
                } else {
                    let mut rids = [0u32; SIFT_GRANULE_ROWS];
                    let rlen = usize::from(rn.len);
                    let rstart = u32::from(rn.start);
                    for (j, rid) in rids.iter_mut().enumerate().take(rlen) {
                        *rid = rstart + (j as u32);
                    }
                    if stored {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        status = unsafe {
                            sift_rs_f2a_scube_add_rows(
                                thin.as_mut_ptr(),
                                rows,
                                rids.as_ptr(),
                                rn.len as u32,
                                map,
                                sp.bin_cut_ptr,
                                err,
                            )
                        };
                        if !status.is_ok() {
                            break;
                        }
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        sift_rs_f2a_sbld_l1_push_rows(
                            b,
                            k,
                            rows,
                            rids.as_ptr(),
                            rn.len as u32,
                            map,
                            err,
                        )
                    };
                    if !status.is_ok() {
                        break;
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let mem = unsafe { *rows.member.add(rstart as usize) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let coded = !unsafe { (*k).members_unknown };
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    status = unsafe { sift_rs_f2a_sbld_member_note(k, mem, coded, err) };
                    if !status.is_ok() {
                        break;
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { offer_run_topk(v, sp, k, rows, gidx, rn, false) };
                }
            }
            if !status.is_ok() || (mset.head >> 32) != u64::from(ord) {
                break;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe { member_rows(&mut mset, sel, &mut nruns, err) };
            if !status.is_ok() {
                break;
            }
            for i in 0..(nruns as usize) {
                nkey_inc += if !mset.runs.is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    u32::from(unsafe { (*mset.runs.add(*sel.add(i) as usize)).len })
                } else {
                    1
                };
            }
        }
        let mut slice = SIFT_SCOPE_PURE_GRANULE;
        if status.is_ok() {
            if stored {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe { store_slice(b, v, sp, gidx, thin.as_ptr(), &mut slice, err) };
            } else if nkey_inc != h.nrows {
                slice = SIFT_SCOPE_INLINE_SCAN;
            }
        }
        if status.is_ok() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_f2a_sbld_ref_append(k, gidx, slice) };
            if independent {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                status = unsafe { sift_rs_f2a_sbld_flush_l1(b, k, false, err) };
            }
        }
        if status.is_ok() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe { close_ref(b, v, k, err) };
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_scube_free(thin.as_mut_ptr()) };
    }

    if !folds.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_f2a_sbld_free_member_folds(b) };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        pfree(sel.cast::<c_void>());
        if !mset.runs.is_null() {
            pfree(mset.runs.cast::<c_void>());
        }
        if !mset.file.is_null() {
            sift_host_buffile_close(mset.file);
        }
    }
    if status.is_ok() {
        *touched_out = true;
    }
    status
}
