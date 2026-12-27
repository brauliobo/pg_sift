use super::*;

unsafe fn spec_row_delta_info(
    spec: *const c_void,
) -> (SiftScopeShapeC, *const [f64; 2], *const c_void, bool) {
    let mut spec_shape = SiftScopeShapeC::default();
    let mut bin_cut: *const [f64; 2] = ptr::null();
    let mut taken_src: *const c_void = ptr::null();
    let mut moves = false;
    // SAFETY: reads spec row-delta fields.
    unsafe {
        sift_f2a_spec_row_delta_info(
            spec.cast(),
            &mut spec_shape,
            &mut bin_cut,
            &mut taken_src,
            &mut moves,
        );
    }
    (spec_shape, bin_cut, taken_src, moves)
}

unsafe fn with_l2_and_psub(
    old: *const SiftScopeMetaC,
    p: *mut SiftCubeKeyPlanC,
    err: *mut SiftErrBuf,
    on_loaded: impl FnOnce(&mut SiftKeySubStateC, *mut c_void) -> SiftStatus,
) -> SiftStatus {
    // SAFETY: `p` is valid.
    let pr = unsafe { &*p };
    let mut l2 = MaybeUninit::<SiftKeySubStateC>::zeroed();
    let mut lok = false;
    // SAFETY: loads L2 state.
    let st = unsafe {
        sift_rs_f2a_scope_load_l2_state(old, pr.old, pr.old_ord, l2.as_mut_ptr(), &mut lok, err)
    };
    if !st.is_ok() || !lok {
        return st;
    }
    // SAFETY: `l2` is initialized when `lok` is true.
    let mut l2 = unsafe { l2.assume_init() };
    let mut psub: *mut c_void = ptr::null_mut();
    // SAFETY: starts partition subtract context.
    let st = unsafe { sift_rs_f2a_psub_begin(old, p, pr.old_ord, &l2, &mut psub, err) };
    if !st.is_ok() {
        // SAFETY: frees `l2`.
        unsafe { sift_scope_sub_state_free(&mut l2) };
        return st;
    }
    on_loaded(&mut l2, psub)
}

