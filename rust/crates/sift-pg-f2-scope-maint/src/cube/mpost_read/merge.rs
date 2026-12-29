use super::lookup::{decode_part_to_acc, mw_copy_part_verbatim};
use super::*;
use sift_pg_base::zero::FromZeros;
pub unsafe fn sift_rs_f2a_mpost_merge_sources(
    job: *const c_void,
    out_pool: *mut crate::cube::abi::SiftScopePoolC,
    out_sec: *mut SiftScopeSectionC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        sift_f2a_phase_visit_mpost_read(6);
        ptr::write_bytes(out_sec, 0, 1);
        *ok_out = true;
        let mut nsrc = 0u32;
        let mut srcs: *const *const c_void = ptr::null();
        let mut metas: *const *const SiftScopeMetaC = ptr::null();
        let (mut part_source, mut has_part_source) = (ptr::null(), false);
        let (mut parts, mut part_ids, mut nparts) = (ptr::null(), ptr::null(), 0u32);
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_merge_job_mpost_info(
                job.cast(),
                &mut nsrc,
                &mut srcs,
                &mut metas,
                &mut part_source,
                &mut has_part_source,
                &mut parts,
                &mut part_ids,
                &mut nparts
            )
        ));
        let free_job_tmp = |srcs: *const *const c_void, metas: *const *const SiftScopeMetaC| {
            pfree(srcs.cast_mut());
            pfree(metas.cast_mut());
        };
        if nparts == 0 && !has_part_source {
            free_job_tmp(srcs, metas);
            return SiftStatus::Ok;
        }
        let mut any = false;
        for s in 0..(nsrc as usize) {
            if (*(*metas.add(s))).member_postings.len > 0 {
                any = true;
                break;
            }
        }
        if !any {
            free_job_tmp(srcs, metas);
            return SiftStatus::Ok;
        }
        let mut acc: SiftMpostAccC = FromZeros::new_zeroed();
        let mut budget = SiftScopePoolBudgetC {
            used: 0,
            peak: 0,
            limit: SIFT_SCOPE_POOL_INLINE,
            live_cx: ptr::null_mut(),
        };
        let mcxt = sift_host_current_mcxt();
        let st = crate::status_of(err, sift_rs_f2a_mpost_init(&raw mut acc, mcxt, &mut budget));
        if !st.is_ok() {
            free_job_tmp(srcs, metas);
            return st;
        }
        let acc = &mut acc;
        let psz = size_of::<SiftMemberPostPartC>() as u64;
        let mut ok = true;
        let mut status = SiftStatus::Ok;
        for s in 0..(nsrc as usize) {
            if !ok || !status.is_ok() {
                break;
            }
            let (msrc, m) = (*srcs.add(s), *metas.add(s));
            let mr = &*m;
            if mr.member_postings.len == 0 {
                continue;
            }
            let mut chk_ok = false;
            status = crate::status_of(
                err,
                sift_rs_f2a_mpost_check(&mr.member_postings, &mut chk_ok),
            );
            if !status.is_ok() {
                break;
            }
            let mut sh = SiftMemberPostHdrC::default();
            if !chk_ok {
                ok = false;
                break;
            }
            match mpost_read_hdr(&mr.member_postings, &mut sh, None, err) {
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
            status = crate::status_of(
                err,
                sift_f2a_v3_copy_parts(m, mp.as_mut_ptr(), src_pids.as_mut_ptr(), ptr::null_mut()),
            );
            if !status.is_ok() {
                break;
            }
            for pi in 0..sh.nparts {
                if !ok || !status.is_ok() {
                    break;
                }
                let mut sp = SiftMemberPostPartC::default();
                status = crate::status_of(
                    err,
                    sift_f2a_bytes_read(
                        ptr::from_ref(&mr.member_postings),
                        sh.parts_off + u64::from(pi) * psz,
                        psz,
                        (ptr::from_mut(&mut sp).cast::<c_void>()).cast(),
                    ),
                );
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
                sift_mpost_build_layout(
                    sp.part_id,
                    mp.as_ptr(),
                    src_pids.as_ptr(),
                    mr.hdr.nparts,
                    &mut spl,
                );
                match decode_part_to_acc(&mr.member_postings, &sh, &sp, &spl, msrc, acc, err) {
                    Ok(v) => ok = v,
                    Err(st) => status = st,
                }
                pfree(spl.spans);
            }
        }
        if status.is_ok() && ok {
            status = crate::status_of(
                err,
                sift_rs_f2a_mpost_finish_source(
                    acc,
                    part_source.cast(),
                    parts,
                    part_ids,
                    nparts,
                    out_pool,
                    out_sec,
                ),
            );
        }
        let mut eb_close = SiftErrBuf::default();
        let _ = crate::status_of(&mut eb_close, sift_rs_f2a_mpost_close(acc));
        free_job_tmp(srcs, metas);
        crate::try_status!(status);
        *ok_out = ok;
        SiftStatus::Ok
    })
}
unsafe fn decode_meta_part(
    m: *const SiftScopeMetaC,
    pid: u64,
    h: &SiftMemberPostHdrC,
    p: &SiftMemberPostPartC,
    acc: *mut SiftMpostAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mr = {
            sift_f2a_phase_visit_mpost_read(7);
            &*m
        };
        let mut parts = vec![SiftScopePartMapEntryC::default(); mr.hdr.nparts as usize];
        let mut pids = vec![0u64; mr.hdr.nparts as usize];
        crate::check_status(crate::status_of(
            err,
            sift_f2a_v3_copy_parts(m, parts.as_mut_ptr(), pids.as_mut_ptr(), ptr::null_mut()),
        ))?;
        let mut pl = SiftMpostLayoutC {
            part_id: 0,
            gen_hash: 0,
            ngranules: 0,
            pad0: 0,
            spans: ptr::null_mut(),
            nspans: 0,
            pad1: 0,
        };
        sift_mpost_build_layout(pid, parts.as_ptr(), pids.as_ptr(), mr.hdr.nparts, &mut pl);
        let res = decode_part_to_acc(&mr.member_postings, h, p, &pl, ptr::null(), acc, err);
        pfree(pl.spans);
        res
    }
}
pub unsafe fn sift_rs_f2a_mpost_refresh_merge(
    old: *const SiftScopeMetaC,
    fresh: *const SiftScopeMetaC,
    job: *const crate::cube::abi::RustRefreshJob,
    out_pool: *mut crate::cube::abi::SiftScopePoolC,
    out_sec: *mut SiftScopeSectionC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (oldr, freshr) = {
            sift_f2a_phase_visit_mpost_read(8);
            ptr::write_bytes(out_sec, 0, 1);
            *ok_out = false;
            (&*old, &*fresh)
        };
        let has_old = oldr.member_postings.len > 0;
        let has_fresh = freshr.member_postings.len > 0;
        let (mut oh, mut fh) = (SiftMemberPostHdrC::default(), SiftMemberPostHdrC::default());
        let check_and_read_hdr =
            |sec: &SiftScopeSectionC, hdr: &mut SiftMemberPostHdrC| -> Result<bool, SiftStatus> {
                let mut chk = false;
                crate::check_status(crate::status_of(
                    err,
                    sift_rs_f2a_mpost_check(sec, &mut chk),
                ))?;
                if !chk {
                    return Ok(false);
                }
                mpost_read_hdr(sec, hdr, None, err)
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
        let (mut parts, mut part_ids, mut nparts) = (ptr::null(), ptr::null(), 0u32);
        sift_f2a_refresh_job_mpost_info(&*job, &mut parts, &mut part_ids, &mut nparts);
        if (!has_old && !has_fresh) || nparts == 0 {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let live_pids = collect_pids_vec(parts, part_ids, nparts);
        if live_pids.is_empty() {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let psz = size_of::<SiftMemberPostPartC>() as u64;
        if has_old
            && !has_fresh
            && (oh.nparts as usize) == live_pids.len()
            && (oh.version == SIFT_MPOST_V2_VER)
                == crate::f2::cube::abi::sift_f2a_mpost_write_v2()
        {
            let mut exact = true;
            for (i, &pid) in live_pids.iter().enumerate() {
                let op: SiftMemberPostPartC = match crate::f2::cube::read_pod(
                    ptr::from_ref(&oldr.member_postings),
                    oh.parts_off + (i as u64) * psz,
                    err,
                ) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                if op.part_id != pid {
                    exact = false;
                    break;
                }
                let mut new_pl = SiftMpostLayoutC {
                    part_id: 0,
                    gen_hash: 0,
                    ngranules: 0,
                    pad0: 0,
                    spans: ptr::null_mut(),
                    nspans: 0,
                    pad1: 0,
                };
                sift_mpost_build_layout(pid, parts, part_ids, nparts, &mut new_pl);
                let new_base = if new_pl.nspans > 0 {
                    (*new_pl.spans).global_base
                } else {
                    0
                };
                pfree(new_pl.spans);
                if op.ngranules != new_pl.ngranules
                    || op.part_gen_hash != new_pl.gen_hash
                    || op.base_granule != new_base
                {
                    exact = false;
                    break;
                }
            }
            if exact {
                *out_sec = oldr.member_postings;
                *ok_out = true;
                return SiftStatus::Ok;
            }
        }
        let (mut out_limit, mut out_shared) = (0u64, ptr::null_mut());
        sift_f2a_scpool_meta(&*out_pool, &mut out_limit, &mut out_shared);
        let mut w: SiftMpostWriterC = FromZeros::new_zeroed();
        let mcxt = sift_host_current_mcxt();
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_mpost_mw_init(&raw mut w, mcxt, out_limit, out_shared)
        ));
        let w = &mut w;
        let find_part = |sec: &SiftScopeSectionC,
                         h: &SiftMemberPostHdrC,
                         pid: u64,
                         out: &mut SiftMemberPostPartC|
         -> Result<bool, SiftStatus> {
            let (mut l, mut r) = (0u32, h.nparts);
            while l < r {
                let m = l + ((r - l) >> 1);
                *out = crate::f2::cube::read_pod(
                    ptr::from_ref(sec),
                    h.parts_off + u64::from(m) * psz,
                    err,
                )?;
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
            sift_mpost_build_layout(pid, parts, part_ids, nparts, &mut new_pl);
            let new_base = if new_pl.nspans > 0 {
                (*new_pl.spans).global_base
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
                status = mw_copy_part_verbatim(w, sec, hdr, part, new_pl.gen_hash, new_base, err);
            } else if in_old || in_fresh {
                let mut acc: SiftMpostAccC = FromZeros::new_zeroed();
                let mut budget = SiftScopePoolBudgetC {
                    used: 0,
                    peak: 0,
                    limit: SIFT_SCOPE_POOL_INLINE,
                    live_cx: ptr::null_mut(),
                };
                status =
                    crate::status_of(err, sift_rs_f2a_mpost_init(&raw mut acc, mcxt, &mut budget));
                if status.is_ok() {
                    let acc = &mut acc;
                    if in_old {
                        match decode_meta_part(old, pid, &oh, &op, acc, err) {
                            Ok(v) => ok = v,
                            Err(st) => status = st,
                        }
                    }
                    if status.is_ok() && ok && in_fresh {
                        match decode_meta_part(fresh, pid, &fh, &fp, acc, err) {
                            Ok(v) => ok = v,
                            Err(st) => status = st,
                        }
                    }
                    if status.is_ok() && ok {
                        let mut tmp_pool = [0u64; 184];
                        status = crate::status_of(
                            err,
                            sift_f2a_scpool_init(
                                tmp_pool.as_mut_ptr().cast::<c_void>(),
                                mcxt,
                                SIFT_SCOPE_POOL_INLINE,
                            ),
                        );
                        if status.is_ok() {
                            let mut tmp_sec = crate::f2::cube::empty_section();
                            status = crate::status_of(
                                err,
                                sift_rs_f2a_mpost_finish(
                                    acc,
                                    parts,
                                    part_ids,
                                    nparts,
                                    tmp_pool.as_mut_ptr().cast(),
                                    &mut tmp_sec,
                                ),
                            );
                            if status.is_ok() && tmp_sec.len > 0 {
                                let mut th = SiftMemberPostHdrC::default();
                                match mpost_read_hdr(&tmp_sec, &mut th, None, err) {
                                    Ok(true) => {
                                        for ti in 0..th.nparts {
                                            let mut tp = SiftMemberPostPartC::default();
                                            status = crate::status_of(
                                                err,
                                                sift_f2a_bytes_read(
                                                    ptr::from_ref(&tmp_sec),
                                                    th.parts_off + u64::from(ti) * psz,
                                                    psz,
                                                    (ptr::from_mut(&mut tp).cast::<c_void>())
                                                        .cast(),
                                                ),
                                            );
                                            if !status.is_ok() {
                                                break;
                                            }
                                            if tp.part_id == pid {
                                                status = mw_copy_part_verbatim(
                                                    w,
                                                    &tmp_sec,
                                                    &th,
                                                    &tp,
                                                    new_pl.gen_hash,
                                                    new_base,
                                                    err,
                                                );
                                                break;
                                            }
                                        }
                                    }
                                    Ok(false) => {}
                                    Err(st) => status = st,
                                }
                            }
                            let mut eb_tp = SiftErrBuf::default();
                            let _ = crate::status_of(
                                &mut eb_tp,
                                sift_f2a_scpool_close(tmp_pool.as_mut_ptr().cast(), false),
                            );
                        }
                    }
                    let mut eb_ac = SiftErrBuf::default();
                    let _ = crate::status_of(&mut eb_ac, sift_rs_f2a_mpost_close(acc));
                }
            }
            pfree(new_pl.spans);
        }
        if status.is_ok() && ok && w.nparts > 0 {
            status = crate::status_of(err, sift_rs_f2a_mpost_mw_serialize(w, out_pool, out_sec));
        }
        let mut eb_close = SiftErrBuf::default();
        let _ = crate::status_of(&mut eb_close, sift_rs_f2a_mpost_mw_close(w));
        crate::try_status!(status);
        *ok_out = ok;
        SiftStatus::Ok
    })
}
