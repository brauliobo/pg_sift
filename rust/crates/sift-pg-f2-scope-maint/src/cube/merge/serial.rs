use super::*;
use crate::cube::abi::Section;
use crate::cube::join::RefMapper;
use crate::cube::object::root_at;
use crate::cube::out::OutRef;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
unsafe fn merge_slc_sections(
    srcs: &[*const SiftScopeMetaC],
    section: impl Fn(&SiftScopeMetaC) -> &SiftScopeSectionC,
    require_all: bool,
) -> Result<Vec<u8>, SiftError> {
    let sections: Vec<Section<'_>> = srcs.iter().map(|&src| unsafe { section(&*src) }.get()).collect();
    if require_all && sections.iter().any(Section::is_empty) {
        return Ok(Vec::new());
    }
    let mut lists = Vec::with_capacity(sections.len());
    for list in sections.iter().filter(|list| !list.is_empty()) {
        let mut bytes = vec![0u8; list.len() as usize];
        list.read_into(0, &mut bytes)?;
        lists.push(bytes);
    }
    if lists.is_empty() {
        return Ok(Vec::new());
    }
    let lists: Vec<&[u8]> = lists.iter().map(Vec::as_slice).collect();
    Ok(sift_f2_cube::list_cube::merge_list_cubes(&lists, Some(&crate::c::CAbiHost))?.unwrap_or_default())
}
unsafe fn merge_job_allow_part_local(jr: &SiftScopeMergeJobC) -> bool {
    if jr.spec.is_null() {
        return false;
    }
    // SAFETY: `jr.spec` is non-null and valid for the lifetime of the merge job.
    let sp = unsafe { &*jr.spec };
    if !crate::f2::cube::part_contrib::shape_needs_pcontrib(sp.shape) {
        return false;
    }
    if !jr.part_ids.is_null() {
        // SAFETY: `jr.part_ids` has `jr.nparts` elements when non-null.
        return unsafe {
            crate::f2::cube::abi::part_ids_has_multi(sift_pg_base::guard::opt_slice(jr.part_ids, jr.nparts as usize))
        };
    }
    if !sp.source.is_null() {
        let (mut _np, mut _mg, mut src_has_owners) = (0u32, 0u64, false);
        // SAFETY: `sp.source` is non-null and valid for the merge job.
        unsafe {
            sift_f2a_part_source_info(&*sp.source.cast(), &mut _np, &mut _mg, &mut src_has_owners);
            return src_has_owners && (&*sp.source).multi_part_ids;
        }
    }
    // Parallel merge workers attach without leader-local `part_ids`/`source`
    // pointers; `sp.multi_part_ids` carries the leader's multi-part owner proof.
    sp.multi_part_ids
}
pub(crate) unsafe fn sift_rs_f2a_scope_merge_key_range(
    job: &SiftScopeMergeJobC,
    slice_base: *const u32,
    depth: &[u32],
    nrings: u32,
    wide: bool,
    key_lo: u32,
    key_hi: u32,
    st: *mut SiftEmitStreamState,
    root_cx: &HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let jr = {
            sift_f2a_phase_visit_merge(5);
            job
        };
        let nsrc = jr.nsrc as usize;
        let src_s = sift_pg_base::guard::opt_slice(jr.src, nsrc);
        let src_win: Vec<MergeSrcWin<'_>> = src_s.iter().map(|s| MergeSrcWin::new(&*s.meta)).collect();
        let src_meta: Vec<SiftScopeMetaC> = src_s.iter().zip(&src_win).map(|(s, win)| win.windowed(&*s.meta)).collect();
        let mut js: Vec<SiftJoinSrcC> = vec![FromZeros::new_zeroed(); nsrc.max(1)];
        let mut rbuf = vec![SiftScopeL2RootC::default(); nsrc.max(1)];
        let mut cursor = vec![0u32; nsrc.max(1)];
        let cur_cx = sift_host_current_mcxt();
        let mut key_cx = ptr::null_mut();
        sift_f2a_allocset_exact_create(sift_pg_base::pg::context(cur_cx), c"scope merge key".as_ptr(), &mut key_cx)?;
        let pmr = &*jr.pm;
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        if key_lo < key_hi && key_lo > 0 {
            let mut start_key = 0i64;
            status = spm_key_of_res(pmr, key_lo, &mut start_key);
            if status.is_ok() {
                for s in 0..nsrc {
                    status = find_first_root_ge(&src_meta[s], start_key, &mut cursor[s]);
                    if !status.is_ok() {
                        break;
                    }
                }
            }
        }
        let allow_part_local = merge_job_allow_part_local(jr);
        for o in key_lo..key_hi {
            if !status.is_ok() {
                break;
            }
            status = sift_pg_base::pg::check_interrupts();
            if !status.is_ok() {
                break;
            }
            let mut key = 0i64;
            status = spm_key_of_res(pmr, o, &mut key);
            if !status.is_ok() {
                break;
            }
            let mut nhave = 0u32;
            let mut only = 0usize;
            for (s, jsrc) in sift_pg_base::guard::opt_slice(jr.src, nsrc).iter().enumerate() {
                let sb = sift_pg_base::guard::opt_slice(slice_base, nsrc)[s];
                js[s] = SiftJoinSrcC {
                    meta: &src_meta[s],
                    root: ptr::null(),
                    root_ord: cursor[s],
                    gidx_shift: jsrc.gidx_shift,
                    part_gidx_map: jsrc.part_gidx_map,
                    npart_gidx_map: jsrc.npart_gidx_map,
                    slice_base: sb,
                    dirty_node: ptr::null(),
                    dirty_refs: ptr::null(),
                    patched_nodes: ptr::null(),
                    drop: ptr::null(),
                    ndrop: 0,
                    pad0: 0,
                    taken: ptr::null(),
                    ntaken: 0,
                    pad1: 0,
                    kept_cube: ptr::null(),
                    kept_months: ptr::null(),
                    kept_days: ptr::null(),
                    kept_excl: ptr::null(),
                };
                if cursor[s] < src_meta[s].hdr.nkeys {
                    status = root_at(&src_meta[s], cursor[s]).map(|root| rbuf[s] = root);
                    if !status.is_ok() {
                        break;
                    }
                    if rbuf[s].scope_key == key {
                        js[s].root = &rbuf[s];
                        only = s;
                        nhave += 1;
                    }
                }
            }
            if !status.is_ok() {
                break;
            }
            if nhave > 0 {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(key_cx);
                let mut can_copy = nhave == 1 && js[only].gidx_shift == 0 && js[only].part_gidx_map.is_null();
                if can_copy {
                    let mut has_coal = false;
                    status =
                        sift_rs_f2a_join_key_has_coalescible(&*js[only].meta, js[only].root.as_ref(), &mut has_coal);
                    if !status.is_ok() {
                        drop(_mcxt);
                        break;
                    }
                    if has_coal {
                        can_copy = false;
                    }
                }
                if can_copy {
                    let base = js[only].slice_base;
                    let shift = |mut rf: SiftScopeGranRefC| {
                        if rf.slice_id < SIFT_SCOPE_INLINE_SCAN {
                            rf.slice_id += base;
                        }
                        Ok(rf)
                    };
                    status = sift_rs_f2a_join_rec_copy_stream(
                        &mut *st,
                        &*js[only].meta,
                        cursor[only],
                        &*js[only].root,
                        (base != 0).then_some(&shift as &RefMapper<'_>),
                    );
                } else {
                    let mut _em = false;
                    status = sift_rs_f2a_join_key_stream(
                        st,
                        &*jr.spec,
                        key,
                        &js,
                        jr.nsrc,
                        depth,
                        nrings,
                        wide,
                        true,
                        allow_part_local,
                        None,
                        &mut _em,
                    );
                }
                if status.is_ok() && ((o & 63) == 0 || o + 1 == key_hi) {
                    merge_sample_peak(jr, root_cx);
                }
                drop(_mcxt);
                sift_f2a_mcxt_reset(key_cx);
                if !status.is_ok() {
                    break;
                }
            }
            for s in 0..nsrc {
                if !js[s].root.is_null() {
                    cursor[s] += 1;
                }
            }
            if jr.range_done.is_null() && ((o & 63) == 63 || o + 1 == key_hi) {
                sift_f2a_progress_build_count(o + 1, key_hi);
            }
        }
        if status.is_ok() {
            if key_lo == 0 && key_hi == pmr.nkeys {
                for s in 0..nsrc {
                    if cursor[s] != src_meta[s].hdr.nkeys {
                        let msg = format!(
                            "scope merge: source {s} has a key the pair map does not order ({} of {})",
                            cursor[s], src_meta[s].hdr.nkeys
                        );
                        status = Err(crate::err_of(SiftStatus::ErrInvariant, &msg));
                        break;
                    }
                }
            } else if key_lo < key_hi {
                let mut end_key = 0i64;
                status = spm_key_of_res(pmr, key_hi - 1, &mut end_key);
                if status.is_ok() {
                    for s in 0..nsrc {
                        let m = &src_meta[s];
                        if key_hi == pmr.nkeys {
                            if cursor[s] != m.hdr.nkeys {
                                let msg = format!(
                                    "scope merge: source {s} has a key past pair map ({} of {})",
                                    cursor[s], m.hdr.nkeys
                                );
                                status = Err(crate::err_of(SiftStatus::ErrInvariant, &msg));
                                break;
                            }
                        } else if cursor[s] < m.hdr.nkeys {
                            status = root_at(m, cursor[s]).map(|root| rbuf[s] = root);
                            if !status.is_ok() {
                                break;
                            }
                            if rbuf[s].scope_key <= end_key {
                                let msg = format!("scope merge: source {s} has a key the pair map does not order");
                                status = Err(crate::err_of(SiftStatus::ErrInvariant, &msg));
                                break;
                            }
                        }
                    }
                }
            }
        }
        sift_f2a_mcxt_delete_release(sift_pg_base::pg::context(key_cx));
        status
    }
}
fn em_unique_entries(
    sec: Section<'_>,
    hdr: &crate::f2::cube::abi::SiftScopeEntityMonthHeaderC,
) -> Result<u32, sift_host::SiftError> {
    if hdr.npart_ids <= 1 {
        return Ok(hdr.nentries);
    }
    let esz = core::mem::size_of::<crate::f2::cube::abi::SiftScopeEntityMonthEntryC>() as u64;
    let mut buf = [crate::f2::cube::abi::SiftScopeEntityMonthEntryC::default(); 64];
    let mut uniq = 0u32;
    let mut prev: Option<(i64, i32, u8)> = None;
    for pos in (0..hdr.nentries).step_by(buf.len()) {
        let take = (hdr.nentries - pos).min(buf.len() as u32);
        {
            sec.read_slice(hdr.entries_off + u64::from(pos) * esz, &mut buf[..take as usize])?;
        }
        for e in &buf[..take as usize] {
            let k = (e.entity_id, e.month_id, e.is_excl);
            if prev != Some(k) {
                uniq += 1;
                prev = Some(k);
            }
        }
    }
    Ok(uniq)
}
fn em_has_at_most(sec: Section<'_>, limit: u64) -> Result<bool, sift_host::SiftError> {
    let Some(hdr) = em_read_header(sec)? else {
        return Ok(true);
    };
    Ok(u64::from(hdr.nentries) <= limit || u64::from(em_unique_entries(sec, &hdr)?) <= limit)
}
unsafe fn merge_entity_months(
    job: &SiftScopeMergeJobC,
    pool: &mut SiftScopePoolC,
    pool_limit: u64,
    res_out: &mut SiftScopeSectionC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut secs = Vec::with_capacity(job.nsrc as usize);
        let src_s = sift_pg_base::guard::opt_slice(job.src, job.nsrc as usize);
        for s in 0..(job.nsrc as usize) {
            let em_sec = (*src_s[s].meta).entity_month.get();
            if !em_sec.is_empty() {
                secs.push(em_sec);
            }
        }
        if secs.len() == 1 {
            res_out.set(secs[0]);
            return Ok(());
        }
        if secs.len() > 1 {
            let mcxt = sift_host_current_mcxt();
            crate::cube::pool::sift_rs_f2a_scpool_init_blk(
                pool,
                sift_pg_base::pg::context(mcxt),
                pool_limit,
                crate::f2::cube::abi::SIFT_SCOPE_POOL_BLK,
                crate::f2::cube::abi::SIFT_SCOPE_SPILL_SLOTS,
            )?;
            em_merge_sections(&secs, &EmMerge::default(), &mut *pool)?;
            (*res_out).set(sift_scpool_section(pool));
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_scope_merge_with(
    job: *const SiftScopeMergeJobC,
    merge_keys: impl FnOnce(MergeKeyPass<'_>) -> Result<(), sift_host::SiftError>,
    merge_months: Option<&dyn Fn(&mut dyn ScopeOut) -> Result<(), sift_host::SiftError>>,
) -> Result<(), sift_host::SiftError> {
    let jr = unsafe {
        sift_f2a_phase_visit_merge(6);
        &*job
    };
    let nsrc = jr.nsrc as usize;
    let m0 = unsafe { &*(&*jr.src).meta };
    let root_cx = sift_host_current_mcxt();
    let mut total = 0u32;
    let mut part_budget = 0usize;
    let mut pool_limit = 0u64;
    let mut spec_pb = ptr::null_mut();
    let mut spec_output = OutRef::default();
    let mut spec_source = ptr::null();
    let mut spec_schema_hash = 0u64;
    let mut spec_meta_epoch = 0u64;
    let mut spec_stamps = [0u64; 9];
    let mut spec_absorbed = ptr::null();
    let mut spec_nrows = 0u64;
    let mut spec_legacy_f2 = false;
    let mut spec_opt_v2 = false;
    unsafe {
        sift_f2a_merge_spec_info(
            &*job,
            &mut total,
            &mut part_budget,
            &mut pool_limit,
            &mut spec_pb,
            &mut spec_output,
            &mut spec_source,
            &mut spec_schema_hash,
            &mut spec_meta_epoch,
            &mut spec_stamps,
            &mut spec_absorbed,
            &mut spec_nrows,
            &mut spec_legacy_f2,
            &mut spec_opt_v2,
        );
    }
    let mut local_budget = crate::f2::cube::new_pool_budget(part_budget, unsafe { sift_pg_base::pg::context(root_cx) });
    let pb = if !spec_pb.is_null() { spec_pb } else { &mut local_budget };
    if !jr.peak_bytes.is_null() {
        unsafe { *jr.peak_bytes = 0 };
    }
    let mut routes: Vec<SiftScopeSectionC> = Vec::with_capacity(nsrc);
    let mut all_em = true;
    let mut em_day_masks = true;
    for s in 0..nsrc {
        let ms = unsafe { &*sift_pg_base::guard::opt_slice(jr.src, jr.nsrc as usize)[s].meta };
        if ms.ntopk_rings != m0.ntopk_rings || ((ms.hdr.flags ^ m0.hdr.flags) & !LAYOUT_FLAGS) != 0 {
            let msg =
                format!("scope merge: source {s} has another shape (flags {:x}, {:x})", ms.hdr.flags, m0.hdr.flags);
            return Err(crate::err_of(SiftStatus::ErrInvariant, &msg));
        }
        if !sift_rs_f2a_scope_sections_equal(ms.dict.get(), m0.dict.get())? {
            let msg = format!("scope merge: source {s} has another dictionary");
            return Err(crate::err_of(SiftStatus::ErrInvariant, &msg));
        }
        if (ms.hdr.flags & SIFT_SMETA_ENTITY_MONTH) == 0 {
            all_em = false;
        }
        if (ms.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) == 0 {
            em_day_masks = false;
        }
        if ms.ent_route.len() > 0 {
            let route = SiftScopeSectionC::default();
            unsafe { route.set(ms.ent_route.get()) };
            routes.push(route);
        }
    }
    let dest = unsafe { spec_output.required() }?;
    if dest.len() != 0 {
        return Err(crate::err_of(SiftStatus::ErrInvariant, "scope merge: the output is not empty"));
    }
    let mut slice_base = vec![0u32; nsrc.max(1)];
    let l0 =
        core::cell::RefCell::new(MergeL0 { src: unsafe { opt_slice(jr.src, nsrc) }, source: 0, first: 0, cur_off: 0 });
    let nslices = unsafe { merge_slices(jr, dest, &mut slice_base) }?;
    let mut em: SiftEmitC = FromZeros::new_zeroed();
    let em = unsafe {
        let p = &mut em;
        p.hdr = m0.hdr;
        sift_emit_parts(&mut *p, spec_source, jr.parts, jr.nparts);
        let mut src_has_owners = false;
        if !spec_source.is_null() {
            let mut _np = 0u32;
            let mut _mg = 0u64;
            sift_f2a_part_source_info(&*spec_source.cast(), &mut _np, &mut _mg, &mut src_has_owners);
        }
        if !jr.part_ids.is_null() && !src_has_owners {
            p.part_owners = jr.part_ids;
        }
        p.hdr.total_granules = u64::from(total);
        p.hdr.schema_hash = spec_schema_hash;
        p.hdr.meta_epoch = spec_meta_epoch;
        sift_pg_base::guard::copy_opt(
            spec_stamps.as_ptr().cast::<u8>(),
            p.hdr.stamps.as_mut_ptr().cast::<u8>(),
            size_of::<[u64; 9]>(),
        );
        p.map_meas = ptr::from_ref(&m0.map_meas).cast::<c_void>();
        p.base_bins = if m0.has_base_bins { ptr::from_ref(&m0.base_bins).cast::<c_void>() } else { ptr::null() };
        p.list_meas = ptr::from_ref(&m0.list_meas).cast::<c_void>();
        p.absorbed = spec_absorbed;
        p.dim_desc = m0.dim_desc.as_ptr();
        p.ndims_meta = m0.ndims_meta;
        p.rollup_def = m0.rollup_def.as_ptr();
        p.nrollups_meta = m0.nrollups_meta;
        p.pairs = jr.pm;
        p.l0.set(Section::unreadable(dest.len()));
        p.l0_entries = ptr::null();
        p.l0_entries_sec.set(Section::stream(&l0, u64::from(nslices) * (size_of::<SiftScopeL0SliceEntryC>() as u64)));
        p.l0_nentries = nslices;
        p.dict.set(m0.dict.get());
        p.route_union = if routes.is_empty() { ptr::null() } else { routes.as_ptr() };
        p.route_nunion = routes.len() as u32;
        p.legacy_f2 = spec_legacy_f2;
        p.opt_stream_v2 = spec_opt_v2;
        p
    };
    let mut em_pool: SiftScopePoolC = FromZeros::new_zeroed();
    let em_pool = &mut em_pool;
    let mut mp_pool: SiftScopePoolC = FromZeros::new_zeroed();
    let mp_pool = &mut mp_pool;
    let mut pcw: SiftPartContribWriterC = FromZeros::new_zeroed();
    let pcw = &mut pcw;
    let mut mp_inited = false;
    let mut st_ptr = ptr::null_mut();
    let mut status =
        unsafe { sift_rs_f2a_emit_stream_begin(dest, em, pool_limit, sift_pg_base::pg::context(root_cx), &mut st_ptr) };
    if status.is_ok() {
        unsafe {
            sift_emit_stream_set_budget(&mut *st_ptr, pb);
            sift_emit_stream_share_room(&mut *st_ptr, part_budget as u64);
            sift_emit_stream_set_peak(&mut *st_ptr, sift_pg_base::pg::context(root_cx), jr.peak_bytes);
            merge_sample_peak(jr, sift_pg_base::pg::context(root_cx));
        }
        em.l0.clear();
        em.l0_entries = ptr::null();
        em.l0_entries_sec.clear();
        let wide = total > SIFT_TOPK_COMPACT_GRANS as u32;
        status = merge_keys(MergeKeyPass { slice_base: &slice_base, wide, st: st_ptr, root_cx });
    }
    if status.is_ok() {
        if let Some(merge_months) = merge_months.filter(|_| all_em) {
            status = unsafe {
                crate::cube::pool::sift_rs_f2a_scpool_init_blk(
                    em_pool,
                    sift_pg_base::pg::context(root_cx),
                    pool_limit,
                    crate::f2::cube::abi::SIFT_SCOPE_POOL_BLK,
                    crate::f2::cube::abi::SIFT_SCOPE_SPILL_SLOTS,
                )
            };
            if status.is_ok() {
                unsafe { sift_scpool_attach_budget(em_pool, pb) };
                status = merge_months(&mut *em_pool);
                if status.is_ok() {
                    unsafe { em.entity_month.set(sift_scpool_section(em_pool)) };
                }
            }
        } else if all_em {
            status = unsafe { merge_entity_months(jr, em_pool, pool_limit, &mut em.entity_month) };
        }
    }
    if status.is_ok() {
        let mut kept = all_em;
        if kept && spec_nrows > 0 && em.entity_month.len() > 0 {
            let has_map = !em.map_meas.is_null() && unsafe { core::ptr::read_unaligned(em.map_meas.cast::<u16>()) } > 0;
            let limit = spec_nrows / em_min_rows(has_map, em.ndims_meta);
            match em_has_at_most(em.entity_month.get(), limit) {
                Ok(fits) => kept = fits,
                Err(e) => status = Err(e),
            }
        }
        if status.is_ok() {
            if !kept {
                em.entity_month.clear();
                em.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
            } else if em_day_masks && em.entity_month.len() > 0 {
                em.hdr.flags |= SIFT_SMETA_EM_DAY_MASKS;
            } else {
                em.hdr.flags &= !SIFT_SMETA_EM_DAY_MASKS;
            }
        }
    }
    if status.is_ok() {
        let mut src_has_owners = false;
        if !spec_source.is_null() {
            let mut _np = 0u32;
            let mut _mg = 0u64;
            unsafe { sift_f2a_part_source_info(&*spec_source.cast(), &mut _np, &mut _mg, &mut src_has_owners) };
        }
        if !em.part_owners.is_null() || src_has_owners {
            status = unsafe {
                sift_rs_f2a_pcontrib_merge_sources(job.cast::<c_void>(), pcw, pool_limit, &mut em.part_contrib)
            };
        }
    }
    if status.is_ok() {
        status = unsafe {
            crate::cube::pool::sift_rs_f2a_scpool_init_blk(
                mp_pool,
                sift_pg_base::pg::context(root_cx),
                pool_limit,
                crate::f2::cube::abi::SIFT_SCOPE_POOL_BLK,
                crate::f2::cube::abi::SIFT_SCOPE_SPILL_SLOTS,
            )
        };
        if status.is_ok() {
            mp_inited = true;
            unsafe { sift_scpool_attach_budget(mp_pool, pb) };
            let mut mpok = false;
            status = unsafe {
                sift_rs_f2a_mpost_merge_sources(
                    job.cast::<c_void>(),
                    ptr::from_mut(mp_pool),
                    &mut em.member_postings,
                    &mut mpok,
                )
            };
            if status.is_ok() && !mpok {
                status = Err(crate::err_of(
                    SiftStatus::ErrCorruptOtherData,
                    "corrupt scope object: malformed member postings section",
                ));
            }
        }
    }
    if status.is_ok() {
        let lc_src: Vec<*const SiftScopeMetaC> =
            (0..nsrc).map(|i| unsafe { sift_pg_base::guard::opt_slice(jr.src, jr.nsrc as usize)[i].meta }).collect();
        let mut lc_merged: Vec<u8> = Vec::new();
        let mut mlc_merged: Vec<u8> = Vec::new();
        status = unsafe {
            merge_slc_sections(&lc_src, |m| &m.list_cube, true).and_then(|lc| {
                lc_merged = lc;
                merge_slc_sections(&lc_src, |m| &m.member_list_cube, false).map(|mlc| mlc_merged = mlc)
            })
        };
        if status.is_ok() {
            for (buf, dst, flag) in [
                (&lc_merged, &em.list_cube, SIFT_SMETA_LIST_CUBE),
                (&mlc_merged, &em.member_list_cube, SIFT_SMETA_MEMBER_LIST_CUBE),
            ] {
                if !buf.is_empty() {
                    unsafe { dst.set(buf.as_slice().into()) };
                    em.hdr.flags |= flag;
                } else {
                    em.hdr.flags &= !flag;
                }
            }
            unsafe { merge_sample_peak(jr, sift_pg_base::pg::context(root_cx)) };
            status = unsafe { sift_rs_f2a_emit_stream_finish(st_ptr, em) };
            if status.is_ok() {
                st_ptr = ptr::null_mut();
            }
        }
    }
    unsafe {
        if status.is_err() {
            sift_emit_stream_abort(st_ptr.as_mut());
        }
        if mp_inited {
            sift_scpool_close(mp_pool);
        }
        let _ = sift_rs_f2a_pcw_close(pcw);
        sift_scpool_close(em_pool);
    }
    status
}
/// What the pass that writes the merged keys gets from the merge around it.
#[derive(Debug)]
pub struct MergeKeyPass<'a> {
    pub slice_base: &'a [u32],
    pub wide: bool,
    pub st: *mut SiftEmitStreamState,
    pub root_cx: *mut HostMemCtx,
}
pub unsafe fn sift_rs_f2a_merge_keys_serial(
    job: *const SiftScopeMergeJobC,
    pass: MergeKeyPass<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let job = &*job;
        let (jr, m0, nkeys) = (&*job, &*(&*job.src).meta, (&*job.pm).nkeys);
        let mut depth = [0u32; SIFT_SCOPE_TOPK_RINGS_CAP];
        for r in 0..m0.ntopk_rings {
            depth[r as usize] = sift_f2a_scope_ring_depth(&*jr.spec, nkeys, r);
        }
        sift_rs_f2a_scope_merge_key_range(
            &*job,
            pass.slice_base.as_ptr(),
            &depth,
            m0.ntopk_rings,
            pass.wide,
            0,
            nkeys,
            pass.st,
            sift_pg_base::pg::context(pass.root_cx),
        )
    }
}