#[allow(clippy::too_many_arguments)]
unsafe fn finish_patch_plan(
    job: *mut c_void,
    old: *const SiftScopeMetaC,
    p: *mut SiftCubeKeyPlanC,
    l2: *mut SiftKeySubStateC,
    psub: *mut c_void,
    gone: *const SiftDsetGoneC,
    dl: &mut Delta,
    patched: *mut SiftKeyNodeRecC,
    mut ok: bool,
    loss: &mut [SiftScopeSubLossC; 4],
    time_lost: &[bool; 4],
    hit_granules: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut status = SiftStatus::Ok;
    if ok {
        let [l0, l1, _, l3] = loss;
        // SAFETY: prunes distinct sets.
        status = unsafe { sift_rs_f2a_scope_sub_dsets_exact(l2, gone, 0, l0, l1, l3, err) };
    }
    if status.is_ok() && ok {
        ok = !sub_loss_any_group(&loss[0]) && !sub_loss_any_group(&loss[1]);
    }
    if status.is_ok() && ok {
        // SAFETY: repairs L2 from L1 nodes.
        status = unsafe {
            sift_rs_f2a_scope_repair_l2_from_l1(
                old,
                p,
                patched,
                l2,
                &loss[0],
                time_lost[0],
                &loss[1],
                time_lost[1],
                &loss[2],
                time_lost[2],
                &loss[3],
                time_lost[3],
                &mut ok,
                err,
            )
        };
    }
    if status.is_ok() && ok {
        // SAFETY: finishes partition contributions.
        status = unsafe { sift_rs_f2a_psub_finish(psub.cast(), gone, l2, p, &mut ok, err) };
    }
    // SAFETY: frees partition subtract context.
    unsafe { sift_psub_free(psub.cast()) };
    let keep = status.is_ok() && ok;
    // SAFETY: cleans up `dl`.
    unsafe { dl.free_all(keep) };
    if !keep {
        // SAFETY: frees `l2` and `patched`.
        unsafe {
            sift_scope_sub_state_free(l2);
            let l1_count = (*(*p).old).l1_count as usize;
            for i in 0..l1_count {
                let blk = (*patched.add(i)).block;
                if !blk.is_null() {
                    pfree(blk.cast_mut().cast::<c_void>());
                }
            }
            pfree(patched.cast::<c_void>());
        }
        if !status.is_ok() {
            return Err(status);
        }
        return Ok(false);
    }

    // SAFETY: moves `l2` into `p`.
    unsafe { sift_scope_keep_l2(p, l2) };
    // SAFETY: `p` is valid.
    let pr = unsafe { &mut *p };
    pr.patched_nodes = patched;
    dl.rows.sort_unstable();
    if !dl.rows.is_empty() {
        // SAFETY: allocates PG-owned `taken` array.
        let taken_p = unsafe { palloc(dl.rows.len() * size_of::<u64>(), false) }.cast::<u64>();
        // SAFETY: copies sorted taken row tags.
        unsafe { ptr::copy_nonoverlapping(dl.rows.as_ptr(), taken_p, dl.rows.len()) };
        pr.taken = taken_p;
        pr.ntaken = dl.rows.len() as u32;
    } else {
        pr.taken = ptr::null_mut();
        pr.ntaken = 0;
    }
    if !dl.slices.is_empty() {
        // SAFETY: allocates PG-owned `slices` array.
        let slices_p = unsafe { palloc(dl.slices.len() * size_of::<SiftSliceSwapC>(), false) }
            .cast::<SiftSliceSwapC>();
        // SAFETY: copies slice swap records.
        unsafe { ptr::copy_nonoverlapping(dl.slices.as_ptr(), slices_p, dl.slices.len()) };
        pr.slices = slices_p.cast::<c_void>();
        pr.nslices = dl.slices.len() as u32;
    } else {
        pr.slices = ptr::null_mut();
        pr.nslices = 0;
    }
    // SAFETY: allocates sentinel 1-element mask (matches C `palloc(sizeof(uint32))`).
    pr.mask = unsafe { palloc(size_of::<u32>(), false) }.cast::<u32>();
    // SAFETY: updates testing counter on `job`.
    unsafe { sift_f2a_refresh_job_row_delta_update(job.cast(), u64::from(hit_granules), false, 0) };
    Ok(true)
}

