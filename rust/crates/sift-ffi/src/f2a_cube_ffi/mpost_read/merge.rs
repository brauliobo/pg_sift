use super::lookup::{decode_part_to_acc, mw_copy_part_verbatim};
use super::*;

/// FFI entrypoint for `sift_mpost_merge_sources`.
///
/// # Safety
/// `job`, `out_pool`, `out_sec`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_mpost_merge_sources(
    job: *const c_void,
    out_pool: *mut c_void,
    out_sec: *mut SiftScopeSectionC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and initializes outputs.
    unsafe {
        sift_f2a_phase_visit_mpost_read(6);
        ptr::write_bytes(out_sec, 0, 1);
        *ok_out = true;
    }
    let mut nsrc = 0u32;
    let mut srcs: *const *const c_void = ptr::null();
    let mut metas: *const *const SiftScopeMetaC = ptr::null();
    let mut part_source: *const c_void = ptr::null();
    let mut has_part_source = false;
    let mut parts: *const SiftScopePartMapEntryC = ptr::null();
    let mut part_ids: *const u64 = ptr::null();
    let mut nparts = 0u32;
    // SAFETY: reads merge job mpost metadata.
    crate::try_status!(unsafe {
        sift_f2a_merge_job_mpost_info(
            job,
            &mut nsrc,
            &mut srcs,
            &mut metas,
            &mut part_source,
            &mut has_part_source,
            &mut parts,
            &mut part_ids,
            &mut nparts,
            err,
        )
    });
    let free_job_tmp = |srcs: *const *const c_void, metas: *const *const SiftScopeMetaC| {
        // SAFETY: frees temporary pointer arrays.
        unsafe {
            pfree(srcs.cast_mut().cast::<c_void>());
            pfree(metas.cast_mut().cast::<c_void>());
        }
    };
    if nparts == 0 && !has_part_source {
        free_job_tmp(srcs, metas);
        return SiftStatus::Ok;
    }
    let mut any = false;
    for s in 0..(nsrc as usize) {
        // SAFETY: `s < nsrc`.
        if unsafe { (*(*metas.add(s))).member_postings.len } > 0 {
            any = true;
            break;
        }
    }
    if !any {
        free_job_tmp(srcs, metas);
        return SiftStatus::Ok;
    }

    let mut acc = MaybeUninit::<SiftMpostAccC>::zeroed();
    let mut budget = SiftScopePoolBudgetC {
        used: 0,
        peak: 0,
        limit: SIFT_SCOPE_POOL_INLINE,
        live_cx: ptr::null_mut(),
    };
    // SAFETY: gets current context and initializes `acc`.
    let mcxt = unsafe { sift_host_current_mcxt() };
    // SAFETY: initializes accumulator.
    let st = unsafe { sift_rs_f2a_mpost_init(acc.as_mut_ptr(), mcxt, &mut budget, err) };
    if !st.is_ok() {
        free_job_tmp(srcs, metas);
        return st;
    }
    // SAFETY: `acc` is initialized.
    let acc = unsafe { acc.assume_init_mut() };

    let psz = size_of::<SiftMemberPostPartC>() as u64;
    let mut ok = true;
    let mut status = SiftStatus::Ok;

    for s in 0..(nsrc as usize) {
        if !ok || !status.is_ok() {
            break;
        }
        // SAFETY: `s < nsrc`.
        let (msrc, m) = unsafe { (*srcs.add(s), *metas.add(s)) };
        // SAFETY: `m` is valid.
        let mr = unsafe { &*m };
        if mr.member_postings.len == 0 {
            continue;
        }
        let mut chk_ok = false;
        // SAFETY: validates postings section.
        status = unsafe { sift_rs_f2a_mpost_check(&mr.member_postings, &mut chk_ok, err) };
        if !status.is_ok() {
            break;
        }
        let mut sh = SiftMemberPostHdrC::default();
        if !chk_ok {
            ok = false;
            break;
        }
        // SAFETY: reads header.
        match unsafe { mpost_read_hdr(&mr.member_postings, &mut sh, None, err) } {
            Ok(true) => {}
            Ok(false) => {
                ok = false;
                break;
            }
            Err(st) => {
                status = st;
                break;
            }
        }
        let mut mp = vec![SiftScopePartMapEntryC::default(); mr.hdr.nparts as usize];
        let mut src_pids = vec![0u64; mr.hdr.nparts as usize];
        // SAFETY: copies part map and owners.
        status = unsafe {
            sift_f2a_v3_copy_parts(
                m,
                mp.as_mut_ptr(),
                src_pids.as_mut_ptr(),
                ptr::null_mut(),
                err,
            )
        };
        if !status.is_ok() {
            break;
        }
        for pi in 0..sh.nparts {
            if !ok || !status.is_ok() {
                break;
            }
            let mut sp = SiftMemberPostPartC::default();
            // SAFETY: reads part descriptor.
            status = unsafe {
                sift_f2a_bytes_read(
                    ptr::from_ref(&mr.member_postings).cast::<c_void>(),
                    sh.parts_off + u64::from(pi) * psz,
                    psz,
                    ptr::from_mut(&mut sp).cast::<c_void>(),
                    err,
                )
            };
            if !status.is_ok() {
                break;
            }
            let mut spl = SiftMpostLayoutC {
                part_id: 0,
                gen_hash: 0,
                ngranules: 0,
                pad0: 0,
                spans: ptr::null_mut(),
                nspans: 0,
                pad1: 0,
            };
            // SAFETY: builds layout.
            unsafe {
                sift_mpost_build_layout(
                    sp.part_id,
                    mp.as_ptr(),
                    src_pids.as_ptr(),
                    mr.hdr.nparts,
                    &mut spl,
                );
            }
            // SAFETY: decodes part into `acc`.
            match unsafe { decode_part_to_acc(&mr.member_postings, &sh, &sp, &spl, msrc, acc, err) }
            {
                Ok(v) => ok = v,
                Err(st) => status = st,
            }
            // SAFETY: frees layout spans.
            unsafe { pfree(spl.spans.cast::<c_void>()) };
        }
    }

    if status.is_ok() && ok {
        // SAFETY: finishes accumulated postings.
        status = unsafe {
            sift_rs_f2a_mpost_finish_source(
                acc,
                part_source,
                parts,
                part_ids,
                nparts,
                out_pool,
                out_sec,
                err,
            )
        };
    }
    let mut eb_close = SiftErrBuf::zeroed();
    // SAFETY: closes `acc`.
    let _ = unsafe { sift_rs_f2a_mpost_close(acc, &mut eb_close) };
    free_job_tmp(srcs, metas);
    crate::try_status!(status);
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

