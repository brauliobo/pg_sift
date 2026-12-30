use super::*;
use sift_pg_base::zero::FromZeros;
pub(super) fn refresh_run_stream_assembly(
    job: *mut crate::cube::abi::RustRefreshJob,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut StringInfoDataC,
    snap: &SiftRefreshJobSnapC,
    sinfo: &SiftRefreshSpecInfoC,
    old: *const SiftScopeMetaC,
    fresh: &mut SiftScopeMetaC,
    em: &mut SiftEmitC,
    pool: &mut SiftScopePoolC,
    entries_pool: &mut SiftScopePoolC,
    rank_vec: &[u32],
    base: u32,
    live_old: u32,
    renumber: bool,
    track_pcontrib: bool,
    wide: bool,
    pool_inline: u64,
    live_granules: u64,
    cur_cx: *mut HostMemCtx,
    own_scratch: bool,
    scratch_pool: *mut SiftScopePoolC,
    base_order: *mut u32,
    skip_opt_seed: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let oldr = &*old;
        let mut st_ptr = ptr::null_mut();
        sift_rs_f2a_emit_stream_begin(out, sinfo.output, em, pool_inline, cur_cx, &mut st_ptr)?;
        if !skip_opt_seed
            && !em.legacy_f2
            && (oldr.dset_streams.len > 0 || oldr.lazy_groups.len > 0)
            && oldr.hdr.nkeys > 0
            && u64::from(snap.nplans) * 4 < u64::from(oldr.hdr.nkeys) * 3
        {
            sift_rs_f2a_opt_writers_seed(sift_emit_stream_opt(st_ptr), old)?;
        }
        sift_scpool_close(pool);
        sift_scpool_close(entries_pool);
        let zero_sec = crate::f2::cube::empty_section();
        em.l0 = zero_sec;
        em.l0_entries = ptr::null();
        em.l0_entries_sec = zero_sec;
        let mut pcw = SiftPartContribWriterC::default();
        let mut old_pcur: SiftPcontribCursorC = FromZeros::new_zeroed();
        let mut ov_pcur: SiftPcontribCursorC = FromZeros::new_zeroed();
        let mut fresh_pcur: SiftPcontribCursorC = FromZeros::new_zeroed();
        if track_pcontrib {
            sift_rs_f2a_pcw_init_budget(&raw mut pcw, cur_cx, pool_inline, ptr::null_mut())?;
            crate::f2::cube::part_contrib::sift_rs_f2a_pcw_set_borrow_source(
                &raw mut pcw,
                sinfo.output,
            );
            sift_rs_f2a_pcontrib_cursor_init(&raw mut old_pcur, old)?;
            if !oldr.delta_overlay.is_null() {
                sift_rs_f2a_pcontrib_cursor_init(&raw mut ov_pcur, oldr.delta_overlay)?;
            }
        }
        let mut fresh_curs: Vec<SecCursor> = (0..10).map(|_| SecCursor::new()).collect();
        let fresh_secs: [*mut SiftScopeSectionC; 10] = [
            &mut fresh.l1,
            &mut fresh.l2,
            &mut fresh.keydir,
            &mut fresh.topk,
            &mut fresh.monthmap,
            &mut fresh.dayblocks,
            &mut fresh.excl,
            &mut fresh.l2_year,
            &mut fresh.part_cubes,
            &mut fresh.key_part_route,
        ];
        let (topk_blk_fn, cursor_cb, ranked_cb) = (
            sift_f2a_topk_read_blocks_fn(),
            sift_f2a_sec_cursor_cb(),
            sift_f2a_ranked_ref_cb(),
        );
        for ci in 0..10 {
            fresh_curs[ci].wrap(fresh_secs[ci], topk_blk_fn, cursor_cb);
        }
        if track_pcontrib {
            sift_rs_f2a_pcontrib_cursor_init(&raw mut fresh_pcur, fresh)?;
        }
        let mut key_cx = ptr::null_mut();
        sift_f2a_allocset_create(cur_cx, c"scope refresh key".as_ptr(), &mut key_cx)?;
        let (mut ik, mut ip, mut fresh_ik, mut out_ord, mut trim_step) =
            (0u32, 0u32, 0u32, 0u32, 0u32);
        let mut sr = SliceRank {
            rank: if renumber {
                rank_vec.as_ptr()
            } else {
                ptr::null()
            },
            base,
            live_old,
        };
        let ref_fn = if renumber { ranked_cb } else { ptr::null() };
        let mut res: Result<(), sift_host::SiftError> = Ok(());
        while res.is_ok() && (ik < oldr.hdr.nkeys || ip < snap.nplans) {
            let mut obuf = SiftScopeL2RootC::default();
            let (has_o, step) =
                match peek_merge_step(old, ik, oldr.hdr.nkeys, &mut obuf, ip, snap, key_cx) {
                    Ok(v) => v,
                    Err(e) => {
                        res = Err(e);
                        break;
                    }
                };
            let prev_cx = step.prev_cx;
            res = step.res.and_then(|()| {
                if step.take_left {
                    let mut ovbuf = SiftScopeL2RootC::default();
                    let mut ov_ord = u32::MAX;
                    let mut ov_p = ptr::null();
                    if !oldr.delta_overlay.is_null() {
                        sift_rs_f2a_scope_l2_find_ord(
                            &*oldr.delta_overlay,
                            obuf.scope_key,
                            &mut ovbuf,
                            &mut ov_ord,
                            &mut ov_p,
                        )?;
                    }
                    let (src_m, src_o, src_r, pcur) = if !ov_p.is_null() {
                        (
                            oldr.delta_overlay.cast_const(),
                            ov_ord,
                            &ovbuf as *const SiftScopeL2RootC,
                            &raw mut ov_pcur,
                        )
                    } else {
                        (old, ik, &obuf as *const SiftScopeL2RootC, &raw mut old_pcur)
                    };
                    let ref_cb = Some((ref_fn, ptr::from_mut(&mut sr).cast::<c_void>()));
                    let pcw_opt = track_pcontrib.then_some((&raw mut pcw, out_ord, pcur));
                    copy_key_and_pcontrib(st_ptr, (src_m, src_o, src_r), ref_cb, pcw_opt)?;
                    out_ord += 1;
                    ik += 1;
                } else {
                    let pl = &sift_pg_base::guard::opt_slice(snap.plans, snap.nplans as usize)
                        [ip as usize];
                    let mut fbuf = SiftScopeL2RootC::default();
                    let has_f = seek_fresh_key(fresh, &mut fresh_ik, pl.key, &mut fbuf)?;
                    let same = has_o && obuf.scope_key == pl.key;
                    let o_ord = ik;
                    let src_old = if pl.from_overlay {
                        oldr.delta_overlay
                    } else {
                        old
                    };
                    let src_root: *const SiftScopeL2RootC =
                        if pl.from_overlay { pl.old } else { &obuf };
                    let src_ord = if pl.from_overlay { pl.old_ord } else { o_ord };
                    let src_pcur = if pl.from_overlay {
                        &raw mut ov_pcur
                    } else {
                        &raw mut old_pcur
                    };
                    let mut kp = *pl;
                    if same {
                        ik += 1;
                    }
                    ip += 1;
                    sift_rs_f2a_refresh_kept_load(job, &mut kp)?;
                    if same && !has_f && pl.ndrop == 0 && kp.kept_cube.is_null() {
                        sift_rs_f2a_join_rec_copy_stream(
                            st_ptr,
                            src_old,
                            src_ord,
                            src_root,
                            ref_fn,
                            ptr::from_mut(&mut sr).cast::<c_void>(),
                        )?;
                        if track_pcontrib {
                            sift_rs_f2a_pcw_copy_key_filtered(
                                &raw mut pcw,
                                out_ord,
                                src_old,
                                src_root,
                                src_ord,
                                ptr::null(),
                                0,
                                src_pcur,
                                true,
                            )?;
                        }
                        out_ord += 1;
                    } else {
                        let mut emitted = false;
                        sift_rs_f2a_refresh_join_key_stream(
                            st_ptr,
                            &*job,
                            fresh,
                            &kp,
                            if same { o_ord } else { u32::MAX },
                            if has_f { &fbuf } else { ptr::null() },
                            wide,
                            track_pcontrib,
                            ref_fn,
                            ptr::from_mut(&mut sr).cast::<c_void>(),
                            &mut emitted,
                        )?;
                        if emitted {
                            if track_pcontrib {
                                if same {
                                    sift_rs_f2a_pcw_copy_key_filtered(
                                        &raw mut pcw,
                                        out_ord,
                                        src_old,
                                        src_root,
                                        src_ord,
                                        pl.rebuilt_parts,
                                        pl.nrebuilt_parts,
                                        src_pcur,
                                        !has_f && pl.npatched_pcontrib == 0,
                                    )?;
                                    for pc in sift_pg_base::guard::opt_slice(
                                        pl.patched_pcontrib,
                                        pl.npatched_pcontrib as usize,
                                    ) {
                                        sift_rs_f2a_pcw_add_bytes(
                                            &raw mut pcw,
                                            out_ord,
                                            pc.part_id,
                                            pc.bytes,
                                            pc.len,
                                        )?;
                                    }
                                }
                                if has_f {
                                    let mut ford = 0u32;
                                    sift_rs_f2a_scope_root_ordinal(&*fresh, &fbuf, &mut ford)?;
                                    sift_rs_f2a_pcw_copy_key_filtered(
                                        &raw mut pcw,
                                        out_ord,
                                        fresh,
                                        &fbuf,
                                        ford,
                                        ptr::null(),
                                        0,
                                        &raw mut fresh_pcur,
                                        !same,
                                    )?;
                                }
                            }
                            out_ord += 1;
                        }
                    }
                }
                Ok(())
            });
            drop(prev_cx);
            sift_f2a_mcxt_reset(key_cx);
            trim_step = trim_step.wrapping_add(1);
            if res.is_ok() && (trim_step & 255) == 0 {
                res = sift_rs_f2a_scope_meta_trim(old);
            }
        }
        for ci in 0..10 {
            if fresh_curs[ci].wrapped {
                *fresh_secs[ci] = fresh_curs[ci].base;
            }
        }
        sift_f2a_mcxt_delete(key_cx);
        let mut em_pool: SiftScopePoolC = FromZeros::new_zeroed();
        let mut have_em_pool = false;
        let mut mp_pool: SiftScopePoolC = FromZeros::new_zeroed();
        let mut mp_inited = false;
        let fin_res = res.and_then(|()| {
            if track_pcontrib {
                sift_rs_f2a_pcw_finish(
                    &raw mut pcw,
                    sinfo.shape,
                    sinfo.time_leaf >= 0,
                    (oldr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
                    true,
                    &mut em.part_contrib,
                )?;
            }
            if (oldr.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 {
                let added_grans = u64::from(snap.all_hi - snap.all_lo);
                let old_dm = (oldr.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0;
                let fresh_dm = (fresh.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0;
                let fresh_has_em = (fresh.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0;
                let has_unowned = sift_rs_f2a_em_has_unowned(&oldr.entity_month)?;
                if has_unowned {
                    if added_grans == 0 || fresh_has_em {
                        sift_rs_f2a_refresh_part_local_em(
                            job,
                            fresh,
                            src,
                            added_grans,
                            pool_inline,
                            &raw mut em_pool,
                            true,
                            &mut have_em_pool,
                        )?;
                    }
                    em_finish_pool(
                        em,
                        &raw const em_pool,
                        have_em_pool,
                        old_dm && (added_grans == 0 || fresh_dm),
                    );
                } else if snap.nretired_gens == 0 && added_grans == 0 {
                    em.entity_month = oldr.entity_month;
                } else if snap.nretired_gens == 0 && fresh_has_em {
                    if fresh.entity_month.len > 0 && oldr.entity_month.len > 0 {
                        let em_secs = [oldr.entity_month, fresh.entity_month];
                        sift_rs_f2a_scpool_init(&raw mut em_pool, cur_cx, pool_inline)?;
                        let emp = &mut em_pool;
                        emp.borrow_source = if !sinfo.output.is_null() {
                            (&*sinfo.output).borrow_source
                        } else {
                            ptr::null()
                        };
                        have_em_pool = true;
                        let mut em_wr = crate::f2::cube::pool_writer(emp, true);
                        sift_rs_f2a_em_merge_sections(
                            em_secs.as_ptr(),
                            2,
                            ptr::from_mut(&mut em_wr),
                        )?;
                        em.entity_month = sift_scpool_section(emp);
                        if !(old_dm && fresh_dm) {
                            em.hdr.flags &= !SIFT_SMETA_EM_DAY_MASKS;
                        }
                    } else if fresh.entity_month.len > 0 {
                        em.entity_month = fresh.entity_month;
                        if fresh_dm {
                            em.hdr.flags |= SIFT_SMETA_EM_DAY_MASKS;
                        } else {
                            em.hdr.flags &= !SIFT_SMETA_EM_DAY_MASKS;
                        }
                    } else {
                        em.entity_month = oldr.entity_month;
                    }
                } else if live_granules == added_grans && fresh_has_em {
                    em.entity_month = fresh.entity_month;
                    if fresh_dm {
                        em.hdr.flags |= SIFT_SMETA_EM_DAY_MASKS;
                    } else {
                        em.hdr.flags &= !SIFT_SMETA_EM_DAY_MASKS;
                    }
                } else if live_granules > added_grans && (added_grans == 0 || fresh_has_em) {
                    sift_rs_f2a_refresh_partial_em(
                        job,
                        fresh,
                        src,
                        live_granules - added_grans,
                        added_grans,
                        pool_inline,
                        &raw mut em_pool,
                        &mut have_em_pool,
                    )?;
                    em_finish_pool(
                        em,
                        &raw const em_pool,
                        have_em_pool,
                        old_dm && (added_grans == 0 || fresh_dm),
                    );
                } else {
                    em.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
                }
            }
            sift_rs_f2a_scpool_init(&raw mut mp_pool, cur_cx, pool_inline)?;
            mp_inited = true;
            merge_mpost_checked(old, fresh, job, &raw mut mp_pool, &mut em.member_postings)?;
            sift_rs_f2a_emit_stream_finish(st_ptr, em)
        });
        if mp_inited {
            sift_scpool_close(&raw mut mp_pool);
        }
        if track_pcontrib {
            let _ = sift_rs_f2a_pcw_close(&raw mut pcw);
        }
        if have_em_pool {
            sift_scpool_close(&raw mut em_pool);
        }
        let _ = sift_rs_f2a_scope_meta_close(fresh);
        if own_scratch {
            sift_scpool_close(scratch_pool);
        }
        sift_f2a_rjob_set_base_order(&mut *job, ptr::null_mut());
        pfree(base_order);
        fin_res
    }
}
