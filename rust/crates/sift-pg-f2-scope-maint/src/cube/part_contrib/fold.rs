use super::*;
#[derive(Default)]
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
pub(super) unsafe fn sbld_pcontrib_info(
    b: *mut crate::cube::abi::RustScopeBuild,
) -> SbldPcontribInfo {
    let mut info = SbldPcontribInfo {
        time_leaf: -1,
        ..Default::default()
    };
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
pub unsafe fn sift_rs_f2a_sbld_pcontrib_fold_key(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    out_pcw: *mut SiftPartContribWriterC,
    key_ord: u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        let SbldPcontribInfo {
            shape,
            time_leaf,
            flags,
            pcw_sec,
            pcw_hdr,
            pcw_ready,
            ..
        } = sbld_pcontrib_info(b);
        if !pcw_ready {
            return Ok(());
        }
        let kr = {
            sift_f2a_phase_visit_pcontrib(9);
            &mut *k
        };
        let has_time = time_leaf >= 0;
        let dual = (flags & SIFT_SMETA_DUAL_EXCL) != 0;
        let mut lo = 0u32;
        let mut hi = 0u32;
        let st = sift_rs_f2a_pcontrib_key_range(pcw_sec, &*pcw_hdr, kr.ord, &mut lo, &mut hi);
        if !st.is_ok() || lo == hi {
            return st;
        }
        let esz = size_of::<SiftScopePartContribEntryC>() as u64;
        let dir_off = (*pcw_hdr).dir_off;
        for i in lo..hi {
            let e: SiftScopePartContribEntryC =
                (crate::f2::cube::read_pod(pcw_sec, dir_off + u64::from(i) * esz))?;
            let (owned, bytes) =
                (crate::f2::cube::bytes_view(pcw_sec, e.cube_off, u64::from(e.cube_len)))?;
            let mut ex = ptr::null_mut();
            let mut fok = false;
            let st = sift_rs_f2a_pcontrib_fold_blob(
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
            );
            pfree(owned);
            if !st.is_ok() {
                if !ex.is_null() {
                    sift_pcontrib_free_excl(&mut ex);
                }
                return st;
            }
            if !fok {
                if !ex.is_null() {
                    sift_pcontrib_free_excl(&mut ex);
                }
                return Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "scope build: damaged partition contribution",
                ));
            }
            if !ex.is_null() {
                let st = sift_f2a_sbld_ensure_excl(b, k);
                if !st.is_ok() {
                    sift_pcontrib_free_excl(&mut ex);
                    return st;
                }
                let (kex, exr) = (&mut *kr.excl, &*ex);
                let mut mst = scube_merge_inner(&mut kex.all, &exr.all, ptr::null());
                if mst.is_ok() {
                    mst =
                        sift_rs_f2a_smonth_merge(&mut kex.months, shape, &exr.months, ptr::null());
                }
                if mst.is_ok() {
                    mst = sift_rs_f2a_sday_merge(&mut kex.days, shape, &exr.days, ptr::null());
                }
                sift_pcontrib_free_excl(&mut ex);
                mst?;
            }
            if !out_pcw.is_null() && hi - lo >= 2 {
                sift_rs_f2a_pcw_copy_section(
                    out_pcw, key_ord, e.part_id, pcw_sec, e.cube_off, e.cube_len,
                )?;
            }
        }

        sift_smonth_sort(&kr.l2_months);
        sift_sday_sort(&kr.l2_days);
        if !kr.excl.is_null() {
            sift_smonth_sort(&(*kr.excl).months);
            sift_sday_sort(&(*kr.excl).days);
        }
        *ok_out = !out_pcw.is_null() && hi - lo >= 2;

        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_sbld_part_switch(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let SbldPcontribInfo {
            has_part_ids,
            l1_full_shape,
            cur_part_id,
            cur_part_gen,
            ..
        } = sbld_pcontrib_info(b);
        let kr = &mut *k;
        if l1_full_shape && cur_part_gen != 0 {
            if kr.open_part_gen != 0 && kr.open_part_gen != cur_part_gen {
                sift_rs_f2a_sbld_flush_l1(b, k, false)?;
            }
            kr.open_part_gen = cur_part_gen;
        }
        if !has_part_ids || cur_part_id == 0 {
            return Ok(());
        }
        if kr.open_part_id == 0 {
            kr.open_part_id = cur_part_id;
            return Ok(());
        }
        if kr.open_part_id == cur_part_id {
            return Ok(());
        }
        sift_f2a_sbld_pcontrib_set_ready(&mut *b, true, false, false);
        sift_rs_f2a_sbld_flush_l1(b, k, false)?;
        sift_rs_f2a_sbld_pcontrib_flush_key(b, k)?;
        kr.open_part_id = cur_part_id;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_sbld_pcontrib_prepare(
    b: *mut crate::cube::abi::RustScopeBuild,
    out_pcw: *mut SiftPartContribWriterC,
    pool_limit: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out_pcw = sift_pg_base::zero::FromZeros::new_zeroed();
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
        } = sbld_pcontrib_info(b);
        if !(*pcw).inited {
            return Ok(());
        }
        sift_f2a_phase_visit_pcontrib(10);
        if nruns == 0 {
            let old_cx = sift_f2a_mcxt_switch(acc_cx);
            let mut status: Result<(), sift_host::SiftError> = Ok(());
            for &k in sift_pg_base::guard::opt_slice(keys, nactive as usize) {
                let kr = &*k;
                if !kr.pcontrib_flushed {
                    continue;
                }
                if kr.nrefs > 0 {
                    status = sift_rs_f2a_sbld_flush_l1(b, k, true);
                    if !status.is_ok() {
                        break;
                    }
                }
                status = sift_rs_f2a_sbld_pcontrib_flush_key(b, k);
                if !status.is_ok() {
                    break;
                }
            }
            sift_f2a_mcxt_switch(old_cx);
            status?;
        }
        let has_time = time_leaf >= 0;
        let dual = (flags & SIFT_SMETA_DUAL_EXCL) != 0;
        sift_rs_f2a_pcw_finish(pcw, shape, has_time, dual, false, pcw_sec)?;
        let mut ready = false;
        sift_rs_f2a_pcontrib_read_hdr(pcw_sec, pcw_hdr, &mut ready)?;
        sift_f2a_sbld_pcontrib_set_ready(&mut *b, false, true, ready);
        if ready {
            let plim = if sift_f2a_temp_file_limit() == 0 {
                pool_limit
            } else {
                pool_limit.min(u64::from(SIFT_SCOPE_SPILL_BLK))
            };
            return sift_rs_f2a_pcw_init_budget(out_pcw, run_cx, plim, pool_budget);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_pcontrib_merge_sources(
    job: *const c_void,
    pcw: *mut SiftPartContribWriterC,
    pool_limit: u64,
    out_sec: &mut SiftScopeSectionC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *out_sec = Default::default();
        let mut nsrc = 0u32;
        let mut metas: *const *const SiftScopeMetaC = ptr::null();
        let mut shape = SiftScopeShapeC::default();
        let mut time_leaf = -1i16;
        let mut has_multi = false;
        let mut pool_budget = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_merge_job_pcontrib_info(
                job.cast(),
                &mut nsrc,
                &mut metas,
                &mut shape,
                &mut time_leaf,
                &mut has_multi,
                &mut pool_budget
            )
        ));
        if nsrc == 0 {
            pfree(metas.cast_mut());
            return SiftStatus::Ok;
        }
        let m0_flags = (*(*metas)).hdr.flags;
        if (m0_flags & SIFT_SMETA_L1_MEAS_ONLY) == 0 || !shape_needs_pcontrib(shape) || !has_multi {
            pfree(metas.cast_mut());
            return SiftStatus::Ok;
        }
        sift_f2a_phase_visit_pcontrib(11);
        let has_time = time_leaf >= 0;
        let dual = (m0_flags & SIFT_SMETA_DUAL_EXCL) != 0;
        let ns = nsrc as usize;
        let mut curs: Vec<SiftPcontribCursorC> = vec![SiftPcontribCursorC::default(); ns];
        for s in 0..ns {
            let ms = *metas.add(s);
            let st = crate::status_of(err, sift_rs_f2a_pcontrib_cursor_init(&mut curs[s], ms));
            if !st.is_ok() {
                pfree(metas.cast_mut());
                return st;
            }
        }
        let mcxt = sift_host_current_mcxt();
        let st = crate::status_of(
            err,
            sift_rs_f2a_pcw_init_budget(pcw, mcxt, pool_limit, pool_budget),
        );
        if !st.is_ok() {
            pfree(metas.cast_mut());
            return st;
        }
        let sources = sift_pg_base::guard::opt_slice(metas, ns);
        let err_ptr: *mut SiftErrBuf = err;
        enum MergedPcontribSrc {
            Section {
                blob_sec: *const SiftScopeSectionC,
                cube_off: u64,
                cube_len: u32,
            },
            SinglePart {
                src_idx: usize,
                src_ord: u32,
                root_idx: usize,
            },
        }
        struct MergedPcontribItem {
            part_id: u64,
            src: MergedPcontribSrc,
        }
        let mut key_items: Vec<MergedPcontribItem> = Vec::with_capacity(ns * 2);
        let mut enc_buf: Option<crate::cube::abi::StringInfoDataC> = None;
        let status = match sift_f2_cube::part_local::merge_sorted_sources_grouped(
            ns,
            |s, ord| {
                let ms = sources[s];
                if ord >= (*ms).hdr.nkeys {
                    return Ok(None);
                }
                let mut r = SiftScopeL2RootC::default();
                let st = crate::status_of(err_ptr, sift_f2a_scope_root_at(ms, ord, &mut r));
                if !st.is_ok() {
                    return Err(st);
                }
                Ok(Some((r.scope_key, r)))
            },
            |dst_ord, group| {
                if group.len() == 1 {
                    let (s, ord, ref rbuf) = group[0];
                    let st = crate::status_of(
                        err_ptr,
                        sift_rs_f2a_pcw_copy_key_filtered(
                            pcw,
                            dst_ord,
                            sources[s],
                            rbuf,
                            ord,
                            ptr::null(),
                            0,
                            &mut curs[s],
                            true,
                        ),
                    );
                    if !st.is_ok() {
                        return Err(st);
                    }
                    return Ok(());
                }
                sift_f2a_phase_visit_pcontrib(6);
                key_items.clear();
                for (gi, &(s, ord, ref rbuf)) in group.iter().enumerate() {
                    let src = sources[s];
                    if !is_part_aligned(src) {
                        continue;
                    }
                    let (mut blob_sec, mut dir_off, mut is_v3, mut lo, mut hi) =
                        (ptr::null(), 0u64, false, 0u32, 0u32);
                    let st = crate::status_of(
                        err_ptr,
                        pcontrib_cursor_span(
                            &mut curs[s],
                            ord,
                            &mut blob_sec,
                            &mut dir_off,
                            &mut is_v3,
                            &mut lo,
                            &mut hi,
                        ),
                    );
                    if !st.is_ok() {
                        return Err(st);
                    }
                    if lo == hi {
                        let mut pid = 0u64;
                        let st = crate::status_of(
                            err_ptr,
                            sift_rs_f2a_pcontrib_single_part_id(src, rbuf, &mut pid),
                        );
                        if !st.is_ok() {
                            return Err(st);
                        }
                        if pid == 0 {
                            return Err(set_err(
                                err_ptr,
                                SiftStatus::ErrInvariant,
                                "scope part contrib: missing partition id for single-part key",
                            ));
                        }
                        key_items.push(MergedPcontribItem {
                            part_id: pid,
                            src: MergedPcontribSrc::SinglePart {
                                src_idx: s,
                                src_ord: ord,
                                root_idx: gi,
                            },
                        });
                    } else {
                        for i in lo..hi {
                            let (mut pid, mut cube_off, mut cube_len) = (0u64, 0u64, 0u32);
                            let st = crate::status_of(
                                err_ptr,
                                sift_rs_f2a_v3_contrib_entry_at(
                                    src,
                                    is_v3,
                                    dir_off,
                                    i,
                                    &mut pid,
                                    &mut cube_off,
                                    &mut cube_len,
                                ),
                            );
                            if !st.is_ok() {
                                return Err(st);
                            }
                            key_items.push(MergedPcontribItem {
                                part_id: pid,
                                src: MergedPcontribSrc::Section {
                                    blob_sec,
                                    cube_off,
                                    cube_len,
                                },
                            });
                        }
                    }
                }
                if key_items.len() <= 1 {
                    return Ok(());
                }
                key_items.sort_by_key(|it| it.part_id);
                if key_items[0].part_id == key_items[key_items.len() - 1].part_id {
                    return Ok(());
                }
                for it in &key_items {
                    match it.src {
                        MergedPcontribSrc::Section {
                            blob_sec,
                            cube_off,
                            cube_len,
                        } => {
                            let st = crate::status_of(
                                err_ptr,
                                sift_rs_f2a_pcw_copy_section(
                                    pcw, dst_ord, it.part_id, blob_sec, cube_off, cube_len,
                                ),
                            );
                            if !st.is_ok() {
                                return Err(st);
                            }
                        }
                        MergedPcontribSrc::SinglePart {
                            src_idx,
                            src_ord,
                            root_idx,
                        } => {
                            let buf = enc_buf
                                .get_or_insert_with(|| crate::f2::cube::stringinfo_new(1024));
                            buf.len = 0;
                            buf.cursor = 0;
                            let mut ok = false;
                            let st = crate::status_of(
                                err_ptr,
                                sift_rs_f2a_pcontrib_encode_l2(
                                    sources[src_idx],
                                    &group[root_idx].2,
                                    src_ord,
                                    ptr::from_mut(buf).cast(),
                                    &mut ok,
                                ),
                            );
                            if !st.is_ok() {
                                return Err(st);
                            }
                            if !ok {
                                return Err(set_err(
                                    err_ptr,
                                    SiftStatus::ErrInvariant,
                                    "scope part contrib: failed to encode single-part L2 cube",
                                ));
                            }
                            let st = crate::status_of(
                                err_ptr,
                                sift_rs_f2a_pcw_add_bytes(
                                    pcw,
                                    dst_ord,
                                    it.part_id,
                                    buf.data,
                                    buf.len as u32,
                                ),
                            );
                            if !st.is_ok() {
                                return Err(st);
                            }
                        }
                    }
                }
                Ok(())
            },
        ) {
            Ok(_) => SiftStatus::Ok,
            Err(st) => st,
        };
        if let Some(buf) = enc_buf {
            pfree(buf.data);
        }
        pfree(metas.cast_mut());
        crate::try_status!(status);
        crate::status_of(
            err,
            sift_rs_f2a_pcw_finish(pcw, shape, has_time, dual, true, out_sec),
        )
    })
}
pub unsafe fn sift_refresh_all_parts_dirty(job: &crate::cube::abi::RustRefreshJob) -> bool {
    unsafe {
        #[derive(Default)]
        struct DirtyPartsInfo {
            parts: *const SiftScopePartMapEntryC,
            part_ids: *const u64,
            nparts: u32,
            dirty_part_ids: *const u64,
            ndirty_part_ids: u32,
        }
        let mut info = DirtyPartsInfo::default();
        {
            let DirtyPartsInfo {
                parts,
                part_ids,
                nparts,
                dirty_part_ids,
                ndirty_part_ids,
            } = &mut info;
            sift_f2a_refresh_job_dirty_parts_info(
                job,
                parts,
                part_ids,
                nparts,
                dirty_part_ids,
                ndirty_part_ids,
            );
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
        sift_f2a_phase_visit_pcontrib(12);
        for i in 0..(nparts as usize) {
            let (pgen, pid) = ((*parts.add(i)).part_gen, *part_ids.add(i));
            let dirty = if pgen != 0 {
                sift_u64_in_sorted(dirty_part_ids, ndirty_part_ids, pid)
            } else {
                true
            };
            if !dirty {
                return false;
            }
        }
        true
    }
}
pub unsafe fn sift_rs_f2a_plan_drops_part_local(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    p: &mut SiftCubeKeyPlanC,
    force_local: bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let pr = {
            *ok_out = false;
            &mut *p
        };
        if !is_part_aligned(old) || pr.old.is_null() {
            return SiftStatus::Ok;
        }
        let (l1_first, l1_count) = ((*pr.old).l1_first, (*pr.old).l1_count);
        if l1_count == 0 {
            return SiftStatus::Ok;
        }
        sift_f2a_phase_visit_pcontrib(13);
        let n = l1_count as usize;
        let mut node_pids = vec![0u64; n];
        let mut dparts: Vec<u64> = Vec::with_capacity(n);
        for i in 0..l1_count {
            let mut nd = SiftScopeL1NodeC::default();
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_scope_node_at(old, l1_first + i, &mut nd)
            ));
            let mut pid = 0u64;
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scope_node_part_id(old, &nd, &mut pid)
            ));
            if pid == 0 {
                return SiftStatus::Ok;
            }
            node_pids[i as usize] = pid;
            let dn = *pr.dirty_node.add(i as usize);
            let dr = !pr.dirty_refs.is_null() && { *pr.dirty_refs.add(i as usize) != 0 };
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
        let old_flags = (*old).hdr.flags;
        if (old_flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 && ncold > 0 {
            #[cfg(feature = "testing")]
            {
                if sift_test_scope_fail_cold_contrib.load(core::sync::atomic::Ordering::Relaxed) {
                    return SiftStatus::Ok;
                }
            }
            let mut shape = SiftScopeShapeC::default();
            let mut sflags = 0u32;
            sift_f2a_spec_join_info(&*spec, &mut shape, &mut sflags);
            let mut tables = match load_cold(old, pr.old, pr.old_ord, &dparts, shape, err) {
                Ok(Some(tables)) => tables,
                Ok(None) => return SiftStatus::Ok,
                Err(st) => return st,
            };
            pr.kept_cube = core::mem::take(&mut tables.all);
            pr.kept_months = core::mem::take(&mut tables.months);
            pr.kept_days = core::mem::take(&mut tables.days);
            pr.kept_excl = core::mem::take(&mut tables.excl);
        }
        for (i, &pid) in node_pids.iter().enumerate() {
            if dparts.binary_search(&pid).is_ok() {
                *pr.dirty_node.add(i) = true;
                if !pr.dirty_refs.is_null() {
                    *pr.dirty_refs.add(i) = 0;
                }
            }
        }
        let rp = palloc(dparts.len() * size_of::<u64>(), false).cast::<u64>();
        sift_pg_base::guard::write_slice(rp, dparts.as_ref());
        pr.rebuilt_parts = rp;
        pr.nrebuilt_parts = dparts.len() as u32;
        *ok_out = true;
        SiftStatus::Ok
    })
}
