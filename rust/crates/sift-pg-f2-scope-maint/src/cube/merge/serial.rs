use super::*;
use sift_pg_base::zero::FromZeros;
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
            crate::f2::cube::abi::part_ids_has_multi(sift_pg_base::guard::opt_slice(
                jr.part_ids,
                jr.nparts as usize,
            ))
        };
    }
    if !sp.source.is_null() {
        let (mut _np, mut _mg, mut src_has_owners) = (0u32, 0u64, false);
        // SAFETY: `sp.source` is non-null and valid for the merge job.
        unsafe {
            sift_f2a_part_source_info(sp.source.cast(), &mut _np, &mut _mg, &mut src_has_owners);
            return src_has_owners && (*sp.source).multi_part_ids;
        }
    }
    // Parallel merge workers attach without leader-local `part_ids`/`source`
    // pointers; `sp.multi_part_ids` carries the leader's multi-part owner proof.
    sp.multi_part_ids
}
pub(crate) unsafe fn sift_rs_f2a_scope_merge_key_range(
    job: &SiftScopeMergeJobC,
    slice_base: *const u32,
    depth: *const u32,
    nrings: u32,
    wide: bool,
    key_lo: u32,
    key_hi: u32,
    st: *mut SiftEmitStreamState,
    root_cx: *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let jr = {
            sift_f2a_phase_visit_merge(5);
            job
        };
        let nsrc = jr.nsrc as usize;
        let mut src_meta: Vec<SiftScopeMetaC> = Vec::with_capacity(nsrc.max(1));
        let mut src_win: Vec<MergeSrcWin> = (0..nsrc.max(1)).map(|_| MergeSrcWin::new()).collect();
        for s in 0..nsrc {
            src_meta.push(*(*jr.src.add(s)).meta);
        }
        for (s, meta) in src_meta.iter_mut().enumerate().take(nsrc) {
            merge_win_setup(meta, src_win.as_mut_ptr().add(s));
        }
        let mut js: Vec<SiftJoinSrcC> = vec![FromZeros::new_zeroed(); nsrc.max(1)];
        let mut rbuf = vec![SiftScopeL2RootC::default(); nsrc.max(1)];
        let mut cursor = vec![0u32; nsrc.max(1)];
        let cur_cx = sift_host_current_mcxt();
        let mut key_cx = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_allocset_exact_create(cur_cx, c"scope merge key".as_ptr(), &mut key_cx)
        ));
        let pmr = &*jr.pm;
        let mut status = SiftStatus::Ok;
        if key_lo < key_hi && key_lo > 0 {
            let mut start_key = 0i64;
            status = crate::status_of(err, spm_key_of_res(pmr, key_lo, &mut start_key));
            if status.is_ok() {
                for s in 0..nsrc {
                    status = crate::status_of(
                        err,
                        find_first_root_ge(&src_meta[s], start_key, &mut cursor[s]),
                    );
                    if !status.is_ok() {
                        break;
                    }
                }
            }
        }
        let allow_part_local = merge_job_allow_part_local(jr);
        let sliced_cb = sift_f2a_merge_sliced_ref_cb();
        for o in key_lo..key_hi {
            if !status.is_ok() {
                break;
            }
            status = sift_host_check_interrupts(err);
            if !status.is_ok() {
                break;
            }
            let mut key = 0i64;
            status = crate::status_of(err, spm_key_of_res(pmr, o, &mut key));
            if !status.is_ok() {
                break;
            }
            let mut nhave = 0u32;
            let mut only = 0usize;
            for (s, jsrc) in sift_pg_base::guard::opt_slice(jr.src, nsrc)
                .iter()
                .enumerate()
            {
                let sb = *slice_base.add(s);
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
                    status =
                        crate::status_of(err, scope_root_at(&src_meta[s], cursor[s], &mut rbuf[s]));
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
                let old = sift_f2a_mcxt_switch(key_cx);
                let mut can_copy =
                    nhave == 1 && js[only].gidx_shift == 0 && js[only].part_gidx_map.is_null();
                if can_copy {
                    let mut has_coal = false;
                    status = crate::status_of(
                        err,
                        sift_rs_f2a_join_key_has_coalescible(
                            js[only].meta,
                            js[only].root,
                            &mut has_coal,
                        ),
                    );
                    if !status.is_ok() {
                        sift_f2a_mcxt_switch(old);
                        break;
                    }
                    if has_coal {
                        can_copy = false;
                    }
                }
                if can_copy {
                    let mut sb_val = js[only].slice_base;
                    status = crate::status_of(
                        err,
                        sift_rs_f2a_join_rec_copy_stream(
                            st,
                            js[only].meta,
                            cursor[only],
                            js[only].root,
                            if sb_val != 0 { sliced_cb } else { ptr::null() },
                            ptr::from_mut(&mut sb_val).cast::<c_void>(),
                        ),
                    );
                } else {
                    let mut _em = false;
                    status = crate::status_of(
                        err,
                        sift_rs_f2a_join_key_stream(
                            st,
                            &*jr.spec,
                            key,
                            js.as_ptr(),
                            jr.nsrc,
                            depth,
                            nrings,
                            wide,
                            true,
                            allow_part_local,
                            ptr::null(),
                            ptr::null_mut(),
                            &mut _em,
                        ),
                    );
                }
                if status.is_ok() && ((o & 63) == 0 || o + 1 == key_hi) {
                    merge_sample_peak(jr, root_cx);
                }
                sift_f2a_mcxt_switch(old);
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
                        status = set_err(err, SiftStatus::ErrInvariant, &msg);
                        break;
                    }
                }
            } else if key_lo < key_hi {
                let mut end_key = 0i64;
                status = crate::status_of(err, spm_key_of_res(pmr, key_hi - 1, &mut end_key));
                if status.is_ok() {
                    for s in 0..nsrc {
                        let m = &src_meta[s];
                        if key_hi == pmr.nkeys {
                            if cursor[s] != m.hdr.nkeys {
                                let msg = format!(
                                    "scope merge: source {s} has a key past pair map ({} of {})",
                                    cursor[s], m.hdr.nkeys
                                );
                                status = set_err(err, SiftStatus::ErrInvariant, &msg);
                                break;
                            }
                        } else if cursor[s] < m.hdr.nkeys {
                            status =
                                crate::status_of(err, scope_root_at(m, cursor[s], &mut rbuf[s]));
                            if !status.is_ok() {
                                break;
                            }
                            if rbuf[s].scope_key <= end_key {
                                let msg = format!(
                                    "scope merge: source {s} has a key the pair map does not order"
                                );
                                status = set_err(err, SiftStatus::ErrInvariant, &msg);
                                break;
                            }
                        }
                    }
                }
            }
        }
        sift_f2a_mcxt_delete_release(key_cx);
        status
    })
}
unsafe fn merge_entity_months(
    job: &SiftScopeMergeJobC,
    pool: *mut SiftScopePoolC,
    pool_limit: u64,
    res_out: &mut SiftScopeSectionC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut secs = Vec::with_capacity(job.nsrc as usize);
        for s in 0..(job.nsrc as usize) {
            let em_sec = (*(*job.src.add(s)).meta).entity_month;
            if em_sec.len > 0 {
                secs.push(em_sec);
            }
        }
        if secs.len() == 1 {
            *res_out = secs[0];
            return SiftStatus::Ok;
        }
        if secs.len() > 1 {
            let mcxt = sift_host_current_mcxt();
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scpool_init(pool, mcxt, pool_limit)
            ));
            let mut em_wr = crate::f2::cube::pool_append_writer(pool);
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_em_merge_sections(
                    secs.as_ptr(),
                    secs.len() as u32,
                    ptr::from_mut(&mut em_wr)
                )
            ));
            *res_out = sift_scpool_section(pool);
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_rs_f2a_scope_merge_with(
    job: *const SiftScopeMergeJobC,
    out: *mut StringInfoDataC,
    keys_fn: *const c_void,
    months_fn: *const c_void,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let jr = unsafe {
            sift_f2a_phase_visit_merge(6);
            &*job
        };
        let nsrc = jr.nsrc as usize;
        let m0 = unsafe { &*(*jr.src).meta };
        let root_cx = sift_host_current_mcxt();
        let mut total = 0u32;
        let mut part_budget = 0usize;
        let mut pool_limit = 0u64;
        let mut spec_pb = ptr::null_mut();
        let mut spec_output = ptr::null_mut();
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
                job,
                &mut total,
                &mut part_budget,
                &mut pool_limit,
                &mut spec_pb,
                &mut spec_output,
                &mut spec_source,
                &mut spec_schema_hash,
                &mut spec_meta_epoch,
                spec_stamps.as_mut_ptr(),
                &mut spec_absorbed,
                &mut spec_nrows,
                &mut spec_legacy_f2,
                &mut spec_opt_v2,
            );
        }
        let mut local_budget = crate::f2::cube::new_pool_budget(part_budget, root_cx);
        let pb = if !spec_pb.is_null() {
            spec_pb
        } else {
            &mut local_budget
        };
        if !jr.peak_bytes.is_null() {
            unsafe { *jr.peak_bytes = 0 };
        }
        let mut routes: Vec<SiftScopeSectionC> = Vec::with_capacity(nsrc);
        let mut all_em = true;
        let mut em_day_masks = true;
        for s in 0..nsrc {
            let ms = unsafe { &*(*jr.src.add(s)).meta };
            if ms.ntopk_rings != m0.ntopk_rings
                || ((ms.hdr.flags ^ m0.hdr.flags) & !LAYOUT_FLAGS) != 0
            {
                let msg = format!(
                    "scope merge: source {s} has another shape (flags {:x}, {:x})",
                    ms.hdr.flags, m0.hdr.flags
                );
                return set_err(err, SiftStatus::ErrInvariant, &msg);
            }
            let mut eq = false;
            crate::try_status!(unsafe {
                crate::status_of(
                    err,
                    sift_rs_f2a_scope_sections_equal(&ms.dict, &m0.dict, &mut eq),
                )
            });
            if !eq {
                let msg = format!("scope merge: source {s} has another dictionary");
                return set_err(err, SiftStatus::ErrInvariant, &msg);
            }
            if (ms.hdr.flags & SIFT_SMETA_ENTITY_MONTH) == 0 {
                all_em = false;
            }
            if (ms.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) == 0 {
                em_day_masks = false;
            }
            if ms.ent_route.len > 0 {
                routes.push(ms.ent_route);
            }
        }
        let mut flat = crate::f2::cube::writer_with_append(
            sift_f2a_scope_write_flat_fn(),
            out.cast::<c_void>(),
            if !out.is_null() {
                unsafe { (*out).len as u64 }
            } else {
                0
            },
        );
        let dest: *mut SiftScopeWriteC = if !spec_output.is_null() {
            spec_output
        } else {
            &mut flat
        };
        if unsafe { (*dest).len } != 0 {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope merge: the output is not empty",
            );
        }
        let mut slice_base = vec![0u32; nsrc.max(1)];
        let mut l0 = MergeL0 {
            job,
            n: 0,
            source: 0,
            first: 0,
            cur_off: 0,
        };
        crate::try_status!(unsafe { merge_slices(jr, dest, &mut slice_base, &mut l0, err) });
        let mut em: SiftEmitC = FromZeros::new_zeroed();
        let em = unsafe {
            let p = &mut em;
            p.hdr = m0.hdr;
            sift_emit_parts(&mut *p, spec_source, jr.parts, jr.nparts);
            let mut src_has_owners = false;
            if !spec_source.is_null() {
                let mut _np = 0u32;
                let mut _mg = 0u64;
                sift_f2a_part_source_info(
                    spec_source.cast(),
                    &mut _np,
                    &mut _mg,
                    &mut src_has_owners,
                );
            }
            if !jr.part_ids.is_null() && !src_has_owners {
                p.part_owners = jr.part_ids;
            }
            p.hdr.total_granules = u64::from(total);
            p.hdr.schema_hash = spec_schema_hash;
            p.hdr.meta_epoch = spec_meta_epoch;
            ptr::copy_nonoverlapping(
                spec_stamps.as_ptr().cast::<u8>(),
                p.hdr.stamps.as_mut_ptr().cast::<u8>(),
                size_of::<[u64; 9]>(),
            );
            p.map_meas = ptr::from_ref(&m0.map_meas).cast::<c_void>();
            p.base_bins = if m0.has_base_bins {
                ptr::from_ref(&m0.base_bins).cast::<c_void>()
            } else {
                ptr::null()
            };
            p.list_meas = ptr::from_ref(&m0.list_meas).cast::<c_void>();
            p.absorbed = spec_absorbed;
            p.dim_desc = m0.dim_desc.as_ptr();
            p.ndims_meta = m0.ndims_meta;
            p.rollup_def = m0.rollup_def.as_ptr();
            p.nrollups_meta = m0.nrollups_meta;
            p.pairs = jr.pm;
            p.l0.len = (*dest).len;
            p.l0_entries = ptr::null();
            p.l0_entries_sec = SiftScopeSectionC {
                p: ptr::null(),
                len: u64::from(l0.n) * (size_of::<SiftScopeL0SliceEntryC>() as u64),
                off: 0,
                read: sift_f2a_merge_entries_cb(),
                arg: ptr::from_mut(&mut l0).cast::<c_void>(),
            };
            p.l0_nentries = l0.n;
            p.dict = m0.dict;
            p.route_union = if routes.is_empty() {
                ptr::null()
            } else {
                routes.as_ptr()
            };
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
        let mut status = unsafe {
            crate::status_of(
                err,
                sift_rs_f2a_emit_stream_begin(
                    ptr::null_mut(),
                    dest,
                    em,
                    pool_limit,
                    root_cx,
                    &mut st_ptr,
                ),
            )
        };
        if status.is_ok() {
            unsafe {
                sift_emit_stream_set_budget(&mut *st_ptr, pb);
                sift_emit_stream_share_room(&mut *st_ptr, part_budget as u64);
                sift_emit_stream_set_peak(&mut *st_ptr, root_cx, jr.peak_bytes);
                merge_sample_peak(jr, root_cx);
            }
            em.l0 = crate::f2::cube::empty_section();
            em.l0_entries = ptr::null();
            em.l0_entries_sec = em.l0;
            status = unsafe {
                crate::status_of(
                    err,
                    sift_f2a_merge_call_keys_fn(
                        keys_fn,
                        job,
                        slice_base.as_ptr(),
                        total > SIFT_TOPK_COMPACT_GRANS as u32,
                        st_ptr.cast::<c_void>(),
                        root_cx,
                        arg,
                    ),
                )
            };
        }
        if status.is_ok() {
            if all_em && !months_fn.is_null() {
                status = unsafe {
                    crate::status_of(err, sift_rs_f2a_scpool_init(em_pool, root_cx, pool_limit))
                };
                if status.is_ok() {
                    unsafe { sift_scpool_attach_budget(em_pool, pb) };
                    let mut wr = crate::f2::cube::pool_append_writer(em_pool);
                    status = unsafe {
                        crate::status_of(
                            err,
                            sift_f2a_merge_call_months_fn(months_fn, &mut wr, arg),
                        )
                    };
                    if status.is_ok() {
                        em.entity_month = unsafe { sift_scpool_section(em_pool) };
                    }
                }
            } else if all_em {
                status = unsafe {
                    crate::status_of(
                        err,
                        merge_entity_months(jr, em_pool, pool_limit, &mut em.entity_month),
                    )
                };
            }
        }
        if status.is_ok() {
            let mut kept = all_em;
            if kept && spec_nrows > 0 && em.entity_month.len > 0 {
                let mut nent = 0u32;
                status = unsafe {
                    crate::status_of(err, sift_rs_f2a_em_nentries(&em.entity_month, &mut nent))
                };
                if status.is_ok() {
                    let min_rows = if !em.map_meas.is_null()
                        && unsafe { *em.map_meas.cast::<u16>() } > 0
                    {
                        SIFT_ENT_MONTH_MAP_MIN_ROWS
                    } else {
                        SIFT_ENT_MONTH_MIN_ROWS
                    };
                    kept = u64::from(nent) <= spec_nrows / min_rows;
                }
            }
            if status.is_ok() {
                if !kept {
                    em.entity_month = crate::f2::cube::empty_section();
                    em.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
                } else if em_day_masks && em.entity_month.len > 0 {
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
                unsafe {
                    sift_f2a_part_source_info(
                        spec_source.cast(),
                        &mut _np,
                        &mut _mg,
                        &mut src_has_owners,
                    )
                };
            }
            if !em.part_owners.is_null() || src_has_owners {
                status = unsafe {
                    crate::status_of(
                        err,
                        sift_rs_f2a_pcontrib_merge_sources(
                            job.cast::<c_void>(),
                            pcw,
                            pool_limit,
                            &mut em.part_contrib,
                        ),
                    )
                };
            }
        }
        if status.is_ok() {
            status = unsafe {
                crate::status_of(err, sift_rs_f2a_scpool_init(mp_pool, root_cx, pool_limit))
            };
            if status.is_ok() {
                mp_inited = true;
                unsafe { sift_scpool_attach_budget(mp_pool, pb) };
                let mut mpok = false;
                status = unsafe {
                    crate::status_of(
                        err,
                        sift_rs_f2a_mpost_merge_sources(
                            job.cast::<c_void>(),
                            ptr::from_mut(mp_pool),
                            &mut em.member_postings,
                            &mut mpok,
                        ),
                    )
                };
                if status.is_ok() && !mpok {
                    status = set_err(
                        err,
                        SiftStatus::ErrCorruptOtherData,
                        "corrupt scope object: malformed member postings section",
                    );
                }
            }
        }
        if status.is_ok() {
            let lc_src: Vec<*const SiftScopeMetaC> = (0..nsrc)
                .map(|i| unsafe { (*jr.src.add(i)).meta })
                .collect();
            let lc_d = unsafe { palloc(256, false) }.cast::<c_char>();
            let mut lc_buf = StringInfoDataC {
                data: lc_d,
                len: 0,
                maxlen: 256,
                cursor: 0,
            };
            let mut has_lc = false;
            if !lc_src.is_empty() {
                status = unsafe {
                    crate::status_of(
                        err,
                        sift_f2a_slc_merge(lc_src.as_ptr(), jr.nsrc, &mut lc_buf, &mut has_lc),
                    )
                };
            }
            if status.is_ok() {
                if has_lc {
                    em.list_cube = SiftScopeSectionC {
                        p: lc_buf.data,
                        len: lc_buf.len as u64,
                        off: 0,
                        read: ptr::null(),
                        arg: ptr::null_mut(),
                    };
                    em.hdr.flags |= SIFT_SMETA_LIST_CUBE;
                } else {
                    em.hdr.flags &= !SIFT_SMETA_LIST_CUBE;
                }
                unsafe { merge_sample_peak(jr, root_cx) };
                status =
                    unsafe { crate::status_of(err, sift_rs_f2a_emit_stream_finish(st_ptr, em)) };
                if status.is_ok() {
                    st_ptr = ptr::null_mut();
                }
            }
            unsafe { pfree(lc_buf.data) };
        }
        if status.is_ok() {
            unsafe {
                if mp_inited {
                    sift_scpool_close(mp_pool);
                }
                let _ = crate::status_of(err, sift_rs_f2a_pcw_close(pcw));
                sift_scpool_close(em_pool);
            }
        } else {
            let mut eb_c = SiftErrBuf::default();
            unsafe {
                sift_emit_stream_abort(st_ptr);
                if mp_inited {
                    sift_scpool_close_unwind(&mut *mp_pool);
                }
                let _ = crate::status_of(&mut eb_c, sift_rs_f2a_pcw_close(pcw));
                sift_scpool_close_unwind(&mut *em_pool);
            }
        }
        status
    })
}
pub unsafe fn sift_rs_f2a_merge_keys_serial(
    job: *const SiftScopeMergeJobC,
    slice_base: *const u32,
    wide: bool,
    st: *mut SiftEmitStreamState,
    root_cx: *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (jr, m0, nkeys) = (&*job, &*(*(*job).src).meta, (*(*job).pm).nkeys);
        let mut depth = [0u32; SIFT_SCOPE_TOPK_RINGS_CAP];
        for r in 0..m0.ntopk_rings {
            depth[r as usize] = sift_f2a_scope_ring_depth(&*jr.spec, nkeys, r);
        }
        crate::status_of(
            err,
            sift_rs_f2a_scope_merge_key_range(
                &*job,
                slice_base,
                depth.as_ptr(),
                m0.ntopk_rings,
                wide,
                0,
                nkeys,
                st,
                root_cx,
            ),
        )
    })
}
