use super::*;
use sift_pg_base::zero::FromZeros;
pub(super) struct RefreshTryDeltaJournalArgs<'a0, 'a1, 'a2, 'a3> {
    pub(super) job: *mut crate::cube::abi::RustRefreshJob,
    pub(super) snap: &'a0 SiftRefreshJobSnapC,
    pub(super) sinfo: &'a1 SiftRefreshSpecInfoC,
    pub(super) old: *const SiftScopeMetaC,
    pub(super) fresh: *const SiftScopeMetaC,
    pub(super) em: &'a2 SiftEmitC,
    pub(super) renumber: bool,
    pub(super) track_pcontrib: bool,
    pub(super) wide: bool,
    pub(super) pool_inline: u64,
    pub(super) used_out: &'a3 mut bool,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn refresh_try_delta_journal(
    RefreshTryDeltaJournalArgs {
        job,
        snap,
        sinfo,
        old,
        fresh,
        em,
        renumber,
        track_pcontrib,
        wide,
        pool_inline,
        used_out,
        err,
    }: RefreshTryDeltaJournalArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    *used_out = false;
    let (oldr, freshr) = unsafe { (&*old, &*fresh) };
    let ov = oldr.delta_overlay;
    let ov_nkeys = if !ov.is_null() {
        unsafe { (*ov).hdr.nkeys }
    } else {
        0
    };
    let max_keys = ((u64::from(oldr.hdr.nkeys) * 15) / 100) as u32;
    if !track_pcontrib
        || !sinfo.delta_journal_ok
        || sinfo.delta_out.is_null()
        || sinfo.legacy_f2
        || renumber
        || snap.nretired_gens != 0
        || snap.new_l0_slices != 0
        || freshr.hdr.nl0_slices != 0
        || oldr.hdr.nkeys < 32
        || snap.nplans == 0
        || ov_nkeys + snap.nplans > max_keys
        || oldr.excl.len != 0
        || freshr.excl.len != 0
        || (oldr.hdr.flags & (SIFT_SMETA_L1_OFF64 | SIFT_SMETA_OFF64)) != 0
    {
        return SiftStatus::Ok;
    }
    if oldr.delta_base_nbytes > 0
        && oldr.delta_journal_bytes * 100 >= u64::from(oldr.delta_base_nbytes) * 15
    {
        return SiftStatus::Ok;
    }
    for i in 0..snap.nplans {
        let pl = unsafe { &*snap.plans.add(i as usize) };
        if pl.old.is_null() || pl.from_overlay || pl.old_ord >= oldr.hdr.nkeys {
            return SiftStatus::Ok;
        }
        if i > 0 {
            let prev = unsafe { &*snap.plans.add((i - 1) as usize) };
            if pl.old_ord <= prev.old_ord {
                return SiftStatus::Ok;
            }
        }
        if !ov.is_null() {
            let mut tmp_r = SiftScopeL2RootC::default();
            let mut tmp_o = 0u32;
            let mut found_p = ptr::null();
            let st = unsafe {
                sift_rs_f2a_scope_l2_find_ord(
                    &*ov,
                    pl.key,
                    &mut tmp_r,
                    &mut tmp_o,
                    &mut found_p,
                    err,
                )
            };
            if !st.is_ok() || !found_p.is_null() {
                return st;
            }
        }
    }
    unsafe {
        (*sinfo.delta_out).len = 0;
        (*sinfo.delta_out).cursor = 0;
        if !(*sinfo.delta_out).data.is_null() {
            *(*sinfo.delta_out).data = 0;
        }
    }
    let zero_sec = crate::f2::cube::empty_section();
    let mut delta_em = *em;
    delta_em.l0 = zero_sec;
    delta_em.l0_entries = ptr::null();
    delta_em.l0_entries_sec = zero_sec;
    delta_em.l0_nentries = 0;
    delta_em.pairs = ptr::null();
    delta_em.pair_ckpt_v2 = zero_sec;
    delta_em.route = ptr::null();
    delta_em.route_len = 0;
    delta_em.route_merge = false;
    delta_em.route_nunion = 0;
    delta_em.member_postings = zero_sec;
    delta_em.entity_month = zero_sec;
    delta_em.part_contrib = zero_sec;
    delta_em.no_opt_streams = true;
    delta_em.opt_stream_v2 = false;
    delta_em.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
    if delta_em.part_owners.is_null() {
        delta_em.hdr.flags &= !(SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3);
    }
    let cur_cx = sift_host_current_mcxt();
    let mut delta_pcw: SiftPartContribWriterC = FromZeros::new_zeroed();
    crate::try_status!(unsafe {
        sift_rs_f2a_pcw_init_budget(
            &raw mut delta_pcw,
            cur_cx,
            pool_inline,
            ptr::null_mut(),
            err,
        )
    });
    let delta_pcw = &mut delta_pcw;
    let mut ov_pcur: SiftPcontribCursorC = FromZeros::new_zeroed();
    let mut old_pcur: SiftPcontribCursorC = FromZeros::new_zeroed();
    let mut fresh_pcur: SiftPcontribCursorC = FromZeros::new_zeroed();
    if !ov.is_null() {
        crate::try_status!(unsafe { sift_rs_f2a_pcontrib_cursor_init(&raw mut ov_pcur, ov, err) });
    }
    crate::try_status!(unsafe { sift_rs_f2a_pcontrib_cursor_init(&raw mut old_pcur, old, err) });
    crate::try_status!(unsafe {
        sift_rs_f2a_pcontrib_cursor_init(&raw mut fresh_pcur, fresh, err)
    });
    let mut dst = ptr::null_mut();
    crate::try_status!(unsafe {
        sift_rs_f2a_emit_stream_begin(
            sinfo.delta_out,
            ptr::null_mut(),
            &delta_em,
            pool_inline,
            cur_cx,
            &mut dst,
            err,
        )
    });
    let mut key_cx = ptr::null_mut();
    crate::try_status!(unsafe {
        sift_f2a_allocset_create(
            cur_cx,
            c"scope delta journal key".as_ptr(),
            &mut key_cx,
            err,
        )
    });
    let mut ovi = 0u32;
    let mut ip = 0u32;
    let mut fresh_ik = 0u32;
    let mut out_keys = 0u32;
    let mut status = SiftStatus::Ok;
    while status.is_ok() && (ovi < ov_nkeys || ip < snap.nplans) {
        let mut ovbuf = SiftScopeL2RootC::default();
        let (_, step) = match unsafe {
            {
                let __a = PeekMergeStepArgs::new(key_cx, err);
                peek_merge_step(ov, ovi, ov_nkeys, &mut ovbuf, ip, snap, __a)
            }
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
                let pcw_opt = Some((ptr::from_mut(delta_pcw), out_keys, &raw mut ov_pcur));
                status =
                    unsafe { copy_key_and_pcontrib(dst, (ov, ovi, &ovbuf), None, pcw_opt, err) };
                out_keys += 1;
                ovi += 1;
            } else {
                let pl = unsafe { &*snap.plans.add(ip as usize) };
                let mut fbuf = SiftScopeL2RootC::default();
                let has_f = unsafe {
                    seek_fresh_key_st(fresh, &mut fresh_ik, pl.key, &mut fbuf, &mut status, err)
                };
                ip += 1;
                let mut kp = *pl;
                if status.is_ok() {
                    status = unsafe { sift_rs_f2a_refresh_kept_load(job, &mut kp, err) };
                }
                let mut emitted = false;
                if status.is_ok() {
                    status = unsafe {
                        join_key_plain(JoinKeyPlainArgs {
                            dst,
                            job: &*job,
                            fresh,
                            kp: &kp,
                            old_ord: pl.old_ord,
                            fbuf: has_f.then_some(&fbuf),
                            wide,
                            allow_part_local: track_pcontrib,
                            emitted: &mut emitted,
                            err,
                        })
                    };
                }
                if status.is_ok() && emitted {
                    status = unsafe {
                        sift_rs_f2a_pcw_copy_key_filtered(SiftRsF2aPcwCopyKeyFilteredArgs {
                            w: delta_pcw,
                            dst_ord: out_keys,
                            src: old,
                            src_root: pl.old,
                            src_ord: pl.old_ord,
                            skip_parts: pl.rebuilt_parts,
                            nskip: pl.nrebuilt_parts,
                            cur: &raw mut old_pcur,
                            skip_single_part: !has_f && pl.npatched_pcontrib == 0,
                            err,
                        })
                    };
                    if status.is_ok() {
                        for pc in unsafe {
                            sift_pg_base::guard::opt_slice(
                                pl.patched_pcontrib,
                                pl.npatched_pcontrib as usize,
                            )
                        } {
                            status = unsafe {
                                sift_rs_f2a_pcw_add_bytes(
                                    delta_pcw, out_keys, pc.part_id, pc.bytes, pc.len, err,
                                )
                            };
                            if !status.is_ok() {
                                break;
                            }
                        }
                    }
                    if status.is_ok() && has_f {
                        let mut ford = 0u32;
                        status = unsafe {
                            sift_rs_f2a_scope_root_ordinal(&*fresh, &fbuf, &mut ford, err)
                        };
                        if status.is_ok() {
                            status = unsafe {
                                sift_rs_f2a_pcw_copy_key_filtered(SiftRsF2aPcwCopyKeyFilteredArgs {
                                    w: delta_pcw,
                                    dst_ord: out_keys,
                                    src: fresh,
                                    src_root: &fbuf,
                                    src_ord: ford,
                                    skip_parts: ptr::null(),
                                    nskip: 0,
                                    cur: &raw mut fresh_pcur,
                                    skip_single_part: false,
                                    err,
                                })
                            };
                        }
                    }
                    out_keys += 1;
                }
            }
        }
        unsafe {
            sift_f2a_mcxt_switch(prev_cx);
            sift_f2a_mcxt_reset(key_cx);
        }
    }
    unsafe { sift_f2a_mcxt_delete(key_cx) };
    if status.is_ok() {
        status = unsafe {
            sift_rs_f2a_pcw_finish(
                delta_pcw,
                sinfo.shape,
                sinfo.time_leaf >= 0,
                (oldr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
                true,
                &mut delta_em.part_contrib,
                err,
            )
        };
    }
    if status.is_ok() {
        status = unsafe { sift_rs_f2a_emit_stream_finish(dst, &mut delta_em, err) };
    }
    let mut eb_c = SiftErrBuf::default();
    let _ = unsafe { sift_rs_f2a_pcw_close(delta_pcw, &mut eb_c) };
    crate::try_status!(status);
    let dlen = unsafe { (*sinfo.delta_out).len };
    if out_keys == 0 || dlen == 0 {
        unsafe {
            (*sinfo.delta_out).len = 0;
            (*sinfo.delta_out).cursor = 0;
            if !(*sinfo.delta_out).data.is_null() {
                *(*sinfo.delta_out).data = 0;
            }
        }
        return SiftStatus::Ok;
    }
    *used_out = true;
    SiftStatus::Ok
}
