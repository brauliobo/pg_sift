use super::*;
use crate::cube::abi::Section;
use crate::cube::native_v3_read::ContribCursor;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub(super) fn refresh_run_stream_assembly(
    job: &mut crate::cube::abi::RustRefreshJob<'_>,
    src: &crate::cube::abi::SiftScopeGranSourceC,
    sinfo: &SiftRefreshSpecInfoC,
    old: &SiftScopeMetaC,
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
    cur_cx: &HostMemCtx,
    own_scratch: bool,
    scratch_pool: &mut SiftScopePoolC,
    skip_opt_seed: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let oldr = old;
        let overlay_meta = crate::cube::views::MetaView::new(old).delta_overlay();
        let mut st_ptr = sift_rs_f2a_emit_stream_begin(sinfo.output.required()?, em, pool_inline, cur_cx)?;
        if !skip_opt_seed
            && !em.legacy_f2
            && (oldr.dset_streams.len() > 0 || oldr.lazy_groups.len() > 0)
            && oldr.hdr.nkeys > 0
            && u64::from(job.nplans) * 4 < u64::from(oldr.hdr.nkeys) * 3
        {
            sift_rs_f2a_opt_writers_seed(sift_emit_stream_opt(&mut st_ptr), old)?;
        }
        sift_scpool_close(pool);
        sift_scpool_close(entries_pool);
        let zero_sec = Section::EMPTY;
        em.l0.set(zero_sec);
        em.l0_entries = ptr::null();
        em.l0_entries_sec.set(zero_sec);
        let mut pcw = SiftPartContribWriterC::default();
        let mut old_pcur = ContribCursor::default();
        let mut ov_pcur = ContribCursor::default();
        let mut fresh_pcur = ContribCursor::default();
        if track_pcontrib {
            sift_rs_f2a_pcw_init_budget(&mut pcw, cur_cx, pool_inline, None)?;
            crate::f2::cube::part_contrib::sift_rs_f2a_pcw_set_borrow_source(
                Some(&mut pcw),
                sinfo.output.borrow_source(),
            );
            old_pcur = ContribCursor::open(old)?;
            if let Some(meta) = overlay_meta {
                ov_pcur = ContribCursor::open(meta)?;
            }
        }
        let mut windowed = fresh.alias();
        let base_secs = fresh.alias();
        let fresh = &windowed;
        let wrapped = |m: &SiftScopeMetaC| -> [*const SiftScopeSectionC; 10] {
            [
                &m.l1,
                &m.l2,
                &m.keydir,
                &m.topk,
                &m.monthmap,
                &m.dayblocks,
                &m.excl,
                &m.l2_year,
                &m.part_cubes,
                &m.key_part_route,
            ]
        };
        let cursors = wrapped(&base_secs).map(|field| SecCursor::over(&*field));
        for (field, cursor) in wrapped(fresh).into_iter().zip(&cursors) {
            if let Some(cursor) = cursor {
                (*field).set(Section::stream(cursor, (*field).len()));
            }
        }
        if track_pcontrib {
            fresh_pcur = ContribCursor::open(fresh)?;
        }
        let mut key_cx = ptr::null_mut();
        sift_f2a_allocset_create(cur_cx, c"scope refresh key".as_ptr(), &mut key_cx)?;
        let (mut ik, mut ip, mut fresh_ik, mut out_ord, mut trim_step) = (0u32, 0u32, 0u32, 0u32, 0u32);
        let renumbered = |mut rf: SiftScopeGranRefC| {
            if rf.slice_id < SIFT_SCOPE_INLINE_SCAN {
                rf.slice_id =
                    if rf.slice_id < base { rank_vec[rf.slice_id as usize] } else { live_old + (rf.slice_id - base) };
            }
            Ok(rf)
        };
        let remap = renumber.then_some(&renumbered as &RefMapper<'_>);
        let mut res: Result<(), sift_host::SiftError> = Ok(());
        while res.is_ok() && (ik < oldr.hdr.nkeys || ip < job.nplans) {
            let mut obuf = SiftScopeL2RootC::default();
            let (has_o, step) =
                match peek_merge_step(Some(old), ik, &mut obuf, ip, job, sift_pg_base::pg::context(key_cx)) {
                    Ok(v) => v,
                    Err(e) => {
                        res = Err(e);
                        break;
                    }
                };
            let prev_cx = step.prev_cx;
            res = step.res.and_then(|()| {
                if step.take_left {
                    let overlay = match overlay_meta {
                        Some(ov) => sift_rs_f2a_scope_l2_find_ord(ov, obuf.scope_key)?,
                        None => None,
                    };
                    let (src_m, src_o, src_r, pcur) = if let Some((ov_ord, ovbuf)) = &overlay {
                        (overlay_meta, *ov_ord, ovbuf, &mut ov_pcur)
                    } else {
                        (Some(old), ik, &obuf, &mut old_pcur)
                    };
                    let pcw_opt = track_pcontrib.then_some((&raw mut pcw, out_ord, pcur));
                    copy_key_and_pcontrib(&mut *st_ptr, (src_m, src_o, src_r), remap, pcw_opt)?;
                    out_ord += 1;
                    ik += 1;
                } else {
                    let pl = &sift_pg_base::guard::opt_slice(job.plans, job.nplans as usize)[ip as usize];
                    let mut fbuf = SiftScopeL2RootC::default();
                    let has_f = seek_fresh_key(fresh, &mut fresh_ik, pl.key, &mut fbuf)?;
                    let same = has_o && obuf.scope_key == pl.key;
                    let o_ord = ik;
                    let src_old = if pl.from_overlay {
                        overlay_meta.ok_or_else(|| {
                            crate::err_of(SiftStatus::ErrInvariant, "scope merge: missing overlay for planned key")
                        })?
                    } else {
                        old
                    };
                    let src_root: *const SiftScopeL2RootC = if pl.from_overlay { pl.old } else { &obuf };
                    let src_ord = if pl.from_overlay { pl.old_ord } else { o_ord };
                    let src_pcur = if pl.from_overlay { &mut ov_pcur } else { &mut old_pcur };
                    let mut kp = *pl;
                    if same {
                        ik += 1;
                    }
                    ip += 1;
                    sift_rs_f2a_refresh_kept_load(job, &mut kp)?;
                    if same && !has_f && pl.ndrop == 0 && kp.kept_cube.is_null() {
                        sift_rs_f2a_join_rec_copy_stream(&mut *st_ptr, src_old, src_ord, &*src_root, remap)?;
                        if track_pcontrib {
                            sift_rs_f2a_pcw_copy_key_filtered(
                                &raw mut pcw,
                                out_ord,
                                src_old,
                                src_root,
                                src_ord,
                                &[],
                                Some(src_pcur),
                                true,
                            )?;
                        }
                        out_ord += 1;
                    } else {
                        let mut emitted = false;
                        sift_rs_f2a_refresh_join_key_stream(
                            &mut st_ptr,
                            job,
                            fresh,
                            &kp,
                            if same { o_ord } else { u32::MAX },
                            has_f.then_some(&fbuf),
                            wide,
                            track_pcontrib,
                            remap,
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
                                        opt_slice(pl.rebuilt_parts, pl.nrebuilt_parts as usize),
                                        Some(src_pcur),
                                        !has_f && pl.npatched_pcontrib == 0,
                                    )?;
                                    for pc in sift_pg_base::guard::opt_slice(
                                        pl.patched_pcontrib,
                                        pl.npatched_pcontrib as usize,
                                    ) {
                                        sift_rs_f2a_pcw_add_bytes(
                                            &mut pcw,
                                            out_ord,
                                            pc.part_id,
                                            sift_pg_base::guard::opt_slice(pc.bytes.cast(), pc.len as usize),
                                        )?;
                                    }
                                }
                                if has_f {
                                    let ford = sift_rs_f2a_scope_root_ordinal(&*fresh, &fbuf)?;
                                    sift_rs_f2a_pcw_copy_key_filtered(
                                        &raw mut pcw,
                                        out_ord,
                                        fresh,
                                        &fbuf,
                                        ford,
                                        &[],
                                        Some(&mut fresh_pcur),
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
        sift_f2a_mcxt_delete(key_cx);
        let mut em_pool: SiftScopePoolC = FromZeros::new_zeroed();
        let mut have_em_pool = false;
        let mut mp_pool: SiftScopePoolC = FromZeros::new_zeroed();
        let mut mp_inited = false;
        let fin_res = res.and_then(|()| {
            if track_pcontrib {
                sift_rs_f2a_pcw_finish(
                    &mut pcw,
                    sinfo.shape,
                    sinfo.time_leaf >= 0,
                    (oldr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
                    true,
                )
                .map(|sec| em.part_contrib.set(sec))?;
            }
            if (oldr.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 {
                let added_grans = u64::from(job.all_hi - job.all_lo);
                let old_dm = (oldr.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0;
                let fresh_dm = (fresh.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0;
                let fresh_has_em = (fresh.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0;
                let has_unowned = em_has_unowned(oldr.entity_month.get())?;
                if has_unowned {
                    if added_grans == 0 || fresh_has_em {
                        sift_rs_f2a_refresh_part_local_em(
                            job,
                            fresh,
                            src,
                            added_grans,
                            pool_inline,
                            &mut em_pool,
                            true,
                            &mut have_em_pool,
                        )?;
                    }
                    em_finish_pool(em, &mut em_pool, have_em_pool, old_dm && (added_grans == 0 || fresh_dm));
                } else if job.nretired_gens == 0 && added_grans == 0 {
                    em.entity_month.set(oldr.entity_month.get());
                } else if job.nretired_gens == 0 && fresh_has_em {
                    if fresh.entity_month.len() > 0 && oldr.entity_month.len() > 0 {
                        let em_secs = [oldr.entity_month.get(), fresh.entity_month.get()];
                        crate::cube::pool::sift_scpool_init(&mut em_pool, cur_cx, pool_inline)?;
                        let emp = &mut em_pool;
                        emp.borrow_source = sinfo.output.borrow_source();
                        have_em_pool = true;
                        em_merge_sections(&em_secs, &EmMerge::default(), emp)?;
                        em.entity_month.set(sift_scpool_section(emp));
                        if !(old_dm && fresh_dm) {
                            em.hdr.flags &= !SIFT_SMETA_EM_DAY_MASKS;
                        }
                    } else if fresh.entity_month.len() > 0 {
                        em.entity_month.set(fresh.entity_month.get());
                        if fresh_dm {
                            em.hdr.flags |= SIFT_SMETA_EM_DAY_MASKS;
                        } else {
                            em.hdr.flags &= !SIFT_SMETA_EM_DAY_MASKS;
                        }
                    } else {
                        em.entity_month.set(oldr.entity_month.get());
                    }
                } else if live_granules == added_grans && fresh_has_em {
                    em.entity_month.set(fresh.entity_month.get());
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
                        &mut em_pool,
                        &mut have_em_pool,
                    )?;
                    em_finish_pool(em, &mut em_pool, have_em_pool, old_dm && (added_grans == 0 || fresh_dm));
                } else {
                    em.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
                }
            }
            crate::cube::pool::sift_scpool_init(&mut mp_pool, cur_cx, pool_inline)?;
            mp_inited = true;
            merge_mpost_checked(old, fresh, job, &mut mp_pool, &mut em.member_postings)?;
            sift_rs_f2a_emit_stream_finish(st_ptr, em)
        });
        if mp_inited {
            sift_scpool_close(&mut mp_pool);
        }
        if track_pcontrib {
            let _ = sift_rs_f2a_pcw_close(&mut pcw);
        }
        if have_em_pool {
            sift_scpool_close(&mut em_pool);
        }
        let _ = sift_rs_f2a_scope_meta_close(&mut windowed);
        if own_scratch {
            sift_scpool_close(scratch_pool);
        }
        fin_res
    }
}
