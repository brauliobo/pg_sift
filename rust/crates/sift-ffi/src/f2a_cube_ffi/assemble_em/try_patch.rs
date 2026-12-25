use super::*;

#[allow(clippy::too_many_arguments)]
unsafe fn concat_sec_vals(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    tag: u16,
    old_s: &SiftScopeSectionC,
    old_len: u64,
    pat_s: &SiftScopeSectionC,
    pat_len: u64,
    err: *mut SiftErrBuf,
) -> Result<(u64, u64, u64), SiftStatus> {
    let (mut s0, mut delta, mut pool) = (0u64, 0u64, 0u64);
    // SAFETY: begins section `tag` and concatenates old and patched pools.
    let st = unsafe {
        begin_concat_sec(
            out, dir, nsec, tag, old_s, old_len, pat_s, pat_len, &mut s0, &mut delta, &mut pool,
            err,
        )
    };
    if st.is_ok() {
        Ok((s0, delta, pool))
    } else {
        Err(st)
    }
}

unsafe fn stream_sec_recs(
    out: *mut SiftScopeWriteC,
    sec: *const SiftScopeSectionC,
    roff: u64,
    first: u32,
    count: u32,
    rec_sz: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if count == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: streams `count` fixed-size records from `sec`.
    unsafe {
        sift_rs_f2a_scope_stream_range(
            out,
            sec,
            roff + u64::from(first) * rec_sz,
            u64::from(count) * rec_sz,
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn end_sec_footer(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    s: u64,
    cnt: u32,
    flags: u32,
    pool_len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: writes section footer.
    let st = unsafe { crate::f2a_cube_ffi::write_sec_footer_st(out, cnt, flags, pool_len, err) };
    if st.is_ok() {
        // SAFETY: ends section.
        unsafe { sift_emit_end_section(out, dir, nsec, s) };
    }
    st
}

/// FFI entrypoint for `sift_refresh_try_patch`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_refresh_try_patch(
    job: *mut c_void,
    old: *const SiftScopeMetaC,
    fresh: *const SiftScopeMetaC,
    em: *mut SiftEmitC,
    renumber: bool,
    track_pcontrib: bool,
    wide: bool,
    pool_inline: u64,
    patched_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes `*patched_out` and reads snapshots.
    unsafe { *patched_out = false };
    let mut snap = MaybeUninit::<SiftRefreshJobSnapC>::zeroed();
    let mut sinfo = MaybeUninit::<SiftRefreshSpecInfoC>::zeroed();
    // SAFETY: reads job snapshot and spec info.
    let (snap, sinfo) = unsafe {
        sift_f2a_rjob_get(job, snap.as_mut_ptr());
        sift_f2a_rjob_spec_info(job, sinfo.as_mut_ptr());
        (snap.assume_init(), sinfo.assume_init())
    };
    let out = sinfo.output;
    // SAFETY: borrows `old`, `fresh`, `em`.
    let (oldr, freshr, emr) = unsafe { (&*old, &*fresh, &mut *em) };
    if out.is_null()
        // SAFETY: `out` is non-null.
        || unsafe { (*out).borrow.is_null() || (*out).borrow_source.is_null() }
        || sinfo.legacy_f2
        || renumber
        || snap.nretired_gens != 0
        || snap.nchanged != 0
        || track_pcontrib
        || oldr.hdr.nkeys == 0
        || snap.nplans == 0
        || snap.nplans * 16 >= oldr.hdr.nkeys
        || oldr.part_contrib.len != 0
        || oldr.excl.len != 0
        || freshr.excl.len != 0
        || oldr.entity_month.len != 0
        || freshr.entity_month.len != 0
        || (oldr.hdr.flags & (SIFT_SMETA_L1_OFF64 | SIFT_SMETA_OFF64)) != 0
    {
        return SiftStatus::Ok;
    }
    for ip in 0..snap.nplans {
        // SAFETY: `ip < snap.nplans`.
        let pl = unsafe { &*snap.plans.add(ip as usize) };
        if pl.old.is_null() || pl.old_ord >= oldr.hdr.nkeys {
            return SiftStatus::Ok;
        }
        if ip > 0 {
            // SAFETY: `ip - 1 < snap.nplans`.
            let prev = unsafe { &*snap.plans.add((ip - 1) as usize) };
            if pl.old_ord <= prev.old_ord {
                return SiftStatus::Ok;
            }
        }
    }

    // SAFETY: gets current context.
    let cur_cx = unsafe { sift_host_current_mcxt() };
    let use_opt = !emr.legacy_f2
        && !emr.no_opt_streams
        && (emr.ndims_meta > 0 || emr.nrollups_meta > 0 || (emr.hdr.flags & SIFT_SMETA_DSETS) != 0);
    let mut opt_wr = MaybeUninit::<SiftOptWritersC>::zeroed();
    if use_opt {
        // SAFETY: initializes opt writers.
        unsafe {
            sift_opt_writers_init(opt_wr.as_mut_ptr(), cur_cx, pool_inline, ptr::null_mut());
            (*opt_wr.as_mut_ptr()).v2 = emr.opt_stream_v2;
        }
        if oldr.dset_streams.len > 0 || oldr.lazy_groups.len > 0 {
            // SAFETY: seeds opt writers from `old`.
            crate::try_status!(unsafe {
                sift_rs_f2a_opt_writers_seed(opt_wr.as_mut_ptr(), old.cast::<c_void>(), err)
            });
        }
    }
    let mut pat_pool = MaybeUninit::<SiftScopePoolC>::zeroed();
    // SAFETY: initializes `pat_pool`.
    crate::try_status!(unsafe {
        sift_rs_f2a_scpool_init(pat_pool.as_mut_ptr(), cur_cx, pool_inline, err)
    });
    let mut pat_wr = crate::f2a_cube_ffi::pool_writer(pat_pool.as_mut_ptr(), false);
    let zero_sec = crate::f2a_cube_ffi::empty_section();
    let mut pat_em = *emr;
    pat_em.l0 = zero_sec;
    pat_em.l0_entries = ptr::null();
    pat_em.l0_entries_sec = zero_sec;
    pat_em.l0_nentries = 0;
    pat_em.pairs = ptr::null();
    pat_em.pair_ckpt_v2 = zero_sec;
    pat_em.route_merge = false;
    pat_em.member_postings = zero_sec;
    pat_em.entity_month = zero_sec;
    pat_em.no_opt_streams = true;

    let mut pst: *mut SiftEmitStreamState = ptr::null_mut();
    // SAFETY: opens patch emit stream.
    crate::try_status!(unsafe {
        sift_rs_f2a_emit_stream_begin(
            ptr::null_mut(),
            &mut pat_wr,
            &pat_em,
            pool_inline,
            cur_cx,
            &mut pst,
            err,
        )
    });
    if use_opt {
        // SAFETY: binds opt writers to `pst`.
        unsafe { sift_emit_stream_set_opt(pst, opt_wr.as_mut_ptr()) };
    }
    let mut key_cx: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: creates `key_cx`.
    crate::try_status!(unsafe {
        sift_f2a_allocset_create(cur_cx, c"scope patch key".as_ptr(), &mut key_cx, err)
    });
    let mut fresh_ik = 0u32;
    let mut status = SiftStatus::Ok;
    for ip in 0..snap.nplans {
        // SAFETY: `ip < snap.nplans`.
        let pl = unsafe { &*snap.plans.add(ip as usize) };
        let mut kp = *pl;
        // SAFETY: switches into `key_cx`.
        let prev_cx = unsafe { sift_f2a_mcxt_switch(key_cx) };
        let mut fbuf = SiftScopeL2RootC::default();
        // SAFETY: advances `fresh_ik` to `pl.key`.
        let has_f = match unsafe {
            crate::f2a_cube_ffi::assemble::seek_fresh_key(
                fresh,
                &mut fresh_ik,
                pl.key,
                &mut fbuf,
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => {
                status = st;
                false
            }
        };
        if status.is_ok() {
            // SAFETY: loads kept tables.
            status = unsafe { sift_rs_f2a_refresh_kept_load(job, &mut kp, err) };
        }
        if status.is_ok() {
            if !has_f && pl.ndrop == 0 && kp.kept_cube.is_null() {
                // SAFETY: copies unchanged key.
                status = unsafe {
                    sift_rs_f2a_join_rec_copy_stream(
                        pst,
                        old,
                        pl.old_ord,
                        pl.old,
                        ptr::null(),
                        ptr::null_mut(),
                        err,
                    )
                };
            } else {
                let mut _emitted = false;
                // SAFETY: joins key into `pst`.
                status = unsafe {
                    crate::f2a_cube_ffi::assemble::join_key_plain(
                        pst,
                        job,
                        fresh,
                        &kp,
                        pl.old_ord,
                        has_f.then_some(&fbuf),
                        wide,
                        &mut _emitted,
                        err,
                    )
                };
            }
        }
        // SAFETY: restores context and resets `key_cx`.
        unsafe {
            sift_f2a_mcxt_switch(prev_cx);
            sift_f2a_mcxt_reset(key_cx);
        }
        if !status.is_ok() {
            break;
        }
    }
    // SAFETY: deletes `key_cx`.
    unsafe { sift_f2a_mcxt_delete(key_cx) };
    if use_opt {
        // SAFETY: detaches opt writers before finishing `pst`.
        unsafe { sift_emit_stream_set_opt(pst, ptr::null_mut()) };
    }
    crate::try_status!(status);
    // SAFETY: finishes patch stream.
    crate::try_status!(unsafe { sift_rs_f2a_emit_stream_finish(pst, &mut pat_em, err) });

    // SAFETY: opens `patched` meta over `pat_pool`.
    let pat_sec = unsafe { sift_scpool_section(pat_pool.as_ptr()) };
    let mut patched = MaybeUninit::<SiftScopeMetaC>::zeroed();
    let mut open_ok = false;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe {
        sift_rs_f2a_scope_meta_open_range(patched.as_mut_ptr(), &pat_sec, 0, &mut open_ok, err)
    });
    // SAFETY: `patched` initialized by `open_range`.
    let patched = unsafe { patched.assume_init_mut() };

    let mut can_append = false;
    let mut old_nnodes = 0u32;
    let mut pat_nnodes = 0u32;
    let mut old_nl2 = 0u32;
    let mut pat_nl2 = 0u32;
    let mut old_l1_roff = 0u64;
    let mut old_l1_pool = 0u64;
    let mut pat_l1_roff = 0u64;
    let mut pat_l1_pool = 0u64;
    let mut old_l2_roff = 0u64;
    let mut old_l2_pool = 0u64;
    let mut pat_l2_roff = 0u64;
    let mut pat_l2_pool = 0u64;
    let mut old_l1_off64 = false;
    let mut pat_l1_off64 = false;
    let mut f1 = false;
    let mut f2 = false;
    let mut f3 = false;
    let mut f4 = false;
    if open_ok && patched.hdr.nkeys == snap.nplans {
        // SAFETY: checks topk append eligibility and section footers.
        crate::try_status!(unsafe {
            sift_rs_f2a_scope_topk_can_append(
                old.cast::<c_void>(),
                patched.topk.len,
                &mut can_append,
                err,
            )
        });
        if can_append {
            let l1sz = size_of::<SiftScopeL1NodeC>() as u32;
            let l2sz = size_of::<SiftScopeL2RootC>() as u32;
            type FooterTarget<'a> = (
                *const SiftScopeSectionC,
                u32,
                &'a mut u32,
                &'a mut u64,
                &'a mut u64,
                Option<&'a mut bool>,
                &'a mut bool,
            );
            let footers: [FooterTarget<'_>; 4] = [
                (
                    &oldr.l1,
                    l1sz,
                    &mut old_nnodes,
                    &mut old_l1_roff,
                    &mut old_l1_pool,
                    Some(&mut old_l1_off64),
                    &mut f1,
                ),
                (
                    &patched.l1,
                    l1sz,
                    &mut pat_nnodes,
                    &mut pat_l1_roff,
                    &mut pat_l1_pool,
                    Some(&mut pat_l1_off64),
                    &mut f2,
                ),
                (
                    &oldr.l2,
                    l2sz,
                    &mut old_nl2,
                    &mut old_l2_roff,
                    &mut old_l2_pool,
                    None,
                    &mut f3,
                ),
                (
                    &patched.l2,
                    l2sz,
                    &mut pat_nl2,
                    &mut pat_l2_roff,
                    &mut pat_l2_pool,
                    None,
                    &mut f4,
                ),
            ];
            for (sec, sz, nrec, roff, pool, hi, ok_f) in footers {
                // SAFETY: reads section footer.
                let _ = unsafe { read_sec_footer(sec, sz, nrec, roff, pool, hi, ok_f, err) };
            }
        }
    }
    if !open_ok
        || patched.hdr.nkeys != snap.nplans
        || !can_append
        || !f1
        || !f2
        || !f3
        || !f4
        || old_l1_off64
        || pat_l1_off64
        || old_l1_pool + pat_l1_pool + 64 > u64::from(u32::MAX)
        || old_l2_pool + pat_l2_pool + 64 > u64::from(u32::MAX)
    {
        // SAFETY: closes temporary opt writers, patched meta, and `pat_pool`.
        let mut eb_c = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            if use_opt {
                let _ = sift_rs_f2a_opt_writers_close(opt_wr.as_mut_ptr(), false, &mut eb_c);
            }
            let _ = sift_rs_f2a_scope_meta_close(patched, &mut eb_c);
            sift_scpool_close(pat_pool.as_mut_ptr());
        }
        return SiftStatus::Ok;
    }

    let mut dir = [SiftScopeSecEntryC::default(); SIFT_SCOPE_SECTIONS_CAP];
    let mut nsec = 0u32;
    let mut l0_off64 = false;

    // 1. L0
    // SAFETY: emits L0 section.
    crate::try_status!(unsafe {
        sift_rs_f2a_emit_l0_section(out, dir.as_mut_ptr(), &mut nsec, em, &mut l0_off64, err)
    });

    // 2. L1
    // SAFETY: begins L1 section and concatenates L1 pools.
    let l1_res = unsafe {
        concat_sec_vals(
            out,
            dir.as_mut_ptr(),
            &mut nsec,
            SEC_SCOPE_L1,
            &oldr.l1,
            old_l1_pool,
            &patched.l1,
            pat_l1_pool,
            err,
        )
    };
    let (mut s, l1_delta, pool_l1) = match l1_res {
        Ok(v) => v,
        Err(st) => return st,
    };
    let l1sz = size_of::<SiftScopeL1NodeC>() as u64;
    // SAFETY: streams old L1 descriptors.
    crate::try_status!(unsafe {
        stream_sec_recs(out, &oldr.l1, old_l1_roff, 0, old_nnodes, l1sz, err)
    });
    for j in 0..pat_nnodes {
        // SAFETY: reads patched L1 descriptor `j`.
        let mut d: SiftScopeL1NodeC = match unsafe {
            crate::f2a_cube_ffi::read_pod(
                ptr::from_ref(&patched.l1).cast::<c_void>(),
                pat_l1_roff + u64::from(j) * l1sz,
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut b = 0u64;
        // SAFETY: resolves patched L1 base.
        crate::try_status!(unsafe { sift_rs_f2a_scope_l1_base(patched, &d, &mut b, err) });
        let at = l1_delta + b;
        let old_base = if (d.flags & SIFT_L1_REL_OFF) != 0 {
            0
        } else {
            d.ref_off
        };
        d.node_id = old_nnodes + j;
        // SAFETY: `d.key_ordinal < snap.nplans`.
        d.key_ordinal = unsafe { (*snap.plans.add(d.key_ordinal as usize)).old_ord };
        // SAFETY: relocates offsets.
        unsafe { sift_emit_relocate_l1_node(&mut d, old_base, at) };
        // SAFETY: writes relocated descriptor.
        crate::try_status!(unsafe {
            crate::f2a_cube_ffi::write_pod_st(out.cast::<c_void>(), &d, err)
        });
    }
    // SAFETY: writes L1 footer and ends L1 section.
    crate::try_status!(unsafe {
        end_sec_footer(
            out,
            dir.as_mut_ptr(),
            &mut nsec,
            s,
            old_nnodes + pat_nnodes,
            0,
            pool_l1,
            err,
        )
    });

    // 3. TOPK
    let mut topk_flags = 0u16;
    let mut topk_delta = 0u64;
    // SAFETY: begins TOPK section and appends blocks.
    crate::try_status!(unsafe {
        sift_rs_f2a_emit_begin_section(
            out,
            dir.as_mut_ptr(),
            &mut nsec,
            SEC_SCOPE_TOPK,
            &mut s,
            err,
        )
    });
    // SAFETY: appends topk blocks.
    crate::try_status!(unsafe {
        sift_rs_f2a_scope_topk_append_blocks(
            old.cast::<c_void>(),
            &patched.topk,
            out.cast::<c_void>(),
            &mut topk_flags,
            &mut topk_delta,
            err,
        )
    });
    dir[nsec as usize].flags = topk_flags;
    // SAFETY: ends TOPK section.
    unsafe { sift_emit_end_section(out, dir.as_mut_ptr(), &mut nsec, s) };

    // 4. MONTHMAP
    // SAFETY: begins MONTHMAP section and concatenates monthmap pools.
    let mm_res = unsafe {
        concat_sec_vals(
            out,
            dir.as_mut_ptr(),
            &mut nsec,
            SEC_SCOPE_MONTHMAP,
            &oldr.monthmap,
            oldr.monthmap.len,
            &patched.monthmap,
            patched.monthmap.len,
            err,
        )
    };
    let (s_mm, mm_delta, _) = match mm_res {
        Ok(v) => v,
        Err(st) => return st,
    };
    s = s_mm;
    // SAFETY: ends MONTHMAP section.
    unsafe { sift_emit_end_section(out, dir.as_mut_ptr(), &mut nsec, s) };

    // 5. L2
    // SAFETY: begins L2 section and concatenates L2 pools.
    let l2_res = unsafe {
        concat_sec_vals(
            out,
            dir.as_mut_ptr(),
            &mut nsec,
            SEC_SCOPE_L2,
            &oldr.l2,
            old_l2_pool,
            &patched.l2,
            pat_l2_pool,
            err,
        )
    };
    let (s_l2, l2_delta, pool_l2) = match l2_res {
        Ok(v) => v,
        Err(st) => return st,
    };
    s = s_l2;
    let l2sz = size_of::<SiftScopeL2RootC>() as u64;
    let mut cur = 0u32;
    for ip in 0..snap.nplans {
        // SAFETY: `ip < snap.nplans`.
        let ord = unsafe { (*snap.plans.add(ip as usize)).old_ord };
        // SAFETY: streams untouched L2 roots before `ord`.
        crate::try_status!(unsafe {
            stream_sec_recs(
                out,
                &oldr.l2,
                old_l2_roff,
                cur,
                ord.saturating_sub(cur),
                l2sz,
                err,
            )
        });
        // SAFETY: reads patched L2 root `ip`.
        let mut r: SiftScopeL2RootC =
            match unsafe { crate::f2a_cube_ffi::read_pod_at(&patched.l2, pat_l2_roff, ip, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
        let at = l2_delta + scope_l2_base(&r);
        let old_base = if (r.flags & SIFT_L2_REL_OFF) != 0 {
            0
        } else {
            r.all_cube_off
        };
        let mdir_rel = r.month_dir_off.wrapping_sub(old_base);
        r.l1_first += old_nnodes;
        r.flags = (r.flags & !SIFT_L2_REL_OFF) | SIFT_L2_CELL_REL;
        r.all_cube_off = at as u32;
        if r.nmonths > 0 {
            r.month_dir_off = (at + u64::from(mdir_rel)) as u32;
        }
        r.reserved1[1] &= 0xFFFF_FFFF;
        if (r.flags & SIFT_L2_HAS_MONTHMAP) != 0 {
            let moff = scope_monthmap_offset(patched, &r) + mm_delta;
            r.monthmap_off = moff as u32;
            r.reserved1[1] = (r.reserved1[1] & !0xFFFF_FFFF) | (moff >> 32);
        }
        if (r.flags & SIFT_L2_HAS_TOPK) != 0 {
            let toff = scope_ring_offset(&r) + topk_delta;
            r.topk_off = toff as u32;
            r.reserved0 = (toff >> 32) as u32;
        }
        // SAFETY: writes patched root.
        crate::try_status!(unsafe {
            crate::f2a_cube_ffi::write_pod_st(out.cast::<c_void>(), &r, err)
        });
        cur = ord + 1;
    }
    // SAFETY: streams trailing untouched L2 roots.
    crate::try_status!(unsafe {
        stream_sec_recs(
            out,
            &oldr.l2,
            old_l2_roff,
            cur,
            old_nl2.saturating_sub(cur),
            l2sz,
            err,
        )
    });
    // SAFETY: writes L2 footer and ends L2 section.
    crate::try_status!(unsafe {
        end_sec_footer(
            out,
            dir.as_mut_ptr(),
            &mut nsec,
            s,
            old_nl2,
            0,
            pool_l2,
            err,
        )
    });

    // 6 & 7. L2_YEAR & DAYBLOCKS
    for (tag, old_s, pat_s, rsz, is_yr) in [
        (
            SEC_SCOPE_L2_YEAR,
            &oldr.l2_year as *const SiftScopeSectionC,
            &patched.l2_year as *const SiftScopeSectionC,
            size_of::<SiftScopeYearCellC>() as u32,
            true,
        ),
        (
            SEC_SCOPE_DAYBLOCKS,
            &oldr.dayblocks as *const SiftScopeSectionC,
            &patched.dayblocks as *const SiftScopeSectionC,
            size_of::<SiftScopeDayBlockEntryC>() as u32,
            false,
        ),
    ] {
        // SAFETY: `old_s` and `pat_s` are valid section pointers.
        if unsafe { (*old_s).len > 0 && (*pat_s).len > 0 } {
            // SAFETY: patches descriptor section.
            crate::try_status!(unsafe {
                patch_desc_section(
                    out,
                    dir.as_mut_ptr(),
                    &mut nsec,
                    tag,
                    old_s,
                    pat_s,
                    &snap,
                    rsz,
                    is_yr,
                    err,
                )
            });
        }
    }

    // 8..16 + Trailer
    let mut hdr = emr.hdr;
    hdr.flags = (if wide {
        hdr.flags | SIFT_SMETA_TOPK_WIDE
    } else {
        hdr.flags & !SIFT_SMETA_TOPK_WIDE
    }) | SIFT_SMETA_VAR_TOPK
        | SIFT_SMETA_TOPK_DELTA;
    hdr.flags = (hdr.flags & !(SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64 | SIFT_SMETA_L1_OFF64))
        | if l0_off64 {
            SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64
        } else {
            0
        };
    let nkeydir = (oldr.keydir.len / 8) as u32;
    let mut keydir = vec![0i64; (nkeydir as usize).max(1)];
    if nkeydir > 0 {
        // SAFETY: reads old keydir.
        crate::try_status!(unsafe {
            sift_f2a_bytes_read(
                ptr::from_ref(&oldr.keydir).cast::<c_void>(),
                0,
                u64::from(nkeydir) * 8,
                keydir.as_mut_ptr().cast::<c_void>(),
                err,
            )
        });
    }
    let mut mp_pool = MaybeUninit::<SiftScopePoolC>::zeroed();
    // SAFETY: initializes `mp_pool`.
    crate::try_status!(unsafe {
        sift_rs_f2a_scpool_init(mp_pool.as_mut_ptr(), cur_cx, pool_inline, err)
    });
    // SAFETY: merges member postings into `mp_pool`.
    let mut status = unsafe {
        crate::f2a_cube_ffi::assemble::merge_mpost_checked(
            old,
            fresh,
            job,
            mp_pool.as_mut_ptr().cast::<c_void>(),
            &mut emr.member_postings,
            err,
        )
    };
    if status.is_ok() {
        // SAFETY: emits tail sections and trailer.
        status = unsafe {
            sift_rs_f2a_emit_tail_sections(
                out,
                dir.as_mut_ptr(),
                &mut nsec,
                em,
                &mut hdr,
                old_nl2,
                old_nnodes + pat_nnodes,
                keydir.as_ptr(),
                nkeydir,
                if use_opt {
                    opt_wr.as_mut_ptr()
                } else {
                    ptr::null_mut()
                },
                err,
            )
        };
    }
    // SAFETY: cleans up pools and patched meta.
    let mut eb_c = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_scpool_close(mp_pool.as_mut_ptr());
        let _ = sift_rs_f2a_scope_meta_close(patched, &mut eb_c);
        sift_scpool_close(pat_pool.as_mut_ptr());
    }
    if status.is_ok() {
        // SAFETY: `patched_out` is valid.
        unsafe { *patched_out = true };
    }
    status
}
