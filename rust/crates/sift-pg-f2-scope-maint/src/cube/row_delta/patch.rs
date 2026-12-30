use super::*;
use sift_pg_base::zero::FromZeros;
unsafe fn spec_row_delta_info(
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
) -> (
    SiftScopeShapeC,
    *const [f64; 2],
    *const crate::cube::abi::SiftScopeGranSourceC,
    bool,
) {
    let mut spec_shape = SiftScopeShapeC::default();
    let mut bin_cut: *const [f64; 2] = ptr::null();
    let (mut taken_src, mut moves) = (ptr::null(), false);
    unsafe {
        sift_f2a_spec_row_delta_info(
            spec,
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
    on_loaded: impl FnOnce(&mut SiftKeySubStateC, *mut PartSubCtx) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pr = &*p;
        let mut l2: SiftKeySubStateC = FromZeros::new_zeroed();
        let lok = sift_rs_f2a_scope_load_l2_state(old, pr.old, pr.old_ord, &raw mut l2)?;
        if !lok {
            return Ok(());
        }
        let mut psub = ptr::null_mut();
        if let Err(e) = sift_rs_f2a_psub_begin(old, &*p, pr.old_ord, &l2, &mut psub) {
            sift_scope_sub_state_free(&mut l2);
            return Err(e);
        }
        on_loaded(&mut l2, psub.cast())
    }
}
unsafe fn finish_patch_plan(
    job: *mut crate::cube::abi::RustRefreshJob,
    old: *const SiftScopeMetaC,
    p: *mut SiftCubeKeyPlanC,
    l2: *mut SiftKeySubStateC,
    psub: *mut PartSubCtx,
    gone: &SiftDsetGoneC,
    dl: &mut Delta,
    patched: *mut SiftKeyNodeRecC,
    mut ok: bool,
    loss: &mut [SiftScopeSubLossC; 4],
    time_lost: &[bool; 4],
    hit_granules: u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        if ok {
            let [l0, l1, _, l3] = loss;
            status = sift_rs_f2a_scope_sub_dsets_exact(l2, gone, 0, l0, l1, l3);
        }
        if status.is_ok() && ok {
            ok = !sub_loss_any_group(&loss[0]) && !sub_loss_any_group(&loss[1]);
        }
        if status.is_ok() && ok {
            status = sift_rs_f2a_scope_repair_l2_from_l1(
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
            );
        }
        if status.is_ok() && ok {
            status = sift_rs_f2a_psub_finish(psub.cast(), gone, l2, p, &mut ok);
        }
        sift_psub_free(psub.cast());
        let keep = status.is_ok() && ok;
        dl.free_all(keep);
        if !keep {
            sift_scope_sub_state_free(l2);
            let l1_count = (*(&*p).old).l1_count as usize;
            let patched_s = sift_pg_base::guard::opt_slice(patched, l1_count);
            for i in 0..l1_count {
                let blk = patched_s[i].block;
                if !blk.is_null() {
                    pfree(blk.cast_mut());
                }
            }
            pfree(patched);
            status?;
            return Ok(false);
        }
        sift_scope_keep_l2(&mut *p, &mut *l2);
        let pr = &mut *p;
        pr.patched_nodes = patched;
        dl.rows.sort_unstable();
        if !dl.rows.is_empty() {
            let taken_p = palloc(dl.rows.len() * size_of::<u64>(), false).cast::<u64>();
            sift_pg_base::guard::copy_opt(dl.rows.as_ptr(), taken_p, dl.rows.len());
            pr.taken = taken_p;
            pr.ntaken = dl.rows.len() as u32;
        } else {
            pr.taken = ptr::null_mut();
            pr.ntaken = 0;
        }
        if !dl.slices.is_empty() {
            let slices_p = palloc(dl.slices.len() * size_of::<SiftSliceSwapC>(), false)
                .cast::<SiftSliceSwapC>();
            sift_pg_base::guard::copy_opt(dl.slices.as_ptr(), slices_p, dl.slices.len());
            pr.slices = slices_p.cast();
            pr.nslices = dl.slices.len() as u32;
        } else {
            pr.slices = ptr::null_mut();
            pr.nslices = 0;
        }
        pr.mask = palloc(size_of::<u32>(), false).cast::<u32>();
        sift_f2a_refresh_job_row_delta_update(&mut *job, u64::from(hit_granules), false, 0);
        Ok(true)
    }
}
pub(crate) unsafe fn sift_rs_f2a_scope_take_rows(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *const SiftScopePairMapC,
    d: &SiftScopeDirtyC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    taken: *const u32,
    ntaken: u32,
    live: *const u32,
    nlive: u32,
    p: *mut SiftCubeKeyPlanC,
    job: *mut crate::cube::abi::RustRefreshJob,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_row_delta(8);
        let (oldr, dr, pr) = {
            *ok_out = false;
            (&*old, d, &mut *p)
        };
        let (spec_shape, bin_cut, taken_src, moves) = spec_row_delta_info(spec);
        if !dr.rows_only
            || taken_src.is_null()
            || pr.old.is_null()
            || (oldr.hdr.flags
                & (SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_ENTITY_MONTH))
                != 0
        {
            return Ok(());
        }
        with_l2_and_psub(old, p, |l2, psub| {
            let (mut sub_granules, mut new_l0_slices) = (ptr::null_mut(), 0u32);
            sift_f2a_refresh_job_row_delta_info(job, &mut sub_granules, &mut new_l0_slices);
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
            if let Err(e) = dl.delta_part(0) {
                sift_psub_free(psub.cast());
                sift_scope_sub_state_free(l2);
                return Err(e);
            }
            let (l1_first, l1_count) = ((&*pr.old).l1_first, (&*pr.old).l1_count);
            let raw_u32_slice = |p: *const u32, n: u32| -> &[u32] {
                if n > 0 && !p.is_null() {
                    sift_pg_base::guard::opt_slice(p, n as usize)
                } else {
                    &[]
                }
            };
            let taken_s = raw_u32_slice(taken, ntaken);
            let live_s = raw_u32_slice(live, nlive);
            *ok_out = run_l1_patch_loop(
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
                |dl, nd, pat, found, loss, time_lost| {
                    take_node(
                        dl, old, nd, src, taken_s, live_s, l2, psub, pat, found, loss, time_lost,
                    )
                },
            )?;
            Ok(())
        })
    }
}
unsafe fn run_l1_patch_loop(
    job: *mut crate::cube::abi::RustRefreshJob,
    old: *const SiftScopeMetaC,
    p: *mut SiftCubeKeyPlanC,
    l2: *mut SiftKeySubStateC,
    psub: *mut PartSubCtx,
    dl: &mut Delta,
    l1_first: u32,
    l1_count: u32,
    expect_found: u32,
    gone_fn: Option<SiftDsetGoneC>,
    mut step_node: impl FnMut(
        &mut Delta,
        &SiftScopeL1NodeC,
        *mut SiftKeyNodeRecC,
        &mut u32,
        &mut [SiftScopeSubLossC; 4],
        &mut [bool; 4],
    ) -> Result<bool, sift_host::SiftError>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let patched = palloc(
            (l1_count as usize).max(1) * size_of::<SiftKeyNodeRecC>(),
            true,
        )
        .cast::<SiftKeyNodeRecC>();
        let mut loss = [SiftScopeSubLossC::default(); 4];
        let mut time_lost = [false; 4];
        let (mut found, mut ok) = (0u32, true);
        let mut step_err: Result<(), sift_host::SiftError> = Ok(());
        for i in 0..l1_count {
            if !ok {
                break;
            }
            let mut nd = SiftScopeL1NodeC::default();
            if let Err(e) = sift_f2a_scope_node_at(old, l1_first + i, &mut nd) {
                step_err = Err(e);
                break;
            }
            let pat_i = patched.add(i as usize);
            match step_node(dl, &nd, pat_i, &mut found, &mut loss, &mut time_lost) {
                Ok(v) => ok = v,
                Err(e) => {
                    step_err = Err(e);
                    break;
                }
            }
        }
        let gone = gone_fn.unwrap_or_else(|| SiftDsetGoneC {
            fn_ptr: delta_gone_cb,
            arg: ptr::from_ref(dl).cast(),
        });
        if let Err(e) = step_err {
            let _ = finish_patch_plan(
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
            );
            return Err(e);
        }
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
        )
    }
}
unsafe fn patch_mem_node(
    dl: &mut Delta,
    old: *const SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    d: &SiftScopeDirtyC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    hits: &[u32],
    l2: *mut SiftKeySubStateC,
    psub: *mut PartSubCtx,
    patched: *mut SiftKeyNodeRecC,
    found: &mut u32,
    loss: &mut [SiftScopeSubLossC; 4],
    time_lost: &mut [bool; 4],
    next_new_sid: &mut u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let l2_ref = &*l2;
        if (nd.flags & SIFT_L1_HAS_BLOOM) == 0 && nd.bloom_len > 0 {
            return Ok(false);
        }
        let (mut refs, _nr, pid) = load_node_refs_and_pid(old, nd, psub)?;
        let (l2_shape, l2_l1_sh, l2_has_time) = (l2_ref.shape, l2_ref.l1_sh, l2_ref.has_time);
        let dmems = if d.nmembers > 0 && !d.members.is_null() {
            sift_pg_base::guard::opt_slice(d.members, d.nmembers as usize)
        } else {
            &[]
        };
        let mut grans: Vec<SiftKeySubStateC> = Vec::with_capacity(SIFT_SCOPE_L1_CAP);
        let mut ok = true;
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        for gref in refs.iter_mut().take(nd.nrefs as usize) {
            if !ok || status.is_err() {
                break;
            }
            let gidx = gref.global_granule_idx;
            if hits.binary_search(&gidx).is_err() {
                continue;
            }
            let was_pure = gref.slice_id == SIFT_SCOPE_PURE_GRANULE;
            let was_sliced = gref.slice_id < SIFT_SCOPE_INLINE_SCAN;
            let mut slice = SiftScopeCubeAccC::default();
            let mut g_st = match init_sub_state_plain(l2_shape, l2_has_time) {
                Ok(v) => v,
                Err(e) => {
                    status = Err(e);
                    break;
                }
            };
            status = scube_init_inner(&raw mut slice, dl.spec_shape);
            if status.is_err() {
                sift_scope_sub_state_free(&mut g_st);
                break;
            }
            let caller_cx = sift_host_current_mcxt();
            let mut gran_cx = ptr::null_mut();
            status = sift_f2a_allocset_exact_create(
                caller_cx,
                c"scope mem patch granule".as_ptr(),
                &mut gran_cx,
            );
            if status.is_err() {
                sift_scube_free(&raw mut slice);
                sift_scope_sub_state_free(&mut g_st);
                break;
            }
            let mut rows: SiftScopeRowsFullC = FromZeros::new_zeroed();
            let rows = &mut rows;
            let mut map = ptr::null();
            status = sift_f2a_gran_source_rows(src, gidx, gran_cx, rows, &mut map);
            if status.is_err() {
                sift_f2a_mcxt_delete(gran_cx);
                sift_scube_free(&raw mut slice);
                sift_scope_sub_state_free(&mut g_st);
                break;
            }
            if !dl.sub_granules.is_null() {
                *dl.sub_granules += 1;
            }
            let rb = rows.as_rows();
            let (mut live_rows, mut rem_rows) = (0u32, 0u32);
            for r in 0..rb.n {
                let ri = r as usize;
                if !rb.excluded.is_null()
                    && sift_pg_base::guard::opt_slice(rb.excluded, rb.n as usize)[ri] != 0
                {
                    continue;
                }
                if !rb.member_null.is_null()
                    && sift_pg_base::guard::opt_slice(rb.member_null, rb.n as usize)[ri] != 0
                {
                    continue;
                }
                let mem = sift_pg_base::guard::opt_slice(rb.member, rb.n as usize)[ri];
                let mut now_owned = false;
                status = sift_rs_f2a_spm_owns_key(dl.pm, mem, dl.key, &mut now_owned);
                if status.is_err() {
                    break;
                }
                if now_owned {
                    status = scube_add_row_inner(&raw mut slice, rb, r, map, dl.bin_cut);
                    if status.is_err() {
                        break;
                    }
                    live_rows += 1;
                } else if was_pure || dmems.binary_search(&mem).is_ok() {
                    status = sift_rs_f2a_scope_fold_row(&mut g_st, rb, r, map, dl.bin_cut, false);
                    if status.is_err() {
                        break;
                    }
                    dl.rows.push((u64::from(gidx) << 16) | u64::from(r));
                    rem_rows += 1;
                }
            }
            sift_f2a_mcxt_delete(gran_cx);
            if status.is_err() {
                sift_scube_free(&raw mut slice);
                sift_scope_sub_state_free(&mut g_st);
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
                    status = put_slice_swap(dl, sid, gidx, &raw const slice);
                    gref.slice_id = sid;
                } else if !was_sliced {
                    gref.slice_id = SIFT_SCOPE_INLINE_SCAN;
                } else {
                    ok = false;
                }
            }
            sift_scube_free(&raw mut slice);
            if rem_rows > 0 {
                grans.push(g_st);
            } else {
                sift_scope_sub_state_free(&mut g_st);
            }
            *found += 1;
        }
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
        );
        status?;
        Ok(ok)
    }
}
pub(crate) unsafe fn sift_rs_f2a_scope_patch_membership(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *const SiftScopePairMapC,
    d: *const SiftScopeDirtyC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    hits: *const u32,
    nhits: u32,
    p: *mut SiftCubeKeyPlanC,
    job: *mut crate::cube::abi::RustRefreshJob,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        if d.is_null() || nhits == 0 || src.is_null() {
            return Ok(());
        }
        let (oldr, dr, pr) = (&*old, &*d, &mut *p);
        let (mut has_rows_cb, mut has_cube_cb) = (false, false);
        sift_f2a_gran_source_caps(src, &mut has_rows_cb, &mut has_cube_cb);
        if dr.rows_only
            || dr.nmembers == 0
            || pr.old.is_null()
            || !has_rows_cb
            || (oldr.hdr.flags
                & (SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_MULTISET))
                != 0
        {
            return Ok(());
        }
        for &mem in sift_pg_base::guard::opt_slice(dr.members, dr.nmembers as usize) {
            let mut owns = false;
            sift_rs_f2a_spm_owns_key(pm, mem, pr.key, &mut owns)?;
            if owns {
                return Ok(());
            }
        }
        with_l2_and_psub(old, p, |l2, psub| {
            let (spec_shape, bin_cut, taken_src, moves) = spec_row_delta_info(spec);
            let (mut sub_granules, mut cur_new_l0) = (ptr::null_mut(), 0u32);
            sift_f2a_refresh_job_row_delta_info(job, &mut sub_granules, &mut cur_new_l0);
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
            let (l1_first, l1_count) = ((&*pr.old).l1_first, (&*pr.old).l1_count);
            let hits_s = sift_pg_base::guard::opt_slice(hits, nhits as usize);
            let gone = sift_dset_gone_dirty(d);
            if run_l1_patch_loop(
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
                    )
                },
            )? {
                sift_f2a_refresh_job_row_delta_update(
                    &mut *job,
                    0,
                    true,
                    next_new_sid - oldr.hdr.nl0_slices,
                );
                *ok_out = true;
            }
            Ok(())
        })
    }
}
pub unsafe fn sift_scope_free_taken(p: *mut SiftCubeKeyPlanC) {
    unsafe {
        sift_f2a_phase_visit_row_delta(9);
        let pr = &mut *p;
        let slices = pr.slices.cast::<SiftSliceSwapC>();
        let slices_s = sift_pg_base::guard::opt_slice(slices, pr.nslices as usize);
        for i in 0..(pr.nslices as usize) {
            pfree(slices_s[i].bytes.cast::<u8>());
        }
        pfree(pr.slices);
        pfree(pr.taken);
    }
}
pub unsafe fn sift_scope_slice_swaps(
    plans: *const SiftCubeKeyPlanC,
    nplans: u32,
    nl0: u32,
) -> *mut *const SiftSliceSwapC {
    unsafe {
        sift_f2a_phase_visit_row_delta(10);
        let swap = palloc(
            (nl0 as usize).max(1) * size_of::<*const SiftSliceSwapC>(),
            true,
        )
        .cast::<*const SiftSliceSwapC>();
        for pl in sift_pg_base::guard::opt_slice(plans, nplans as usize) {
            let slices = pl.slices.cast::<SiftSliceSwapC>();
            for i in 0..(pl.nslices as usize) {
                let s = slices.add(i);
                let sid = (&*s).slice_id;
                if sid < nl0 {
                    sift_pg_base::guard::opt_slice_mut(swap, nl0 as usize)[sid as usize] = s;
                }
            }
        }
        swap
    }
}
