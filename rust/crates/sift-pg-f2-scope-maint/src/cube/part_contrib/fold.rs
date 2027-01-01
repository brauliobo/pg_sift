use super::*;
use crate::cube::abi::Section;
use crate::cube::object::root_at;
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
pub(super) fn sbld_pcontrib_info(b: &mut crate::cube::abi::RustScopeBuild) -> SbldPcontribInfo {
    SbldPcontribInfo {
        track: b.multi_part_ids
            && (b.spec.flags & crate::cube::abi::SIFT_SMETA_L1_MEAS_ONLY) != 0
            && shape_needs_pcontrib(b.spec.shape),
        has_part_ids: b.has_part_ids,
        l1_full_shape: b.spec.l1_full_shape,
        cur_part_id: b.cur_part_id,
        cur_part_gen: b.cur_part_gen,
        shape: b.spec.shape,
        time_leaf: b.spec.time_leaf,
        flags: b.spec.flags,
        run_cx: b.run_cx,
        acc_cx: b.acc_cx,
        l1pool_limit: b.l1pool.limit,
        pool_budget: b.pool_budget,
        pcw: &raw mut b.pcw,
        pcw_sec: &raw mut b.pcw_sec,
        pcw_hdr: &raw mut b.pcw_hdr,
        pcw_ready: b.pcw_ready,
        nruns: b.nruns,
        nactive: b.nactive,
        keys: b.keys,
    }
}
pub unsafe fn sift_rs_f2a_sbld_pcontrib_fold_key(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    out_pcw: *mut SiftPartContribWriterC,
    key_ord: u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let SbldPcontribInfo { shape, time_leaf, flags, pcw_sec, pcw_hdr, pcw_ready, .. } = sbld_pcontrib_info(&mut *b);
        if !pcw_ready {
            return Ok(false);
        }
        let kr = {
            sift_f2a_phase_visit_pcontrib(9);
            &mut *k
        };
        let has_time = time_leaf >= 0;
        let dual = (flags & SIFT_SMETA_DUAL_EXCL) != 0;
        let dir = ContribDir::packed((*pcw_sec).get(), &*pcw_hdr);
        let span = dir.key_range(kr.ord)?;
        if span.is_empty() {
            return Ok(false);
        }
        let nparts = span.len();
        for i in span {
            let e = dir.entry(i)?;
            let bytes = dir.cubes.view(e.off, u64::from(e.len))?;
            let mut ex = ptr::null_mut();
            let mut fok = false;
            let st = sift_rs_f2a_pcontrib_fold_blob(
                bytes.as_ptr().cast(),
                e.len,
                shape,
                has_time,
                dual,
                &mut kr.l2_all,
                &mut kr.l2_months,
                &mut kr.l2_days,
                &mut ex,
                &mut fok,
            );
            drop(bytes);
            if !st.is_ok() {
                if !ex.is_null() {
                    sift_pcontrib_free_excl(&mut ex);
                }
                return st.map(|()| false);
            }
            if !fok {
                if !ex.is_null() {
                    sift_pcontrib_free_excl(&mut ex);
                }
                return Err(crate::err_of(SiftStatus::ErrInvariant, "scope build: damaged partition contribution"));
            }
            if !ex.is_null() {
                let st = sift_f2a_sbld_ensure_excl(b, k);
                if !st.is_ok() {
                    sift_pcontrib_free_excl(&mut ex);
                    return st.map(|()| false);
                }
                let (kex, exr) = (&mut *kr.excl, &*ex);
                let mut mst = scube_merge_inner(&mut kex.all, &exr.all);
                if mst.is_ok() {
                    mst = sift_rs_f2a_smonth_merge(&mut kex.months, shape, &exr.months);
                }
                if mst.is_ok() {
                    mst = sift_rs_f2a_sday_merge(&mut kex.days, shape, &exr.days);
                }
                sift_pcontrib_free_excl(&mut ex);
                mst?;
            }
            if !out_pcw.is_null() && nparts >= 2 {
                sift_rs_f2a_pcw_copy_section(&mut *out_pcw, key_ord, e.part_id, (*pcw_sec).get(), e.off, e.len)?;
            }
        }

        sift_smonth_sort(&kr.l2_months);
        sift_sday_sort(&kr.l2_days);
        if !kr.excl.is_null() {
            sift_smonth_sort(&(&*kr.excl).months);
            sift_sday_sort(&(&*kr.excl).days);
        }
        Ok(!out_pcw.is_null() && nparts >= 2)
    }
}
pub unsafe fn sift_rs_f2a_sbld_part_switch(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let SbldPcontribInfo { has_part_ids, l1_full_shape, cur_part_id, cur_part_gen, .. } =
            sbld_pcontrib_info(&mut *b);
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
    out_pcw: &mut SiftPartContribWriterC,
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
        } = sbld_pcontrib_info(&mut *b);
        if !(&*pcw).inited {
            return Ok(());
        }
        sift_f2a_phase_visit_pcontrib(10);
        if nruns == 0 {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(acc_cx);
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
            drop(_mcxt);
            status?;
        }
        let has_time = time_leaf >= 0;
        let dual = (flags & SIFT_SMETA_DUAL_EXCL) != 0;
        let sec = sift_rs_f2a_pcw_finish(&mut *pcw, shape, has_time, dual, false)?;
        (*pcw_sec).set(sec);
        let hdr = pcontrib_hdr(sec)?;
        let ready = hdr.is_some();
        if let Some(hdr) = hdr {
            *pcw_hdr = hdr;
        }
        sift_f2a_sbld_pcontrib_set_ready(&mut *b, false, true, ready);
        if ready {
            let plim = if sift_f2a_temp_file_limit() == 0 {
                pool_limit
            } else {
                pool_limit.min(u64::from(SIFT_SCOPE_SPILL_BLK))
            };
            return sift_rs_f2a_pcw_init_budget(out_pcw, sift_pg_base::pg::context(run_cx), plim, pool_budget);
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
    unsafe {
        *out_sec = Default::default();
        let mut nsrc = 0u32;
        let mut metas: *const *const SiftScopeMetaC = ptr::null();
        let mut shape = SiftScopeShapeC::default();
        let mut time_leaf = -1i16;
        let mut has_multi = false;
        let mut pool_budget = ptr::null_mut();
        sift_f2a_merge_job_pcontrib_info(
            &*job.cast(),
            &mut nsrc,
            &mut metas,
            &mut shape,
            &mut time_leaf,
            &mut has_multi,
            &mut pool_budget,
        )?;
        if nsrc == 0 {
            pfree(metas.cast_mut());
            return Ok(());
        }
        let m0_flags = (*(*metas)).hdr.flags;
        if (m0_flags & SIFT_SMETA_L1_MEAS_ONLY) == 0 || !shape_needs_pcontrib(shape) || !has_multi {
            pfree(metas.cast_mut());
            return Ok(());
        }
        sift_f2a_phase_visit_pcontrib(11);
        let has_time = time_leaf >= 0;
        let dual = (m0_flags & SIFT_SMETA_DUAL_EXCL) != 0;
        let ns = nsrc as usize;
        let mut curs = vec![ContribCursor::default(); ns];
        for s in 0..ns {
            let ms = sift_pg_base::guard::opt_slice(metas, ns)[s];
            match ContribCursor::open(&*ms) {
                Ok(cur) => curs[s] = cur,
                Err(e) => {
                    pfree(metas.cast_mut());
                    return Err(e);
                }
            }
        }
        let mcxt = sift_host_current_mcxt();
        if let Err(e) = sift_rs_f2a_pcw_init_budget(pcw, sift_pg_base::pg::context(mcxt), pool_limit, pool_budget) {
            pfree(metas.cast_mut());
            return Err(e);
        }
        let sources = sift_pg_base::guard::opt_slice(metas, ns);
        enum MergedPcontribSrc<'a> {
            Stored(Section<'a>, ContribCube),
            SinglePart { src_idx: usize, src_ord: u32, root_idx: usize },
        }
        struct MergedPcontribItem<'a> {
            part_id: u64,
            src: MergedPcontribSrc<'a>,
        }
        let mut key_items: Vec<MergedPcontribItem<'_>> = Vec::with_capacity(ns * 2);
        let mut blob = Vec::new();
        let status = sift_f2_cube::part_local::merge_sorted_sources_grouped(
            ns,
            |s, ord| {
                let ms = sources[s];
                if ord >= (&*ms).hdr.nkeys {
                    return Ok(None);
                }
                let r = root_at(&*ms, ord)?;
                Ok(Some((r.scope_key, r)))
            },
            |dst_ord, group| {
                if group.len() == 1 {
                    let (s, ord, ref rbuf) = group[0];
                    return sift_rs_f2a_pcw_copy_key_filtered(
                        pcw,
                        dst_ord,
                        &*sources[s],
                        rbuf,
                        ord,
                        &[],
                        Some(&mut curs[s]),
                        true,
                    );
                }
                sift_f2a_phase_visit_pcontrib(6);
                key_items.clear();
                for (gi, &(s, ord, ref rbuf)) in group.iter().enumerate() {
                    let src = sources[s];
                    if !(*src).is_part_aligned() {
                        continue;
                    }
                    let span = curs[s].advance(ord)?;
                    if span.is_empty() {
                        let mut pid = 0u64;
                        sift_rs_f2a_pcontrib_single_part_id(&*src, Some(rbuf), &mut pid)?;
                        if pid == 0 {
                            return Err(crate::err_of(
                                SiftStatus::ErrInvariant,
                                "scope part contrib: missing partition id for single-part key",
                            ));
                        }
                        key_items.push(MergedPcontribItem {
                            part_id: pid,
                            src: MergedPcontribSrc::SinglePart { src_idx: s, src_ord: ord, root_idx: gi },
                        });
                    } else {
                        let dir = curs[s].dir;
                        for i in span {
                            let cube = dir.entry(i)?;
                            key_items.push(MergedPcontribItem {
                                part_id: cube.part_id,
                                src: MergedPcontribSrc::Stored(dir.cubes, cube),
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
                        MergedPcontribSrc::Stored(cubes, cube) => {
                            sift_rs_f2a_pcw_copy_section(&mut *pcw, dst_ord, cube.part_id, cubes, cube.off, cube.len)?;
                        }
                        MergedPcontribSrc::SinglePart { src_idx, src_ord, root_idx } => {
                            blob.clear();
                            let mut ok = false;
                            sift_rs_f2a_pcontrib_encode_l2(
                                &*sources[src_idx],
                                &group[root_idx].2,
                                src_ord,
                                &mut blob,
                                &mut ok,
                            )?;
                            if !ok {
                                return Err(crate::err_of(
                                    SiftStatus::ErrInvariant,
                                    "scope part contrib: failed to encode single-part L2 cube",
                                ));
                            }
                            sift_rs_f2a_pcw_add_bytes(
                                &mut *pcw,
                                dst_ord,
                                it.part_id,
                                blob.as_ptr().cast(),
                                blob.len() as u32,
                            )?;
                        }
                    }
                }
                Ok(())
            },
        );
        pfree(metas.cast_mut());
        status?;
        (*out_sec).set(sift_rs_f2a_pcw_finish(&mut *pcw, shape, has_time, dual, true)?);
        Ok(())
    }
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
            let DirtyPartsInfo { parts, part_ids, nparts, dirty_part_ids, ndirty_part_ids } = &mut info;
            sift_f2a_refresh_job_dirty_parts_info(job, parts, part_ids, nparts, dirty_part_ids, ndirty_part_ids);
        }
        let DirtyPartsInfo { parts, part_ids, nparts, dirty_part_ids, ndirty_part_ids } = info;
        if part_ids.is_null() {
            return true;
        }
        sift_f2a_phase_visit_pcontrib(12);
        let parts_s = sift_pg_base::guard::opt_slice(parts, nparts as usize);
        let part_ids_s = sift_pg_base::guard::opt_slice(part_ids, nparts as usize);
        for i in 0..(nparts as usize) {
            let (pgen, pid) = (parts_s[i].part_gen, part_ids_s[i]);
            let dirty = if pgen != 0 {
                sift_u64_in_sorted(
                    sift_pg_base::guard::opt_slice(dirty_part_ids, ndirty_part_ids as usize),
                    ndirty_part_ids,
                    pid,
                )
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
    old: &SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    p: &mut SiftCubeKeyPlanC,
    force_local: bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pr = {
            *ok_out = false;
            &mut *p
        };
        if !old.is_part_aligned() || pr.old.is_null() {
            return Ok(());
        }
        if (&*pr.old).l1_count == 0 {
            return Ok(());
        }
        sift_f2a_phase_visit_pcontrib(13);
        let Some((node_pids, dparts)) = crate::cube::repair_plan::dirty_parts(old, pr)? else {
            return Ok(());
        };
        let mut ncold = 0u32;
        for &pid in &node_pids {
            if dparts.binary_search(&pid).is_err() {
                ncold += 1;
            }
        }
        if ncold == 0 && !force_local {
            return Ok(());
        }
        let old_flags = old.hdr.flags;
        if (old_flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 && ncold > 0 {
            #[cfg(feature = "testing")]
            {
                if sift_test_scope_fail_cold_contrib.load(core::sync::atomic::Ordering::Relaxed) {
                    return Ok(());
                }
            }
            let mut shape = SiftScopeShapeC::default();
            let mut sflags = 0u32;
            sift_f2a_spec_join_info(&*spec, &mut shape, &mut sflags);
            let Some(mut tables) =
                crate::cube::part_contrib_codec::decode::load_cold_opts(old, pr.old, pr.old_ord, &dparts, shape, true)?
            else {
                return Ok(());
            };
            pr.kept_cube = core::mem::take(&mut tables.all);
            pr.kept_months = core::mem::take(&mut tables.months);
            pr.kept_days = core::mem::take(&mut tables.days);
            pr.kept_excl = core::mem::take(&mut tables.excl);
        }
        for (i, &pid) in node_pids.iter().enumerate() {
            if dparts.binary_search(&pid).is_ok() {
                pr.dirty_node.add(i).write(true);
                if !pr.dirty_refs.is_null() {
                    pr.dirty_refs.add(i).write(0);
                }
            }
        }
        let rp = palloc(dparts.len() * size_of::<u64>(), false).cast::<u64>();
        sift_pg_base::guard::write_slice(rp, dparts.as_ref());
        pr.rebuilt_parts = rp;
        pr.nrebuilt_parts = dparts.len() as u32;
        *ok_out = true;
        Ok(())
    }
}