/// FFI entrypoint for `sift_scope_take_rows`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2a_scope_take_rows(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    pm: *const SiftScopePairMapC,
    d: *const SiftScopeDirtyC,
    src: *const c_void,
    taken: *const u32,
    ntaken: u32,
    live: *const u32,
    nlive: u32,
    p: *mut SiftCubeKeyPlanC,
    job: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_row_delta(8) };
    // SAFETY: `old`, `d`, `p`, `ok_out` are valid.
    let (oldr, dr, pr) = unsafe {
        *ok_out = false;
        (&*old, &*d, &mut *p)
    };
    // SAFETY: reads spec fields.
    let (spec_shape, bin_cut, taken_src, moves) = unsafe { spec_row_delta_info(spec) };
    if !dr.rows_only
        || taken_src.is_null()
        || pr.old.is_null()
        || (oldr.hdr.flags
            & (SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_ENTITY_MONTH))
            != 0
    {
        return SiftStatus::Ok;
    }
    // SAFETY: loads L2 state, begins partition subtract context, and runs the row-delta patch.
    unsafe {
        with_l2_and_psub(old, p, err, |l2, psub| {
            let mut sub_granules: *mut u64 = ptr::null_mut();
            let mut new_l0_slices = 0u32;
            sift_f2a_refresh_job_row_delta_info(job.cast(), &mut sub_granules, &mut new_l0_slices);

            let mut dl = Delta {
                spec_shape,
                bin_cut,
                taken_src,
                moves,
                pm,
                key: pr.key,
                dsets: l2.shape.ndsets > 0,
                shape: l2.shape,
                has_time: l2.has_time,
                parts: Vec::new(),
                rows: Vec::new(),
                moved: Vec::new(),
                slices: Vec::new(),
                sub_granules,
            };
            if let Err(st) = dl.delta_part(0, err) {
                sift_psub_free(psub.cast());
                sift_scope_sub_state_free(l2);
                return st;
            }

            let (l1_first, l1_count) = ((*pr.old).l1_first, (*pr.old).l1_count);
            let raw_u32_slice = |p: *const u32, n: u32| -> &[u32] {
                if n > 0 && !p.is_null() {
                    core::slice::from_raw_parts(p, n as usize)
                } else {
                    &[]
                }
            };
            let taken_s = raw_u32_slice(taken, ntaken);
            let live_s = raw_u32_slice(live, nlive);
            crate::f2::cube::write_ok_status(
                run_l1_patch_loop(
                    job,
                    old,
                    p,
                    l2,
                    psub,
                    &mut dl,
                    l1_first,
                    l1_count,
                    ntaken,
                    None,
                    err,
                    |dl, nd, pat, found, loss, time_lost| {
                        take_node(
                            dl, old, nd, src, taken_s, live_s, l2, psub, pat, found, loss,
                            time_lost, err,
                        )
                    },
                ),
                ok_out,
            )
        })
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn run_l1_patch_loop(
    job: *mut c_void,
    old: *const SiftScopeMetaC,
    p: *mut SiftCubeKeyPlanC,
    l2: *mut SiftKeySubStateC,
    psub: *mut c_void,
    dl: &mut Delta,
    l1_first: u32,
    l1_count: u32,
    expect_found: u32,
    gone_fn: Option<SiftDsetGoneC>,
    err: *mut SiftErrBuf,
    mut step_node: impl FnMut(
        &mut Delta,
        &SiftScopeL1NodeC,
        *mut SiftKeyNodeRecC,
        &mut u32,
        &mut [SiftScopeSubLossC; 4],
        &mut [bool; 4],
    ) -> Result<bool, SiftStatus>,
) -> Result<bool, SiftStatus> {
    // SAFETY: allocates zeroed `patched` array.
    let patched = unsafe {
        palloc(
            (l1_count as usize).max(1) * size_of::<SiftKeyNodeRecC>(),
            true,
        )
    }
    .cast::<SiftKeyNodeRecC>();
    let mut loss = [SiftScopeSubLossC::default(); 4];
    let mut time_lost = [false; 4];
    let mut found = 0u32;
    let mut ok = true;
    let mut step_err = SiftStatus::Ok;
    for i in 0..l1_count {
        if !ok {
            break;
        }
        let mut nd = SiftScopeL1NodeC::default();
        // SAFETY: reads L1 node.
        let st =
            unsafe { sift_f2a_scope_node_at(old.cast::<c_void>(), l1_first + i, &mut nd, err) };
        if !st.is_ok() {
            step_err = st;
            break;
        }
        // SAFETY: `i < l1_count`.
        let pat_i = unsafe { patched.add(i as usize) };
        match step_node(dl, &nd, pat_i, &mut found, &mut loss, &mut time_lost) {
            Ok(v) => ok = v,
            Err(st) => {
                step_err = st;
                break;
            }
        }
    }
    let gone = gone_fn.unwrap_or_else(|| SiftDsetGoneC {
        fn_ptr: delta_gone_cb,
        arg: ptr::from_ref(dl).cast::<c_void>(),
    });
    if !step_err.is_ok() {
        // SAFETY: cleans up on error.
        let _ = unsafe {
            finish_patch_plan(
                job,
                old,
                p,
                l2,
                psub,
                &gone,
                dl,
                patched,
                false,
                &mut loss,
                &time_lost,
                expect_found,
                err,
            )
        };
        return Err(step_err);
    }
    // SAFETY: finishes patch plan.
    unsafe {
        finish_patch_plan(
            job,
            old,
            p,
            l2,
            psub,
            &gone,
            dl,
            patched,
            ok && found == expect_found,
            &mut loss,
            &time_lost,
            expect_found,
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn patch_mem_node(
    dl: &mut Delta,
    old: *const SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    d: &SiftScopeDirtyC,
    src: *const c_void,
    hits: &[u32],
    l2: *mut SiftKeySubStateC,
    psub: *mut c_void,
    patched: *mut SiftKeyNodeRecC,
    found: &mut u32,
    loss: &mut [SiftScopeSubLossC; 4],
    time_lost: &mut [bool; 4],
    next_new_sid: &mut u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if (nd.flags & SIFT_L1_HAS_BLOOM) == 0 && nd.bloom_len > 0 {
        return Ok(false);
    }
    // SAFETY: decodes node refs and optional partition id.
    let (mut refs, _nr, pid) = unsafe { load_node_refs_and_pid(old, nd, psub, err)? };
    // SAFETY: `l2` is valid.
    let (l2_shape, l2_l1_sh, l2_has_time) = unsafe { ((*l2).shape, (*l2).l1_sh, (*l2).has_time) };
    let dmems = if d.nmembers > 0 && !d.members.is_null() {
        // SAFETY: `d.members` has `d.nmembers` entries.
        unsafe { core::slice::from_raw_parts(d.members, d.nmembers as usize) }
    } else {
        &[]
    };
    let mut grans: Vec<SiftKeySubStateC> = Vec::with_capacity(SIFT_SCOPE_L1_CAP);
    let mut ok = true;
    let mut status = SiftStatus::Ok;

    for gref in refs.iter_mut().take(nd.nrefs as usize) {
        if !ok || !status.is_ok() {
            break;
        }
        let gidx = gref.global_granule_idx;
        if hits.binary_search(&gidx).is_err() {
            continue;
        }
        let was_pure = gref.slice_id == SIFT_SCOPE_PURE_GRANULE;
        let was_sliced = gref.slice_id < SIFT_SCOPE_INLINE_SCAN;
        let mut slice = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        // SAFETY: initializes `g_st`.
        let mut g_st = match unsafe { init_sub_state_plain(l2_shape, l2_has_time, err) } {
            Ok(v) => v,
            Err(st) => {
                status = st;
                break;
            }
        };
        // SAFETY: initializes `slice`.
        status = unsafe { scube_init_inner(slice.as_mut_ptr(), dl.spec_shape, err) };
        if !status.is_ok() {
            // SAFETY: frees `g_st`.
            unsafe { sift_scope_sub_state_free(&mut g_st) };
            break;
        }
        // SAFETY: gets current memory context.
        let caller_cx = unsafe { sift_host_current_mcxt() };
        let mut gran_cx = ptr::null_mut();
        // SAFETY: creates temporary granule context.
        status = unsafe {
            sift_f2a_allocset_exact_create(
                caller_cx,
                c"scope mem patch granule".as_ptr(),
                &mut gran_cx,
                err,
            )
        };
        if !status.is_ok() {
            // SAFETY: frees `slice` and `g_st`.
            unsafe {
                sift_scube_free(slice.as_mut_ptr());
                sift_scope_sub_state_free(&mut g_st);
            }
            break;
        }
        let mut rows = MaybeUninit::<SiftScopeRowsFullC>::zeroed();
        // SAFETY: zeroed `rows`.
        let rows = unsafe { rows.assume_init_mut() };
        let mut map: *const SiftScopeDictMapC = ptr::null();
        // SAFETY: calls `src->rows` in `gran_cx`.
        status = unsafe { sift_f2a_gran_source_rows(src, gidx, gran_cx, rows, &mut map, err) };
        if !status.is_ok() {
            // SAFETY: cleans up.
            unsafe {
                sift_f2a_mcxt_delete(gran_cx);
                sift_scube_free(slice.as_mut_ptr());
                sift_scope_sub_state_free(&mut g_st);
            }
            break;
        }
        if !dl.sub_granules.is_null() {
            // SAFETY: `sub_granules` is valid.
            unsafe { *dl.sub_granules += 1 };
        }
        let rb = rows.as_rows();
        let mut live_rows = 0u32;
        let mut rem_rows = 0u32;
        for r in 0..rb.n {
            let ri = r as usize;
            if !rb.excluded.is_null() {
                // SAFETY: `ri < rb.n`.
                if unsafe { *rb.excluded.add(ri) != 0 } {
                    continue;
                }
            }
            if !rb.member_null.is_null() {
                // SAFETY: `ri < rb.n`.
                if unsafe { *rb.member_null.add(ri) != 0 } {
                    continue;
                }
            }
            // SAFETY: `ri < rb.n`.
            let mem = unsafe { *rb.member.add(ri) };
            let mut now_owned = false;
            // SAFETY: checks ownership in current pairmap.
            status = unsafe { sift_rs_f2a_spm_owns_key(dl.pm, mem, dl.key, &mut now_owned, err) };
            if !status.is_ok() {
                break;
            }
            if now_owned {
                // SAFETY: adds live row to `slice`.
                status =
                    unsafe { scube_add_row_inner(slice.as_mut_ptr(), rb, r, map, dl.bin_cut, err) };
                if !status.is_ok() {
                    break;
                }
                live_rows += 1;
            } else if was_pure || dmems.binary_search(&mem).is_ok() {
                // SAFETY: folds removed row into `g_st`.
                status = unsafe {
                    sift_rs_f2a_scope_fold_row(&mut g_st, rb, r, map, dl.bin_cut, false, err)
                };
                if !status.is_ok() {
                    break;
                }
                dl.rows.push((u64::from(gidx) << 16) | u64::from(r));
                rem_rows += 1;
            }
        }
        // SAFETY: deletes temporary granule context.
        unsafe { sift_f2a_mcxt_delete(gran_cx) };
        if !status.is_ok() {
            // SAFETY: frees `slice` and `g_st`.
            unsafe {
                sift_scube_free(slice.as_mut_ptr());
                sift_scope_sub_state_free(&mut g_st);
            }
            break;
        }
        if live_rows == 0 {
            ok = false;
        } else if rem_rows > 0 && live_rows < rb.n {
            let ms = min_slice_rows(rb.n);
            if live_rows >= ms {
                let sid = if was_sliced {
                    gref.slice_id
                } else {
                    let s = *next_new_sid;
                    *next_new_sid += 1;
                    s
                };
                // SAFETY: writes slice swap record.
                status = unsafe { put_slice_swap(dl, sid, gidx, slice.as_ptr(), err) };
                gref.slice_id = sid;
            } else if !was_sliced {
                gref.slice_id = SIFT_SCOPE_INLINE_SCAN;
            } else {
                ok = false;
            }
        }
        // SAFETY: frees `slice`.
        unsafe { sift_scube_free(slice.as_mut_ptr()) };
        if rem_rows > 0 {
            grans.push(g_st);
        } else {
            // SAFETY: frees empty `g_st`.
            unsafe { sift_scope_sub_state_free(&mut g_st) };
        }
        *found += 1;
    }

    // SAFETY: applies node patch, partition state update, L2 updates, and frees buffers.
    unsafe {
        apply_node_patch_and_sub(
            old,
            nd,
            l2,
            psub,
            pid,
            l2_l1_sh,
            l2_has_time,
            &mut grans,
            None,
            refs.as_ptr(),
            loss,
            time_lost,
            patched,
            &mut status,
            &mut ok,
            err,
        );
    }
    if !status.is_ok() {
        return Err(status);
    }
    Ok(ok)
}

/// FFI entrypoint for `sift_scope_patch_membership`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2a_scope_patch_membership(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    pm: *const SiftScopePairMapC,
    d: *const SiftScopeDirtyC,
    src: *const c_void,
    hits: *const u32,
    nhits: u32,
    p: *mut SiftCubeKeyPlanC,
    job: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = false };
    if d.is_null() || nhits == 0 || src.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `old`, `d`, `p` are valid.
    let (oldr, dr, pr) = unsafe { (&*old, &*d, &mut *p) };
    let mut has_rows_cb = false;
    let mut has_cube_cb = false;
    // SAFETY: checks `src->rows`.
    unsafe { sift_f2a_gran_source_caps(src.cast(), &mut has_rows_cb, &mut has_cube_cb) };
    if dr.rows_only
        || dr.nmembers == 0
        || pr.old.is_null()
        || !has_rows_cb
        || (oldr.hdr.flags
            & (SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_MULTISET))
            != 0
    {
        return SiftStatus::Ok;
    }
    for m in 0..(dr.nmembers as usize) {
        // SAFETY: `m < dr.nmembers`.
        let mem = unsafe { *dr.members.add(m) };
        let mut owns = false;
        // SAFETY: checks pure removal invariant.
        crate::try_status!(unsafe { sift_rs_f2a_spm_owns_key(pm, mem, pr.key, &mut owns, err) });
        if owns {
            return SiftStatus::Ok;
        }
    }
    // SAFETY: loads L2 state, begins partition subtract context, and runs membership patch.
    unsafe {
        with_l2_and_psub(old, p, err, |l2, psub| {
            let (spec_shape, bin_cut, taken_src, moves) = spec_row_delta_info(spec);
            let mut sub_granules: *mut u64 = ptr::null_mut();
            let mut cur_new_l0 = 0u32;
            sift_f2a_refresh_job_row_delta_info(job.cast(), &mut sub_granules, &mut cur_new_l0);
            let mut next_new_sid = oldr.hdr.nl0_slices + cur_new_l0;

            let mut dl = Delta {
                spec_shape,
                bin_cut,
                taken_src,
                moves,
                pm,
                key: pr.key,
                dsets: false,
                shape: l2.shape,
                has_time: l2.has_time,
                parts: Vec::new(),
                rows: Vec::new(),
                moved: Vec::new(),
                slices: Vec::new(),
                sub_granules,
            };

            let (l1_first, l1_count) = ((*pr.old).l1_first, (*pr.old).l1_count);
            let hits_s = core::slice::from_raw_parts(hits, nhits as usize);
            let gone = sift_dset_gone_dirty(d);
            match run_l1_patch_loop(
                job,
                old,
                p,
                l2,
                psub,
                &mut dl,
                l1_first,
                l1_count,
                nhits,
                Some(gone),
                err,
                |dl, nd, pat, found, loss, time_lost| {
                    patch_mem_node(
                        dl,
                        old,
                        nd,
                        dr,
                        src,
                        hits_s,
                        l2,
                        psub,
                        pat,
                        found,
                        loss,
                        time_lost,
                        &mut next_new_sid,
                        err,
                    )
                },
            ) {
                Ok(true) => {
                    sift_f2a_refresh_job_row_delta_update(
                        job.cast(),
                        0,
                        true,
                        next_new_sid - oldr.hdr.nl0_slices,
                    );
                    *ok_out = true;
                    SiftStatus::Ok
                }
                Ok(false) => SiftStatus::Ok,
                Err(st) => st,
            }
        })
    }
}

/// C-ABI export for `sift_scope_free_taken`.
///
/// # Safety
/// `p` must be valid.
pub unsafe fn sift_scope_free_taken(p: *mut SiftCubeKeyPlanC) {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_row_delta(9) };
    // SAFETY: `p` is valid.
    let pr = unsafe { &mut *p };
    let slices = pr.slices.cast::<SiftSliceSwapC>();
    for i in 0..(pr.nslices as usize) {
        // SAFETY: `i < pr.nslices`.
        unsafe { pfree((*slices.add(i)).bytes.cast::<c_void>()) };
    }
    // SAFETY: frees `slices` and `taken` arrays.
    unsafe {
        pfree(pr.slices);
        pfree(pr.taken.cast::<c_void>());
    }
}

/// C-ABI export for `sift_scope_slice_swaps`.
///
/// # Safety
/// `plans` must be valid for `nplans` entries.
pub unsafe fn sift_scope_slice_swaps(
    plans: *const SiftCubeKeyPlanC,
    nplans: u32,
    nl0: u32,
) -> *mut *const SiftSliceSwapC {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_row_delta(10) };
    // SAFETY: allocates zeroed swap pointer table in PG context.
    let swap = unsafe {
        palloc(
            (nl0 as usize).max(1) * size_of::<*const SiftSliceSwapC>(),
            true,
        )
    }
    .cast::<*const SiftSliceSwapC>();
    for p in 0..(nplans as usize) {
        // SAFETY: `p < nplans`.
        let pl = unsafe { &*plans.add(p) };
        let slices = pl.slices.cast::<SiftSliceSwapC>();
        for i in 0..(pl.nslices as usize) {
            // SAFETY: `i < pl.nslices`.
            let s = unsafe { slices.add(i) };
            // SAFETY: `s` is valid.
            let sid = unsafe { (*s).slice_id };
            if sid < nl0 {
                // SAFETY: `sid < nl0`.
                unsafe { *swap.add(sid as usize) = s };
            }
        }
    }
    swap
}
