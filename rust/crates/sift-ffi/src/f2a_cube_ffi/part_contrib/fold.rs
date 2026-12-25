use super::*;

pub(super) struct SbldPcontribInfo {
    pub(super) track: bool,
    pub(super) has_part_ids: bool,
    pub(super) l1_full_shape: bool,
    pub(super) cur_part_id: u64,
    pub(super) cur_part_gen: u64,
    pub(super) shape: SiftScopeShapeC,
    pub(super) time_leaf: i16,
    pub(super) flags: u32,
    pub(super) run_cx: *mut HostMemCtx,
    pub(super) acc_cx: *mut HostMemCtx,
    pub(super) l1pool_limit: u64,
    pub(super) pool_budget: *mut SiftScopePoolBudgetC,
    pub(super) pcw: *mut SiftPartContribWriterC,
    pub(super) pcw_sec: *mut SiftScopeSectionC,
    pub(super) pcw_hdr: *mut SiftScopePartContribHdrC,
    pub(super) pcw_ready: bool,
    pub(super) nruns: u32,
    pub(super) nactive: u32,
    pub(super) keys: *mut *mut KeyAccC,
}

pub(super) unsafe fn sbld_pcontrib_info(b: *mut c_void) -> SbldPcontribInfo {
    // SAFETY: POD/pointer fields initialized immediately by `sift_f2a_sbld_pcontrib_info`.
    let mut info: SbldPcontribInfo = unsafe { core::mem::zeroed() };
    info.time_leaf = -1;
    // SAFETY: reads `SiftScopeBuild` pcontrib state.
    unsafe {
        sift_f2a_sbld_pcontrib_info(
            b,
            &mut info.track,
            &mut info.has_part_ids,
            &mut info.l1_full_shape,
            &mut info.cur_part_id,
            &mut info.cur_part_gen,
            &mut info.shape,
            &mut info.time_leaf,
            &mut info.flags,
            &mut info.run_cx,
            &mut info.acc_cx,
            &mut info.l1pool_limit,
            &mut info.pool_budget,
            &mut info.pcw,
            &mut info.pcw_sec,
            &mut info.pcw_hdr,
            &mut info.pcw_ready,
            &mut info.nruns,
            &mut info.nactive,
            &mut info.keys,
        );
    }
    info
}

