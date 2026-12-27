use super::*;

pub(super) struct RefreshStreamArgs<'a> {
    pub(super) job: *mut c_void,
    pub(super) src: *const c_void,
    pub(super) out: *mut StringInfoDataC,
    pub(super) snap: &'a SiftRefreshJobSnapC,
    pub(super) sinfo: &'a SiftRefreshSpecInfoC,
    pub(super) old: *const SiftScopeMetaC,
    pub(super) fresh: &'a mut SiftScopeMetaC,
    pub(super) em: &'a mut SiftEmitC,
    pub(super) pool: &'a mut SiftScopePoolC,
    pub(super) entries_pool: &'a mut SiftScopePoolC,
    pub(super) rank_vec: &'a [u32],
    pub(super) base: u32,
    pub(super) live_old: u32,
    pub(super) renumber: bool,
    pub(super) track_pcontrib: bool,
    pub(super) wide: bool,
    pub(super) pool_inline: u64,
    pub(super) live_granules: u64,
    pub(super) cur_cx: *mut HostMemCtx,
    pub(super) own_scratch: bool,
    pub(super) scratch_pool: *mut SiftScopePoolC,
    pub(super) base_order: *mut u32,
    pub(super) err: *mut SiftErrBuf,
}

pub(super) unsafe fn refresh_run_stream_assembly(args: RefreshStreamArgs<'_>) -> SiftStatus {
    let RefreshStreamArgs {
        job,
        src,
        out,
        snap,
        sinfo,
        old,
        fresh,
        em,
        pool,
        entries_pool,
        rank_vec,
        base,
        live_old,
        renumber,
        track_pcontrib,
        wide,
        pool_inline,
        live_granules,
        cur_cx,
        own_scratch,
        scratch_pool,
        base_order,
        err,
    } = args;
    // SAFETY: `old` is valid for the duration of refresh assembly.
    let oldr = unsafe { &*old };

    // Full streaming assembly
    let mut st_ptr: *mut SiftEmitStreamState = ptr::null_mut();
    // SAFETY: opens streaming emitter.
    crate::try_status!(unsafe {
        sift_rs_f2a_emit_stream_begin(out, sinfo.output, em, pool_inline, cur_cx, &mut st_ptr, err)
    });
    if !em.legacy_f2
        && (oldr.dset_streams.len > 0 || oldr.lazy_groups.len > 0)
        && oldr.hdr.nkeys > 0
        && snap.nplans * 2 < oldr.hdr.nkeys
    {
        // SAFETY: seeds opt writers from `old`.
        crate::try_status!(unsafe {
            sift_rs_f2a_opt_writers_seed(sift_emit_stream_opt(st_ptr), old.cast::<c_void>(), err)
        });
    }
    // SAFETY: closes L0 pools immediately after L0 emission.
    unsafe {
        sift_scpool_close(pool);
        sift_scpool_close(entries_pool);
    }
    let zero_sec = crate::f2::cube::empty_section();
    em.l0 = zero_sec;
    em.l0_entries = ptr::null();
    em.l0_entries_sec = zero_sec;

    let mut pcw = MaybeUninit::<SiftPartContribWriterC>::zeroed();
    let mut old_pcur = MaybeUninit::<SiftPcontribCursorC>::zeroed();
    let mut ov_pcur = MaybeUninit::<SiftPcontribCursorC>::zeroed();
    let mut fresh_pcur = MaybeUninit::<SiftPcontribCursorC>::zeroed();
    if track_pcontrib {
        // SAFETY: initializes `pcw` and source cursors.
        crate::try_status!(unsafe {
            sift_rs_f2a_pcw_init_budget(pcw.as_mut_ptr(), cur_cx, pool_inline, ptr::null_mut(), err)
        });
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        crate::try_status!(unsafe {
            sift_rs_f2a_pcontrib_cursor_init(old_pcur.as_mut_ptr(), old, err)
        });
        if !oldr.delta_overlay.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            crate::try_status!(unsafe {
                sift_rs_f2a_pcontrib_cursor_init(
                    ov_pcur.as_mut_ptr(),
                    oldr.delta_overlay.cast::<SiftScopeMetaC>(),
                    err,
                )
            });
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
    // SAFETY: wraps fresh stream-backed sections with 2-slot LRU read cursors.
    let (topk_blk_fn, cursor_cb, ranked_cb) = unsafe {
        (
            sift_f2a_topk_read_blocks_fn(),
            sift_f2a_sec_cursor_cb(),
            sift_f2a_ranked_ref_cb(),
        )
    };
    for ci in 0..10 {
        // SAFETY: `fresh_curs` is fixed-size and not moved during key loop.
        unsafe { fresh_curs[ci].wrap(fresh_secs[ci], topk_blk_fn, cursor_cb) };
    }
    if track_pcontrib {
        // SAFETY: initializes fresh pcontrib cursor after wrapping sections.
        crate::try_status!(unsafe {
            sift_rs_f2a_pcontrib_cursor_init(fresh_pcur.as_mut_ptr(), fresh, err)
        });
    }

    let mut key_cx: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: creates `key_cx`.
    crate::try_status!(unsafe {
        sift_f2a_allocset_create(cur_cx, c"scope refresh key".as_ptr(), &mut key_cx, err)
    });

    let mut ik = 0u32;
    let mut ip = 0u32;
    let mut fresh_ik = 0u32;
    let mut out_ord = 0u32;
    let mut trim_step = 0u32;
    let mut status = SiftStatus::Ok;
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

    while status.is_ok() && (ik < oldr.hdr.nkeys || ip < snap.nplans) {
        let mut obuf = SiftScopeL2RootC::default();
        // SAFETY: peeks old root `ik`, switches to `key_cx`, and checks interrupts.
        let (has_o, step) = match unsafe {
            peek_merge_step(old, ik, oldr.hdr.nkeys, &mut obuf, ip, snap, key_cx, err)
        } {
            Ok(v) => v,
            Err(st) => {
                status = st;
                break;
            }
        };
        let prev_cx = step.prev_cx;
        status = step.st;
        if status.is_ok() {
            if step.take_left {
                let mut ovbuf = SiftScopeL2RootC::default();
                let mut ov_ord = u32::MAX;
                let mut ov_p: *const SiftScopeL2RootC = ptr::null();
                if !oldr.delta_overlay.is_null() {
                    // SAFETY: checks delta overlay for key.
                    status = unsafe {
                        sift_rs_f2a_scope_l2_find_ord(
                            oldr.delta_overlay.cast::<SiftScopeMetaC>(),
                            obuf.scope_key,
                            &mut ovbuf,
                            &mut ov_ord,
                            &mut ov_p,
                            err,
                        )
                    };
                }
                if status.is_ok() {
                    let (src_m, src_o, src_r, pcur) = if !ov_p.is_null() {
                        (
                            oldr.delta_overlay.cast::<SiftScopeMetaC>().cast_const(),
                            ov_ord,
                            &ovbuf as *const SiftScopeL2RootC,
                            ov_pcur.as_mut_ptr(),
                        )
                    } else {
                        (
                            old,
                            ik,
                            &obuf as *const SiftScopeL2RootC,
                            old_pcur.as_mut_ptr(),
                        )
                    };
                    let ref_cb = Some((ref_fn, ptr::from_mut(&mut sr).cast::<c_void>()));
                    let pcw_opt = track_pcontrib.then_some((pcw.as_mut_ptr(), out_ord, pcur));
                    // SAFETY: copies key and optional part contributions.
                    status = unsafe {
                        copy_key_and_pcontrib(st_ptr, (src_m, src_o, src_r), ref_cb, pcw_opt, err)
                    };
                    out_ord += 1;
                    ik += 1;
                }
            } else {
                // SAFETY: `ip < snap.nplans`.
                let pl = unsafe { &*snap.plans.add(ip as usize) };
                let mut fbuf = SiftScopeL2RootC::default();
                // SAFETY: advances `fresh_ik` to `pl.key`.
                let has_f = unsafe {
                    seek_fresh_key_st(fresh, &mut fresh_ik, pl.key, &mut fbuf, &mut status, err)
                };
                let same = has_o && obuf.scope_key == pl.key;
                let o_ord = ik;
                let src_old = if pl.from_overlay {
                    oldr.delta_overlay.cast::<SiftScopeMetaC>()
                } else {
                    old
                };
                let src_root: *const SiftScopeL2RootC =
                    if pl.from_overlay { pl.old } else { &obuf };
                let src_ord = if pl.from_overlay { pl.old_ord } else { o_ord };
                let src_pcur = if pl.from_overlay {
                    ov_pcur.as_mut_ptr()
                } else {
                    old_pcur.as_mut_ptr()
                };
                let mut kp = *pl;
                if same {
                    ik += 1;
                }
                ip += 1;
                if status.is_ok() {
                    // SAFETY: loads kept tables for `kp`.
                    status = unsafe { sift_rs_f2a_refresh_kept_load(job, &mut kp, err) };
                }
                if status.is_ok() {
                    if same && !has_f && pl.ndrop == 0 && kp.kept_cube.is_null() {
                        // SAFETY: copies unchanged key directly.
                        status = unsafe {
                            sift_rs_f2a_join_rec_copy_stream(
                                st_ptr,
                                src_old,
                                src_ord,
                                src_root,
                                ref_fn,
                                ptr::from_mut(&mut sr).cast::<c_void>(),
                                err,
                            )
                        };
                        if status.is_ok() && track_pcontrib {
                            // SAFETY: copies part contrib.
                            status = unsafe {
                                sift_rs_f2a_pcw_copy_key_filtered(
                                    pcw.as_mut_ptr(),
                                    out_ord,
                                    src_old,
                                    src_root,
                                    src_ord,
                                    ptr::null(),
                                    0,
                                    src_pcur,
                                    true,
                                    err,
                                )
                            };
                        }
                        out_ord += 1;
                    } else {
                        let mut emitted = false;
                        // SAFETY: joins key across old + fresh.
                        status = unsafe {
                            sift_rs_f2a_refresh_join_key_stream(
                                st_ptr,
                                job,
                                fresh,
                                &kp,
                                if same { o_ord } else { u32::MAX },
                                if has_f { &fbuf } else { ptr::null() },
                                wide,
                                ref_fn,
                                ptr::from_mut(&mut sr).cast::<c_void>(),
                                &mut emitted,
                                err,
                            )
                        };
                        if status.is_ok() && emitted {
                            if track_pcontrib {
                                if same {
                                    // SAFETY: copies filtered old part contrib.
                                    status = unsafe {
                                        sift_rs_f2a_pcw_copy_key_filtered(
                                            pcw.as_mut_ptr(),
                                            out_ord,
                                            src_old,
                                            src_root,
                                            src_ord,
                                            pl.rebuilt_parts,
                                            pl.nrebuilt_parts,
                                            src_pcur,
                                            !has_f && pl.npatched_pcontrib == 0,
                                            err,
                                        )
                                    };
                                    if status.is_ok() {
                                        for pc in unsafe {
                                            sift_pg_base::guard::opt_slice(
                                                pl.patched_pcontrib,
                                                pl.npatched_pcontrib as usize,
                                            )
                                        } {
                                            // SAFETY: adds patched part contrib bytes.
                                            status = unsafe {
                                                sift_rs_f2a_pcw_add_bytes(
                                                    pcw.as_mut_ptr(),
                                                    out_ord,
                                                    pc.part_id,
                                                    pc.bytes,
                                                    pc.len,
                                                    err,
                                                )
                                            };
                                            if !status.is_ok() {
                                                break;
                                            }
                                        }
                                    }
                                }
                                if status.is_ok() && has_f {
                                    let mut ford = 0u32;
                                    // SAFETY: gets fresh root ordinal.
                                    status = unsafe {
                                        sift_rs_f2a_scope_root_ordinal(fresh, &fbuf, &mut ford, err)
                                    };
                                    if status.is_ok() {
                                        // SAFETY: copies fresh part contrib.
                                        status = unsafe {
                                            sift_rs_f2a_pcw_copy_key_filtered(
                                                pcw.as_mut_ptr(),
                                                out_ord,
                                                fresh,
                                                &fbuf,
                                                ford,
                                                ptr::null(),
                                                0,
                                                fresh_pcur.as_mut_ptr(),
                                                !same,
                                                err,
                                            )
                                        };
                                    }
                                }
                            }
                            out_ord += 1;
                        }
                    }
                }
            }
        }
        // SAFETY: restores context, resets `key_cx`, periodically trims `old`.
        unsafe {
            sift_f2a_mcxt_switch(prev_cx);
            sift_f2a_mcxt_reset(key_cx);
        }
        trim_step = trim_step.wrapping_add(1);
        if status.is_ok() && (trim_step & 255) == 0 {
            // SAFETY: trims `old` subchunk cache.
            status = unsafe { sift_rs_f2a_scope_meta_trim(old, err) };
        }
    }

    for ci in 0..10 {
        if fresh_curs[ci].wrapped {
            // SAFETY: restores unwrapped section descriptor.
            unsafe { *fresh_secs[ci] = fresh_curs[ci].base };
        }
    }
    // SAFETY: deletes `key_cx`.
    unsafe { sift_f2a_mcxt_delete(key_cx) };

    if status.is_ok() && track_pcontrib {
        // SAFETY: finishes part contributions.
        status = unsafe {
            sift_rs_f2a_pcw_finish(
                pcw.as_mut_ptr(),
                sinfo.shape,
                sinfo.time_leaf >= 0,
                (oldr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
                true,
                &mut em.part_contrib,
                err,
            )
        };
    }

    // Entity-month refresh + member postings merge + finish stream
    let mut em_pool = MaybeUninit::<SiftScopePoolC>::zeroed();
    let mut have_em_pool = false;
    if status.is_ok() && (oldr.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 {
        let added_grans = u64::from(snap.all_hi - snap.all_lo);
        let old_dm = (oldr.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0;
        let fresh_dm = (fresh.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0;
        let fresh_has_em = (fresh.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0;
        let mut has_unowned = false;
        // SAFETY: checks for unowned entries in old entity_month.
        status = unsafe { sift_rs_f2a_em_has_unowned(&oldr.entity_month, &mut has_unowned, err) };
        if status.is_ok() {
            if has_unowned {
                if added_grans == 0 || fresh_has_em {
                    // SAFETY: repairs entity-month section across all live parts.
                    status = unsafe {
                        sift_rs_f2a_refresh_part_local_em(
                            job,
                            fresh,
                            src,
                            added_grans,
                            pool_inline,
                            em_pool.as_mut_ptr(),
                            true,
                            &mut have_em_pool,
                            err,
                        )
                    };
                }
                if status.is_ok() {
                    em_finish_pool(
                        em,
                        em_pool.as_ptr(),
                        have_em_pool,
                        old_dm && (added_grans == 0 || fresh_dm),
                    );
                }
            } else if snap.nretired_gens == 0 && added_grans == 0 {
                em.entity_month = oldr.entity_month;
            } else if snap.nretired_gens == 0 && fresh_has_em {
                if fresh.entity_month.len > 0 && oldr.entity_month.len > 0 {
                    let em_secs = [oldr.entity_month, fresh.entity_month];
                    // SAFETY: initializes `em_pool`.
                    status = unsafe {
                        sift_rs_f2a_scpool_init(em_pool.as_mut_ptr(), cur_cx, pool_inline, err)
                    };
                    if status.is_ok() {
                        // SAFETY: initialized above.
                        let emp = unsafe { em_pool.assume_init_mut() };
                        emp.borrow_source = if !sinfo.output.is_null() {
                            // SAFETY: `sinfo.output` is non-null.
                            unsafe { (*sinfo.output).borrow_source }
                        } else {
                            ptr::null()
                        };
                        have_em_pool = true;
                        let mut em_wr = crate::f2::cube::pool_writer(emp, true);
                        // SAFETY: merges old and fresh entity_month sections.
                        status = unsafe {
                            sift_rs_f2a_em_merge_sections(
                                em_secs.as_ptr(),
                                2,
                                ptr::from_mut(&mut em_wr).cast::<c_void>(),
                                err,
                            )
                        };
                        if status.is_ok() {
                            // SAFETY: captures merged section view.
                            em.entity_month = unsafe { sift_scpool_section(emp) };
                            if !(old_dm && fresh_dm) {
                                em.hdr.flags &= !SIFT_SMETA_EM_DAY_MASKS;
                            }
                        }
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
                // SAFETY: runs partial entity-month refresh.
                status = unsafe {
                    sift_rs_f2a_refresh_partial_em(
                        job,
                        fresh,
                        src,
                        live_granules - added_grans,
                        added_grans,
                        pool_inline,
                        em_pool.as_mut_ptr(),
                        &mut have_em_pool,
                        err,
                    )
                };
                if status.is_ok() {
                    em_finish_pool(
                        em,
                        em_pool.as_ptr(),
                        have_em_pool,
                        old_dm && (added_grans == 0 || fresh_dm),
                    );
                }
            } else {
                em.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
            }
        }
    }

    let mut mp_pool = MaybeUninit::<SiftScopePoolC>::zeroed();
    let mut mp_inited = false;
    if status.is_ok() {
        // SAFETY: initializes member postings pool.
        status = unsafe { sift_rs_f2a_scpool_init(mp_pool.as_mut_ptr(), cur_cx, pool_inline, err) };
        if status.is_ok() {
            mp_inited = true;
            // SAFETY: merges member postings into `mp_pool`.
            status = unsafe {
                merge_mpost_checked(
                    old,
                    fresh,
                    job,
                    mp_pool.as_mut_ptr().cast::<c_void>(),
                    &mut em.member_postings,
                    err,
                )
            };
        }
    }
    if status.is_ok() {
        // SAFETY: finishes streaming emit.
        status = unsafe { sift_rs_f2a_emit_stream_finish(st_ptr, em, err) };
    }

    // SAFETY: closes all open pools and cleans up `fresh`, `scratch_pool`, `base_order`.
    let mut eb_c = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        if mp_inited {
            sift_scpool_close(mp_pool.as_mut_ptr());
        }
        if track_pcontrib {
            let _ = sift_rs_f2a_pcw_close(pcw.as_mut_ptr(), &mut eb_c);
        }
        if have_em_pool {
            sift_scpool_close(em_pool.as_mut_ptr());
        }
        let _ = sift_rs_f2a_scope_meta_close(fresh, &mut eb_c);
        if own_scratch {
            sift_scpool_close(scratch_pool);
        }
        sift_f2a_rjob_set_base_order(job.cast(), ptr::null_mut());
        pfree(base_order.cast::<c_void>());
    }
    status
}
