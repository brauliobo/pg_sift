use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn refresh_try_delta_journal(
    job: *mut c_void,
    snap: &SiftRefreshJobSnapC,
    sinfo: &SiftRefreshSpecInfoC,
    old: *const SiftScopeMetaC,
    fresh: *const SiftScopeMetaC,
    em: &SiftEmitC,
    renumber: bool,
    track_pcontrib: bool,
    wide: bool,
    pool_inline: u64,
    used_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *used_out = false;
    // SAFETY: `old` and `fresh` are valid.
    let (oldr, freshr) = unsafe { (&*old, &*fresh) };
    let ov = oldr.delta_overlay.cast::<SiftScopeMetaC>();
    let ov_nkeys = if !ov.is_null() {
        // SAFETY: `ov` is non-null.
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
        // SAFETY: `i < snap.nplans`.
        let pl = unsafe { &*snap.plans.add(i as usize) };
        if pl.old.is_null() || pl.from_overlay || pl.old_ord >= oldr.hdr.nkeys {
            return SiftStatus::Ok;
        }
        if i > 0 {
            // SAFETY: `i - 1 < snap.nplans`.
            let prev = unsafe { &*snap.plans.add((i - 1) as usize) };
            if pl.old_ord <= prev.old_ord {
                return SiftStatus::Ok;
            }
        }
        if !ov.is_null() {
            let mut tmp_r = SiftScopeL2RootC::default();
            let mut tmp_o = 0u32;
            let mut found_p: *const SiftScopeL2RootC = ptr::null();
            // SAFETY: checks if key already exists in `ov`.
            let st = unsafe {
                sift_rs_f2a_scope_l2_find_ord(ov, pl.key, &mut tmp_r, &mut tmp_o, &mut found_p, err)
            };
            if !st.is_ok() || !found_p.is_null() {
                return st;
            }
        }
    }

    // SAFETY: resets `delta_out` StringInfo.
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

    // SAFETY: gets current context.
    let cur_cx = unsafe { sift_host_current_mcxt() };
    let mut delta_pcw = MaybeUninit::<SiftPartContribWriterC>::zeroed();
    // SAFETY: initializes `delta_pcw`.
    crate::try_status!(unsafe {
        sift_rs_f2a_pcw_init_budget(
            delta_pcw.as_mut_ptr(),
            cur_cx,
            pool_inline,
            ptr::null_mut(),
            err,
        )
    });
    // SAFETY: initialized above.
    let delta_pcw = unsafe { delta_pcw.assume_init_mut() };
    let mut ov_pcur = MaybeUninit::<SiftPcontribCursorC>::zeroed();
    let mut old_pcur = MaybeUninit::<SiftPcontribCursorC>::zeroed();
    let mut fresh_pcur = MaybeUninit::<SiftPcontribCursorC>::zeroed();
    if !ov.is_null() {
        // SAFETY: initializes overlay cursor.
        crate::try_status!(unsafe {
            sift_rs_f2a_pcontrib_cursor_init(ov_pcur.as_mut_ptr(), ov, err)
        });
    }
    // SAFETY: initializes old and fresh cursors.
    crate::try_status!(unsafe {
        sift_rs_f2a_pcontrib_cursor_init(old_pcur.as_mut_ptr(), old, err)
    });
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    crate::try_status!(unsafe {
        sift_rs_f2a_pcontrib_cursor_init(fresh_pcur.as_mut_ptr(), fresh, err)
    });

    let mut dst: *mut SiftEmitStreamState = ptr::null_mut();
    // SAFETY: opens delta emit stream.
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
    let mut key_cx: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: creates `key_cx`.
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
        // SAFETY: peeks overlay root `ovi`, switches to `key_cx`, and checks interrupts.
        let (_, step) = match unsafe {
            peek_merge_step(ov, ovi, ov_nkeys, &mut ovbuf, ip, snap, key_cx, err)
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
                let pcw_opt = Some((ptr::from_mut(delta_pcw), out_keys, ov_pcur.as_mut_ptr()));
                // SAFETY: copies overlay key and part contributions.
                status =
                    unsafe { copy_key_and_pcontrib(dst, (ov, ovi, &ovbuf), None, pcw_opt, err) };
                out_keys += 1;
                ovi += 1;
            } else {
                // SAFETY: `ip < snap.nplans`.
                let pl = unsafe { &*snap.plans.add(ip as usize) };
                let mut fbuf = SiftScopeL2RootC::default();
                // SAFETY: advances `fresh_ik` to `pl.key`.
                let has_f = unsafe {
                    seek_fresh_key_st(fresh, &mut fresh_ik, pl.key, &mut fbuf, &mut status, err)
                };
                ip += 1;
                let mut kp = *pl;
                if status.is_ok() {
                    // SAFETY: loads spooled kept tables.
                    status = unsafe { sift_rs_f2a_refresh_kept_load(job, &mut kp, err) };
                }
                let mut emitted = false;
                if status.is_ok() {
                    // SAFETY: joins key into `dst`.
                    status = unsafe {
                        join_key_plain(
                            dst,
                            job,
                            fresh,
                            &kp,
                            pl.old_ord,
                            has_f.then_some(&fbuf),
                            wide,
                            &mut emitted,
                            err,
                        )
                    };
                }
                if status.is_ok() && emitted {
                    // SAFETY: copies filtered old part contributions.
                    status = unsafe {
                        sift_rs_f2a_pcw_copy_key_filtered(
                            delta_pcw,
                            out_keys,
                            old,
                            pl.old,
                            pl.old_ord,
                            pl.rebuilt_parts,
                            pl.nrebuilt_parts,
                            old_pcur.as_mut_ptr(),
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
                        // SAFETY: gets ordinal of fresh root.
                        status =
                            unsafe { sift_rs_f2a_scope_root_ordinal(fresh, &fbuf, &mut ford, err) };
                        if status.is_ok() {
                            // SAFETY: copies fresh part contributions.
                            status = unsafe {
                                sift_rs_f2a_pcw_copy_key_filtered(
                                    delta_pcw,
                                    out_keys,
                                    fresh,
                                    &fbuf,
                                    ford,
                                    ptr::null(),
                                    0,
                                    fresh_pcur.as_mut_ptr(),
                                    false,
                                    err,
                                )
                            };
                        }
                    }
                    out_keys += 1;
                }
            }
        }
        // SAFETY: restores context and resets `key_cx`.
        unsafe {
            sift_f2a_mcxt_switch(prev_cx);
            sift_f2a_mcxt_reset(key_cx);
        }
    }
    // SAFETY: deletes `key_cx`.
    unsafe { sift_f2a_mcxt_delete(key_cx) };
    if status.is_ok() {
        // SAFETY: finishes delta part contributions.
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
        // SAFETY: finishes delta stream.
        status = unsafe { sift_rs_f2a_emit_stream_finish(dst, &mut delta_em, err) };
    }
    let mut eb_c = SiftErrBuf::zeroed();
    // SAFETY: closes `delta_pcw`.
    let _ = unsafe { sift_rs_f2a_pcw_close(delta_pcw, &mut eb_c) };
    crate::try_status!(status);
    // SAFETY: checks if non-empty delta journal was emitted.
    let dlen = unsafe { (*sinfo.delta_out).len };
    if out_keys == 0 || dlen == 0 {
        // SAFETY: resets empty `delta_out`.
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