/// FFI entrypoint for `sift_sbld_pcontrib_fold_key`.
///
/// # Safety
/// `b`, `k`, `out_pcw` (or null), and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_pcontrib_fold_key(
    b: *mut c_void,
    k: *mut KeyAccC,
    out_pcw: *mut SiftPartContribWriterC,
    key_ord: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = false };
    // SAFETY: reads `SiftScopeBuild` pcontrib state.
    let SbldPcontribInfo {
        shape,
        time_leaf,
        flags,
        pcw_sec,
        pcw_hdr,
        pcw_ready,
        ..
    } = unsafe { sbld_pcontrib_info(b) };
    if !pcw_ready {
        return SiftStatus::Ok;
    }
    // SAFETY: records phase visit and borrows `k`.
    let kr = unsafe {
        sift_f2a_phase_visit_pcontrib(9);
        &mut *k
    };
    let has_time = time_leaf >= 0;
    let dual = (flags & SIFT_SMETA_DUAL_EXCL) != 0;
    let mut lo = 0u32;
    let mut hi = 0u32;
    // SAFETY: finds entry range for `kr.ord`.
    let st = unsafe {
        sift_rs_f2a_pcontrib_key_range(
            pcw_sec.cast::<c_void>(),
            pcw_hdr,
            kr.ord,
            &mut lo,
            &mut hi,
            err,
        )
    };
    if !st.is_ok() || lo == hi {
        return st;
    }
    let esz = size_of::<SiftScopePartContribEntryC>() as u64;
    // SAFETY: `pcw_hdr` is valid.
    let dir_off = unsafe { (*pcw_hdr).dir_off };
    for i in lo..hi {
        // SAFETY: reads entry `i`.
        let e: SiftScopePartContribEntryC = match unsafe {
            crate::f2a_cube_ffi::read_pod(
                pcw_sec.cast::<c_void>(),
                dir_off + u64::from(i) * esz,
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        // SAFETY: views contribution bytes.
        let (owned, bytes) = match unsafe {
            crate::f2a_cube_ffi::bytes_view(
                pcw_sec.cast::<c_void>(),
                e.cube_off,
                u64::from(e.cube_len),
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut ex: *mut SiftKeyExclC = ptr::null_mut();
        let mut fok = false;
        // SAFETY: folds blob into `k`.
        let st = unsafe {
            sift_rs_f2a_pcontrib_fold_blob(
                bytes,
                e.cube_len,
                shape,
                has_time,
                dual,
                &mut kr.l2_all,
                &mut kr.l2_months,
                &mut kr.l2_days,
                &mut ex,
                &mut fok,
                err,
            )
        };
        // SAFETY: frees view copy.
        unsafe { pfree(owned.cast::<c_void>()) };
        if !st.is_ok() {
            if !ex.is_null() {
                // SAFETY: frees `ex`.
                unsafe { sift_pcontrib_free_excl(&mut ex) };
            }
            return st;
        }
        if !fok {
            if !ex.is_null() {
                // SAFETY: frees `ex`.
                unsafe { sift_pcontrib_free_excl(&mut ex) };
            }
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope build: damaged partition contribution",
            );
        }
        if !ex.is_null() {
            // SAFETY: ensures `kr.excl` exists and merges `ex`.
            let st = unsafe { sift_f2a_sbld_ensure_excl(b, k, err) };
            if !st.is_ok() {
                // SAFETY: frees `ex`.
                unsafe { sift_pcontrib_free_excl(&mut ex) };
                return st;
            }
            // SAFETY: merges `ex` into `kr.excl`.
            let (kex, exr) = unsafe { (&mut *kr.excl, &*ex) };
            // SAFETY: merges all.
            let mut mst = unsafe { scube_merge_inner(&mut kex.all, &exr.all, ptr::null(), err) };
            if mst.is_ok() {
                // SAFETY: merges months.
                mst = unsafe {
                    sift_rs_f2a_smonth_merge(&mut kex.months, shape, &exr.months, ptr::null(), err)
                };
            }
            if mst.is_ok() {
                // SAFETY: merges days.
                mst = unsafe {
                    sift_rs_f2a_sday_merge(&mut kex.days, shape, &exr.days, ptr::null(), err)
                };
            }
            // SAFETY: frees `ex`.
            unsafe { sift_pcontrib_free_excl(&mut ex) };
            crate::try_status!(mst);
        }
        if !out_pcw.is_null() && hi - lo >= 2 {
            // SAFETY: copies contribution into `out_pcw`.
            crate::try_status!(unsafe {
                sift_rs_f2a_pcw_copy_section(
                    out_pcw, key_ord, e.part_id, pcw_sec, e.cube_off, e.cube_len, err,
                )
            });
        }
    }
    // SAFETY: sorts `k`'s tables.
    unsafe {
        sift_smonth_sort(&kr.l2_months);
        sift_sday_sort(&kr.l2_days);
        if !kr.excl.is_null() {
            sift_smonth_sort(&(*kr.excl).months);
            sift_sday_sort(&(*kr.excl).days);
        }
        *ok_out = !out_pcw.is_null() && hi - lo >= 2;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_part_switch`.
///
/// # Safety
/// `b` and `k` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_part_switch(
    b: *mut c_void,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `SiftScopeBuild` partition fields.
    let SbldPcontribInfo {
        has_part_ids,
        l1_full_shape,
        cur_part_id,
        cur_part_gen,
        ..
    } = unsafe { sbld_pcontrib_info(b) };
    // SAFETY: `k` is valid.
    let kr = unsafe { &mut *k };
    if l1_full_shape && cur_part_gen != 0 {
        if kr.open_part_gen != 0 && kr.open_part_gen != cur_part_gen {
            // SAFETY: flushes open L1 node.
            crate::try_status!(unsafe { sift_rs_f2a_sbld_flush_l1(b, k, false, err) });
        }
        kr.open_part_gen = cur_part_gen;
    }
    if !has_part_ids || cur_part_id == 0 {
        return SiftStatus::Ok;
    }
    if kr.open_part_id == 0 {
        kr.open_part_id = cur_part_id;
        return SiftStatus::Ok;
    }
    if kr.open_part_id == cur_part_id {
        return SiftStatus::Ok;
    }
    // SAFETY: marks `b->multi_part_ids = true`.
    unsafe { sift_f2a_sbld_pcontrib_set_ready(b, true, false, false) };
    // SAFETY: flushes open L1 node.
    crate::try_status!(unsafe { sift_rs_f2a_sbld_flush_l1(b, k, false, err) });
    // SAFETY: flushes partition contribution for old partition.
    crate::try_status!(unsafe { sift_rs_f2a_sbld_pcontrib_flush_key(b, k, err) });
    kr.open_part_id = cur_part_id;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_pcontrib_prepare`.
///
/// # Safety
/// `b` and `out_pcw` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_pcontrib_prepare(
    b: *mut c_void,
    out_pcw: *mut SiftPartContribWriterC,
    pool_limit: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zeroes `out_pcw`.
    unsafe { ptr::write_bytes(out_pcw, 0, 1) };
    // SAFETY: reads `SiftScopeBuild` pcontrib state.
    let SbldPcontribInfo {
        shape,
        time_leaf,
        flags,
        run_cx,
        acc_cx,
        pool_budget,
        pcw,
        pcw_sec,
        pcw_hdr,
        nruns,
        nactive,
        keys,
        ..
    } = unsafe { sbld_pcontrib_info(b) };
    // SAFETY: `pcw` is valid.
    if !unsafe { (*pcw).inited } {
        return SiftStatus::Ok;
    }
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pcontrib(10) };
    if nruns == 0 {
        // SAFETY: switches into `acc_cx`.
        let old_cx = unsafe { sift_f2a_mcxt_switch(acc_cx) };
        let mut status = SiftStatus::Ok;
        for i in 0..(nactive as usize) {
            // SAFETY: `i < nactive`.
            let k = unsafe { *keys.add(i) };
            // SAFETY: `k` is valid.
            let kr = unsafe { &*k };
            if !kr.pcontrib_flushed {
                continue;
            }
            if kr.nrefs > 0 {
                // SAFETY: flushes open L1 node.
                status = unsafe { sift_rs_f2a_sbld_flush_l1(b, k, true, err) };
                if !status.is_ok() {
                    break;
                }
            }
            // SAFETY: flushes final partition contribution.
            status = unsafe { sift_rs_f2a_sbld_pcontrib_flush_key(b, k, err) };
            if !status.is_ok() {
                break;
            }
        }
        // SAFETY: restores context.
        unsafe { sift_f2a_mcxt_switch(old_cx) };
        crate::try_status!(status);
    }
    let has_time = time_leaf >= 0;
    let dual = (flags & SIFT_SMETA_DUAL_EXCL) != 0;
    // SAFETY: finishes `b->pcw`.
    crate::try_status!(unsafe {
        sift_rs_f2a_pcw_finish(pcw, shape, has_time, dual, false, pcw_sec, err)
    });
    let mut ready = false;
    // SAFETY: reads finished header.
    crate::try_status!(unsafe {
        sift_rs_f2a_pcontrib_read_hdr(pcw_sec.cast::<c_void>(), pcw_hdr, &mut ready, err)
    });
    // SAFETY: updates `b->pcw_ready`.
    unsafe { sift_f2a_sbld_pcontrib_set_ready(b, false, true, ready) };
    if ready {
        // SAFETY: checks `temp_file_limit`.
        let plim = if unsafe { sift_f2a_temp_file_limit() } == 0 {
            pool_limit
        } else {
            pool_limit.min(u64::from(SIFT_SCOPE_SPILL_BLK))
        };
        // SAFETY: initializes `out_pcw`.
        return unsafe { sift_rs_f2a_pcw_init_budget(out_pcw, run_cx, plim, pool_budget, err) };
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_pcontrib_merge_sources`.
///
/// # Safety
/// `job`, `pcw`, and `out_sec` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pcontrib_merge_sources(
    job: *const c_void,
    pcw: *mut SiftPartContribWriterC,
    pool_limit: u64,
    out_sec: *mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zeroes `*out_sec`.
    unsafe { ptr::write_bytes(out_sec, 0, 1) };
    let mut nsrc = 0u32;
    let mut metas: *const *const SiftScopeMetaC = ptr::null();
    let mut shape = SiftScopeShapeC::default();
    let mut time_leaf = -1i16;
    let mut has_multi = false;
    let mut pool_budget: *mut SiftScopePoolBudgetC = ptr::null_mut();
    // SAFETY: reads merge job metadata.
    crate::try_status!(unsafe {
        sift_f2a_merge_job_pcontrib_info(
            job,
            &mut nsrc,
            &mut metas,
            &mut shape,
            &mut time_leaf,
            &mut has_multi,
            &mut pool_budget,
            err,
        )
    });
    if nsrc == 0 {
        // SAFETY: frees temporary metas array if allocated.
        unsafe { pfree(metas.cast_mut().cast::<c_void>()) };
        return SiftStatus::Ok;
    }
    // SAFETY: `metas[0]` is valid.
    let m0_flags = unsafe { (*(*metas)).hdr.flags };
    if (m0_flags & SIFT_SMETA_L1_MEAS_ONLY) == 0 || !shape_needs_pcontrib(shape) || !has_multi {
        // SAFETY: frees temporary metas array.
        unsafe { pfree(metas.cast_mut().cast::<c_void>()) };
        return SiftStatus::Ok;
    }
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pcontrib(11) };

    let has_time = time_leaf >= 0;
    let dual = (m0_flags & SIFT_SMETA_DUAL_EXCL) != 0;
    let ns = nsrc as usize;
    let mut total_keys = 0u64;
    let mut pos = vec![0u32; ns];
    let mut curs: Vec<SiftPcontribCursorC> = vec![SiftPcontribCursorC::default(); ns];
    #[allow(clippy::needless_range_loop)]
    for s in 0..ns {
        // SAFETY: `s < ns`.
        let ms = unsafe { *metas.add(s) };
        // SAFETY: `ms` is valid.
        total_keys += u64::from(unsafe { (*ms).hdr.nkeys });
        // SAFETY: initializes cursor `s`.
        let st = unsafe { sift_rs_f2a_pcontrib_cursor_init(&mut curs[s], ms, err) };
        if !st.is_ok() {
            // SAFETY: frees metas array.
            unsafe { pfree(metas.cast_mut().cast::<c_void>()) };
            return st;
        }
    }

    // SAFETY: gets current context and initializes `pcw`.
    let mcxt = unsafe { sift_host_current_mcxt() };
    // SAFETY: initializes `pcw`.
    let st = unsafe { sift_rs_f2a_pcw_init_budget(pcw, mcxt, pool_limit, pool_budget, err) };
    if !st.is_ok() {
        // SAFETY: frees metas array.
        unsafe { pfree(metas.cast_mut().cast::<c_void>()) };
        return st;
    }

    let mut dst_ord = 0u32;
    let mut status = SiftStatus::Ok;
    for _step in 0..total_keys {
        let mut have = false;
        let mut min_key = 0i64;
        #[allow(clippy::needless_range_loop)]
        for s in 0..ns {
            // SAFETY: `s < ns`.
            let ms = unsafe { *metas.add(s) };
            // SAFETY: `ms` is valid.
            if pos[s] >= unsafe { (*ms).hdr.nkeys } {
                continue;
            }
            let mut r = SiftScopeL2RootC::default();
            // SAFETY: reads root `pos[s]`.
            status = unsafe { sift_f2a_scope_root_at(ms.cast::<c_void>(), pos[s], &mut r, err) };
            if !status.is_ok() {
                break;
            }
            if !have || r.scope_key < min_key {
                min_key = r.scope_key;
                have = true;
            }
        }
        if !status.is_ok() || !have {
            break;
        }
        for s in 0..ns {
            // SAFETY: `s < ns`.
            let ms = unsafe { *metas.add(s) };
            // SAFETY: `ms` is valid.
            if pos[s] >= unsafe { (*ms).hdr.nkeys } {
                continue;
            }
            let mut rbuf = SiftScopeL2RootC::default();
            // SAFETY: reads root `pos[s]`.
            status = unsafe { sift_f2a_scope_root_at(ms.cast::<c_void>(), pos[s], &mut rbuf, err) };
            if !status.is_ok() {
                break;
            }
            if rbuf.scope_key == min_key {
                let ord = pos[s];
                pos[s] += 1;
                // SAFETY: copies filtered key contributions.
                status = unsafe {
                    sift_rs_f2a_pcw_copy_key_filtered(
                        pcw,
                        dst_ord,
                        ms,
                        &rbuf,
                        ord,
                        ptr::null(),
                        0,
                        &mut curs[s],
                        false,
                        err,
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
        dst_ord += 1;
    }
    // SAFETY: frees temporary metas array.
    unsafe { pfree(metas.cast_mut().cast::<c_void>()) };
    crate::try_status!(status);
    // SAFETY: finishes `pcw`.
    unsafe { sift_rs_f2a_pcw_finish(pcw, shape, has_time, dual, true, out_sec, err) }
}

/// C-ABI export for `sift_refresh_all_parts_dirty`.
///
/// # Safety
/// `job` must be valid.
pub unsafe extern "C" fn sift_refresh_all_parts_dirty(job: *const c_void) -> bool {
    struct DirtyPartsInfo {
        parts: *const SiftScopePartMapEntryC,
        part_ids: *const u64,
        nparts: u32,
        dirty_part_ids: *const u64,
        ndirty_part_ids: u32,
    }
    // SAFETY: POD/pointer fields initialized by `sift_f2a_refresh_job_dirty_parts_info`.
    let mut info: DirtyPartsInfo = unsafe { core::mem::zeroed() };
    {
        let DirtyPartsInfo {
            parts,
            part_ids,
            nparts,
            dirty_part_ids,
            ndirty_part_ids,
        } = &mut info;
        // SAFETY: reads refresh job partition fields.
        unsafe {
            sift_f2a_refresh_job_dirty_parts_info(
                job,
                parts,
                part_ids,
                nparts,
                dirty_part_ids,
                ndirty_part_ids,
            );
        }
    }
    let DirtyPartsInfo {
        parts,
        part_ids,
        nparts,
        dirty_part_ids,
        ndirty_part_ids,
    } = info;
    if part_ids.is_null() {
        return true;
    }
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pcontrib(12) };
    for i in 0..(nparts as usize) {
        // SAFETY: `i < nparts`.
        let pgen = unsafe { (*parts.add(i)).part_gen };
        // SAFETY: `i < nparts`.
        let pid = unsafe { *part_ids.add(i) };
        let dirty = if pgen != 0 {
            // SAFETY: checks whether `pid` is in `dirty_part_ids`.
            unsafe { sift_u64_in_sorted(dirty_part_ids, ndirty_part_ids, pid) }
        } else {
            true
        };
        if !dirty {
            return false;
        }
    }
    true
}

/// FFI entrypoint for `sift_plan_drops_part_local`.
///
/// # Safety
/// `old`, `spec`, `p`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_plan_drops_part_local(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    p: *mut SiftKeyPlanC,
    force_local: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ok_out` and `p` are valid.
    let pr = unsafe {
        *ok_out = false;
        &mut *p
    };
    if !is_part_aligned(old) || pr.old.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `pr.old` is non-null.
    let (l1_first, l1_count) = unsafe { ((*pr.old).l1_first, (*pr.old).l1_count) };
    if l1_count == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pcontrib(13) };

    let n = l1_count as usize;
    let mut node_pids = vec![0u64; n];
    let mut dparts: Vec<u64> = Vec::with_capacity(n);
    for i in 0..l1_count {
        let mut nd = SiftScopeL1NodeC::default();
        // SAFETY: reads L1 node.
        crate::try_status!(unsafe {
            sift_f2a_scope_node_at(old.cast::<c_void>(), l1_first + i, &mut nd, err)
        });
        let mut pid = 0u64;
        // SAFETY: resolves partition id of node.
        crate::try_status!(unsafe { sift_rs_f2a_scope_node_part_id(old, &nd, &mut pid, err) });
        if pid == 0 {
            return SiftStatus::Ok;
        }
        node_pids[i as usize] = pid;
        // SAFETY: `i < l1_count`.
        let dn = unsafe { *pr.dirty_node.add(i as usize) };
        let dr = !pr.dirty_refs.is_null() && {
            // SAFETY: `i < l1_count`.
            unsafe { *pr.dirty_refs.add(i as usize) != 0 }
        };
        if dn || dr {
            dparts.push(pid);
        }
    }
    if dparts.is_empty() {
        return SiftStatus::Ok;
    }
    dparts.sort_unstable();
    dparts.dedup();
    let mut ncold = 0u32;
    for &pid in &node_pids {
        if dparts.binary_search(&pid).is_err() {
            ncold += 1;
        }
    }
    if ncold == 0 && !force_local {
        return SiftStatus::Ok;
    }
    // SAFETY: `old` is valid.
    let old_flags = unsafe { (*old).hdr.flags };
    if (old_flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 && ncold > 0 {
        #[cfg(feature = "testing")]
        {
            if sift_test_scope_fail_cold_contrib.load(core::sync::atomic::Ordering::Relaxed) {
                return SiftStatus::Ok;
            }
        }
        let mut shape = SiftScopeShapeC::default();
        let mut sflags = 0u32;
        // SAFETY: reads `spec->shape`.
        unsafe { sift_f2a_spec_join_info(spec, &mut shape, &mut sflags) };
        let mut kc: *mut SiftScopeCubeAccC = ptr::null_mut();
        let mut km: *mut SiftScopeMonthTableC = ptr::null_mut();
        let mut kd: *mut SiftScopeDayTableC = ptr::null_mut();
        let mut ke: *mut SiftKeyExclC = ptr::null_mut();
        let mut cok = false;
        // SAFETY: loads cold partition contributions.
        let st = unsafe {
            sift_rs_f2a_pcontrib_load_cold(
                old.cast::<c_void>(),
                pr.old,
                pr.old_ord,
                dparts.as_ptr(),
                dparts.len() as u32,
                shape,
                &mut kc,
                &mut km,
                &mut kd,
                &mut ke,
                &mut cok,
                err,
            )
        };
        if !st.is_ok() || !cok {
            // SAFETY: frees partial cold tables on failure.
            unsafe {
                if !kc.is_null() {
                    sift_scube_free(kc);
                    pfree(kc.cast::<c_void>());
                }
                if !km.is_null() {
                    sift_smonth_free(km);
                    pfree(km.cast::<c_void>());
                }
                if !kd.is_null() {
                    sift_sday_free(kd);
                    pfree(kd.cast::<c_void>());
                }
                if !ke.is_null() {
                    sift_pcontrib_free_excl(&mut ke);
                }
            }
            return st;
        }
        pr.kept_cube = kc;
        pr.kept_months = km;
        pr.kept_days = kd;
        pr.kept_excl = ke;
    }

    for (i, &pid) in node_pids.iter().enumerate() {
        if dparts.binary_search(&pid).is_ok() {
            // SAFETY: marks node dirty.
            unsafe {
                *pr.dirty_node.add(i) = true;
                if !pr.dirty_refs.is_null() {
                    *pr.dirty_refs.add(i) = 0;
                }
            }
        }
    }
    // SAFETY: allocates PG-owned `rebuilt_parts` array.
    let rp = unsafe { palloc(dparts.len() * size_of::<u64>(), false) }.cast::<u64>();
    // SAFETY: copies sorted unique dirty part ids.
    unsafe { ptr::copy_nonoverlapping(dparts.as_ptr(), rp, dparts.len()) };
    pr.rebuilt_parts = rp;
    pr.nrebuilt_parts = dparts.len() as u32;
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}