unsafe fn decode_meta_part(
    m: *const SiftScopeMetaC,
    pid: u64,
    h: &SiftMemberPostHdrC,
    p: &SiftMemberPostPartC,
    acc: *mut SiftMpostAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: records phase visit and borrows `m`.
    let mr = unsafe {
        sift_f2a_phase_visit_mpost_read(7);
        &*m
    };
    let mut parts = vec![SiftScopePartMapEntryC::default(); mr.hdr.nparts as usize];
    let mut pids = vec![0u64; mr.hdr.nparts as usize];
    // SAFETY: copies part map and owners.
    let st = unsafe {
        sift_f2a_v3_copy_parts(
            m,
            parts.as_mut_ptr(),
            pids.as_mut_ptr(),
            ptr::null_mut(),
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    let mut pl = SiftMpostLayoutC {
        part_id: 0,
        gen_hash: 0,
        ngranules: 0,
        pad0: 0,
        spans: ptr::null_mut(),
        nspans: 0,
        pad1: 0,
    };
    // SAFETY: builds layout.
    unsafe { sift_mpost_build_layout(pid, parts.as_ptr(), pids.as_ptr(), mr.hdr.nparts, &mut pl) };
    // SAFETY: decodes part into `acc`.
    let res = unsafe { decode_part_to_acc(&mr.member_postings, h, p, &pl, ptr::null(), acc, err) };
    // SAFETY: frees layout spans.
    unsafe { pfree(pl.spans.cast::<c_void>()) };
    res
}

/// FFI entrypoint for `sift_mpost_refresh_merge`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_mpost_refresh_merge(
    old: *const SiftScopeMetaC,
    fresh: *const SiftScopeMetaC,
    job: *const c_void,
    out_pool: *mut c_void,
    out_sec: *mut SiftScopeSectionC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit, zeroes `*out_sec`, borrows `old`/`fresh`.
    let (oldr, freshr) = unsafe {
        sift_f2a_phase_visit_mpost_read(8);
        ptr::write_bytes(out_sec, 0, 1);
        *ok_out = false;
        (&*old, &*fresh)
    };
    let has_old = oldr.member_postings.len > 0;
    let has_fresh = freshr.member_postings.len > 0;
    let mut oh = SiftMemberPostHdrC::default();
    let mut fh = SiftMemberPostHdrC::default();
    let check_and_read_hdr =
        |sec: &SiftScopeSectionC, hdr: &mut SiftMemberPostHdrC| -> Result<bool, SiftStatus> {
            let mut chk = false;
            // SAFETY: validates member postings section.
            let st = unsafe { sift_rs_f2a_mpost_check(sec, &mut chk, err) };
            if !st.is_ok() {
                return Err(st);
            }
            if !chk {
                return Ok(false);
            }
            // SAFETY: reads header.
            unsafe { mpost_read_hdr(sec, hdr, None, err) }
        };
    if has_old {
        match check_and_read_hdr(&oldr.member_postings, &mut oh) {
            Ok(true) => {}
            Ok(false) => return SiftStatus::Ok,
            Err(st) => return st,
        }
    }
    if has_fresh {
        match check_and_read_hdr(&freshr.member_postings, &mut fh) {
            Ok(true) => {}
            Ok(false) => return SiftStatus::Ok,
            Err(st) => return st,
        }
    }
    let mut parts: *const SiftScopePartMapEntryC = ptr::null();
    let mut part_ids: *const u64 = ptr::null();
    let mut nparts = 0u32;
    // SAFETY: reads refresh job parts.
    unsafe { sift_f2a_refresh_job_mpost_info(job, &mut parts, &mut part_ids, &mut nparts) };
    if (!has_old && !has_fresh) || nparts == 0 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    // SAFETY: collects sorted unique live partition ids.
    let live_pids = unsafe { collect_pids_vec(parts, part_ids, nparts) };
    if live_pids.is_empty() {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }

    let mut out_limit = 0u64;
    let mut out_shared: *mut SiftScopePoolBudgetC = ptr::null_mut();
    // SAFETY: reads `out_pool` metadata.
    unsafe { sift_f2a_scpool_meta(out_pool, &mut out_limit, &mut out_shared) };
    let mut w = MaybeUninit::<SiftMpostWriterC>::zeroed();
    // SAFETY: gets current memory context.
    let mcxt = unsafe { sift_host_current_mcxt() };
    // SAFETY: initializes `w`.
    crate::try_status!(unsafe {
        sift_rs_f2a_mpost_mw_init(w.as_mut_ptr(), mcxt, out_limit, out_shared, err)
    });
    // SAFETY: `w` is initialized.
    let w = unsafe { w.assume_init_mut() };

    let psz = size_of::<SiftMemberPostPartC>() as u64;
    let find_part = |sec: &SiftScopeSectionC,
                     h: &SiftMemberPostHdrC,
                     pid: u64,
                     out: &mut SiftMemberPostPartC|
     -> Result<bool, SiftStatus> {
        let (mut l, mut r) = (0u32, h.nparts);
        while l < r {
            let m = l + ((r - l) >> 1);
            // SAFETY: reads part descriptor.
            *out = unsafe {
                crate::f2a_cube_ffi::read_pod(
                    ptr::from_ref(sec).cast::<c_void>(),
                    h.parts_off + u64::from(m) * psz,
                    err,
                )?
            };
            match out.part_id.cmp(&pid) {
                core::cmp::Ordering::Less => l = m + 1,
                core::cmp::Ordering::Greater => r = m,
                core::cmp::Ordering::Equal => return Ok(true),
            }
        }
        Ok(false)
    };
    let mut ok = true;
    let mut status = SiftStatus::Ok;

    for &pid in &live_pids {
        if !ok || !status.is_ok() {
            break;
        }
        let mut op = SiftMemberPostPartC::default();
        let mut fp = SiftMemberPostPartC::default();
        let in_old = if has_old {
            match find_part(&oldr.member_postings, &oh, pid, &mut op) {
                Ok(v) => v,
                Err(st) => {
                    status = st;
                    break;
                }
            }
        } else {
            false
        };
        let in_fresh = if has_fresh {
            match find_part(&freshr.member_postings, &fh, pid, &mut fp) {
                Ok(v) => v,
                Err(st) => {
                    status = st;
                    break;
                }
            }
        } else {
            false
        };

        let mut new_pl = SiftMpostLayoutC {
            part_id: 0,
            gen_hash: 0,
            ngranules: 0,
            pad0: 0,
            spans: ptr::null_mut(),
            nspans: 0,
            pad1: 0,
        };
        // SAFETY: builds layout for `pid`.
        unsafe { sift_mpost_build_layout(pid, parts, part_ids, nparts, &mut new_pl) };
        let new_base = if new_pl.nspans > 0 {
            // SAFETY: `new_pl.nspans > 0`.
            unsafe { (*new_pl.spans).global_base }
        } else {
            0
        };

        let verbatim_src = if in_old
            && op.ngranules == new_pl.ngranules
            && op.part_gen_hash == new_pl.gen_hash
            && (oh.version == SIFT_MPOST_V2_VER) == w.use_v2
        {
            Some((&oldr.member_postings, &oh, &op))
        } else if !in_old
            && in_fresh
            && fp.ngranules == new_pl.ngranules
            && fp.part_gen_hash == new_pl.gen_hash
            && (fh.version == SIFT_MPOST_V2_VER) == w.use_v2
        {
            Some((&freshr.member_postings, &fh, &fp))
        } else {
            None
        };
        if let Some((sec, hdr, part)) = verbatim_src {
            // SAFETY: copies partition verbatim from matching source.
            status =
                unsafe { mw_copy_part_verbatim(w, sec, hdr, part, new_pl.gen_hash, new_base, err) };
        } else if in_old || in_fresh {
            let mut acc = MaybeUninit::<SiftMpostAccC>::zeroed();
            let mut budget = SiftScopePoolBudgetC {
                used: 0,
                peak: 0,
                limit: SIFT_SCOPE_POOL_INLINE,
                live_cx: ptr::null_mut(),
            };
            // SAFETY: initializes temporary accumulator.
            status = unsafe { sift_rs_f2a_mpost_init(acc.as_mut_ptr(), mcxt, &mut budget, err) };
            if status.is_ok() {
                // SAFETY: `acc` is initialized.
                let acc = unsafe { acc.assume_init_mut() };
                if in_old {
                    // SAFETY: decodes old partition into `acc`.
                    match unsafe { decode_meta_part(old, pid, &oh, &op, acc, err) } {
                        Ok(v) => ok = v,
                        Err(st) => status = st,
                    }
                }
                if status.is_ok() && ok && in_fresh {
                    // SAFETY: decodes fresh partition into `acc`.
                    match unsafe { decode_meta_part(fresh, pid, &fh, &fp, acc, err) } {
                        Ok(v) => ok = v,
                        Err(st) => status = st,
                    }
                }
                if status.is_ok() && ok {
                    let mut tmp_pool = [0u64; 184];
                    // SAFETY: initializes temporary pool.
                    status = unsafe {
                        sift_f2a_scpool_init(
                            tmp_pool.as_mut_ptr().cast::<c_void>(),
                            mcxt,
                            SIFT_SCOPE_POOL_INLINE,
                            err,
                        )
                    };
                    if status.is_ok() {
                        let mut tmp_sec = crate::f2a_cube_ffi::empty_section();
                        // SAFETY: finishes temporary postings section.
                        status = unsafe {
                            sift_rs_f2a_mpost_finish(
                                acc,
                                parts,
                                part_ids,
                                nparts,
                                tmp_pool.as_mut_ptr().cast::<c_void>(),
                                &mut tmp_sec,
                                err,
                            )
                        };
                        if status.is_ok() && tmp_sec.len > 0 {
                            let mut th = SiftMemberPostHdrC::default();
                            // SAFETY: reads temporary header.
                            match unsafe { mpost_read_hdr(&tmp_sec, &mut th, None, err) } {
                                Ok(true) => {
                                    for ti in 0..th.nparts {
                                        let mut tp = SiftMemberPostPartC::default();
                                        // SAFETY: reads temp part descriptor.
                                        status = unsafe {
                                            sift_f2a_bytes_read(
                                                ptr::from_ref(&tmp_sec).cast::<c_void>(),
                                                th.parts_off + u64::from(ti) * psz,
                                                psz,
                                                ptr::from_mut(&mut tp).cast::<c_void>(),
                                                err,
                                            )
                                        };
                                        if !status.is_ok() {
                                            break;
                                        }
                                        if tp.part_id == pid {
                                            // SAFETY: copies rebuilt partition into `w`.
                                            status = unsafe {
                                                mw_copy_part_verbatim(
                                                    w,
                                                    &tmp_sec,
                                                    &th,
                                                    &tp,
                                                    new_pl.gen_hash,
                                                    new_base,
                                                    err,
                                                )
                                            };
                                            break;
                                        }
                                    }
                                }
                                Ok(false) => {}
                                Err(st) => status = st,
                            }
                        }
                        let mut eb_tp = SiftErrBuf::zeroed();
                        // SAFETY: closes temporary pool.
                        let _ = unsafe {
                            sift_f2a_scpool_close(
                                tmp_pool.as_mut_ptr().cast::<c_void>(),
                                false,
                                &mut eb_tp,
                            )
                        };
                    }
                }
                let mut eb_ac = SiftErrBuf::zeroed();
                // SAFETY: closes temporary accumulator.
                let _ = unsafe { sift_rs_f2a_mpost_close(acc, &mut eb_ac) };
            }
        }
        // SAFETY: frees layout spans.
        unsafe { pfree(new_pl.spans.cast::<c_void>()) };
    }

    if status.is_ok() && ok && w.nparts > 0 {
        // SAFETY: serializes merged writer.
        status = unsafe { sift_rs_f2a_mpost_mw_serialize(w, out_pool, out_sec, err) };
    }
    let mut eb_close = SiftErrBuf::zeroed();
    // SAFETY: closes writer.
    let _ = unsafe { sift_rs_f2a_mpost_mw_close(w, &mut eb_close) };
    crate::try_status!(status);
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}
