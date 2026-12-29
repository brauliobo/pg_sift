use super::lookup::{decode_part_to_acc, mw_copy_part_verbatim};
use super::*;
use crate::cube::abi::SiftMpostSpanC;
use crate::cube::mpost::serialize::sift_rs_f2a_mpost_finish_ver;
use sift_abi::HostMemCtx;
use sift_abi::hash::FxBuildHasher;
use sift_f2_cube::mpost_layout::{
    MpostLayoutIndex, MpostMergeAction, MpostPartMapInput, MpostSourcePart,
    classify_mpost_merge_sources,
};
use sift_pg_base::zero::FromZeros;
use std::collections::{HashMap, HashSet};

unsafe fn build_layout_index(
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
) -> MpostLayoutIndex {
    // SAFETY: caller guarantees `parts` (and `part_ids` if non-null) span `nparts` entries.
    unsafe {
        let slice = sift_pg_base::guard::opt_slice(parts, nparts as usize);
        let mut inputs = Vec::with_capacity(slice.len());
        for (e, pe) in slice.iter().enumerate() {
            let part_id = if part_ids.is_null() {
                0
            } else {
                *part_ids.add(e)
            };
            inputs.push(MpostPartMapInput {
                part_id,
                part_gen: pe.part_gen,
                base_granule_idx: pe.base_granule_idx,
                ngranules: pe.ngranules,
            });
        }
        MpostLayoutIndex::build(&inputs)
    }
}

fn fill_layout_c(
    idx: &MpostLayoutIndex,
    pid: u64,
    buf: &mut Vec<SiftMpostSpanC>,
) -> SiftMpostLayoutC {
    buf.clear();
    let Some(sum) = idx.summary(pid) else {
        return SiftMpostLayoutC {
            part_id: pid,
            gen_hash: 0,
            ngranules: 0,
            pad0: 0,
            spans: ptr::null_mut(),
            nspans: 0,
            pad1: 0,
        };
    };
    for sp in idx.spans(pid) {
        buf.push(SiftMpostSpanC {
            global_base: sp.global_base,
            local_base: sp.local_base,
            ngranules: sp.ngranules,
        });
    }
    SiftMpostLayoutC {
        part_id: pid,
        gen_hash: sum.gen_hash,
        ngranules: sum.ngranules,
        pad0: 0,
        spans: buf.as_mut_ptr(),
        nspans: buf.len() as u32,
        pad1: 0,
    }
}

unsafe fn filter_entries_for_pids(
    out_layout: &MpostLayoutIndex,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    pids: &[u64],
) -> (Vec<SiftScopePartMapEntryC>, Vec<u64>) {
    // SAFETY: `entry_idx` values come from `build_layout_index` over `(parts, part_ids)`.
    unsafe {
        let mut f_parts = Vec::with_capacity(pids.len());
        let mut f_pids = Vec::with_capacity(pids.len());
        for &pid in pids {
            for sp in out_layout.spans(pid) {
                let idx = sp.entry_idx as usize;
                f_parts.push(*parts.add(idx));
                f_pids.push(if part_ids.is_null() {
                    0
                } else {
                    *part_ids.add(idx)
                });
            }
        }
        (f_parts, f_pids)
    }
}

unsafe fn read_part_table(
    sec: &SiftScopeSectionC,
    hdr: &SiftMemberPostHdrC,
    err: *mut SiftErrBuf,
) -> Result<Vec<SiftMemberPostPartC>, SiftStatus> {
    // SAFETY: caller validated `sec` and `hdr` via `mpost_read_hdr`.
    unsafe {
        let n = hdr.nparts as usize;
        let mut out = vec![SiftMemberPostPartC::default(); n];
        if n > 0 {
            let bytes = (n as u64) * (size_of::<SiftMemberPostPartC>() as u64);
            let st = crate::status_of(
                err,
                sift_f2a_bytes_read(
                    ptr::from_ref(sec),
                    hdr.parts_off,
                    bytes,
                    out.as_mut_ptr().cast(),
                ),
            );
            if !st.is_ok() {
                return Err(st);
            }
        }
        Ok(out)
    }
}

unsafe fn build_meta_layout_index(
    m: *const SiftScopeMetaC,
    err: *mut SiftErrBuf,
) -> Result<MpostLayoutIndex, SiftStatus> {
    // SAFETY: caller guarantees `m` points to a valid `SiftScopeMetaC`.
    unsafe {
        let mr = &*m;
        let mut mp = vec![SiftScopePartMapEntryC::default(); mr.hdr.nparts as usize];
        let mut pids = vec![0u64; mr.hdr.nparts as usize];
        crate::check_status(crate::status_of(
            err,
            sift_f2a_v3_copy_parts(m, mp.as_mut_ptr(), pids.as_mut_ptr(), ptr::null_mut()),
        ))?;
        Ok(build_layout_index(mp.as_ptr(), pids.as_ptr(), mr.hdr.nparts))
    }
}

fn inline_budget() -> SiftScopePoolBudgetC {
    SiftScopePoolBudgetC {
        used: 0,
        peak: 0,
        limit: SIFT_SCOPE_POOL_INLINE,
        live_cx: ptr::null_mut(),
    }
}

unsafe fn init_inline_mpost_acc(
    acc: *mut SiftMpostAccC,
    budget: &mut SiftScopePoolBudgetC,
    mcxt: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers for `acc`, `budget`, `mcxt`, and `err`.
    unsafe { crate::status_of(err, sift_rs_f2a_mpost_init(acc, mcxt, budget)) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn decode_meta_part_cached(
    m: *const SiftScopeMetaC,
    layout_cache: &mut Option<MpostLayoutIndex>,
    pid: u64,
    hdr: &SiftMemberPostHdrC,
    part: &SiftMemberPostPartC,
    span_buf: &mut Vec<SiftMpostSpanC>,
    acc: *mut SiftMpostAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller guarantees `m`, `acc`, and `err` are valid.
    unsafe {
        sift_f2a_phase_visit_mpost_read(7);
        if layout_cache.is_none() {
            *layout_cache = Some(build_meta_layout_index(m, err)?);
        }
        let Some(ref idx) = *layout_cache else {
            return Ok(true);
        };
        let pl = fill_layout_c(idx, pid, span_buf);
        decode_part_to_acc(&(*m).member_postings, hdr, part, &pl, ptr::null(), acc, err)
    }
}

struct WorkerMpostSrc {
    msrc: *const c_void,
    meta: *const SiftScopeMetaC,
    hdr: SiftMemberPostHdrC,
    parts: Vec<SiftMemberPostPartC>,
    src_parts: Vec<MpostSourcePart>,
}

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
        let (mut sparts, mut sowners, mut snparts, mut has_src) =
            (ptr::null_mut(), ptr::null_mut(), 0u32, false);
        if has_part_source {
            let st = crate::status_of(
                err,
                crate::f2::cube::abi::sift_f2a_mpost_collect_source_parts(
                    part_source.cast(),
                    &mut sparts,
                    &mut sowners,
                    &mut snparts,
                    &mut has_src,
                ),
            );
            if !st.is_ok() {
                free_job_tmp(srcs, metas);
                return st;
            }
        }
        let (out_parts, out_part_ids, out_nparts) = if has_src {
            (sparts.cast_const(), sowners.cast_const(), snparts)
        } else {
            (parts, part_ids, nparts)
        };
        let out_layout = build_layout_index(out_parts, out_part_ids, out_nparts);
        if out_layout.live_pids().is_empty() {
            if has_src {
                pfree(sowners);
                pfree(sparts);
            }
            free_job_tmp(srcs, metas);
            return SiftStatus::Ok;
        }

        let mut ok = true;
        let mut status = SiftStatus::Ok;
        let mut workers: Vec<WorkerMpostSrc> = Vec::with_capacity(nsrc as usize);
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
            if !chk_ok {
                ok = false;
                break;
            }
            let mut sh = SiftMemberPostHdrC::default();
            match mpost_read_hdr(&mr.member_postings, &mut sh, None)
                .map_err(|e| crate::status_of(err, Err(e)))
            {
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
            let part_descs = match read_part_table(&mr.member_postings, &sh, err) {
                Ok(v) => v,
                Err(st) => {
                    status = st;
                    break;
                }
            };
            let is_v2 = sh.version == SIFT_MPOST_V2_VER;
            let src_parts = part_descs
                .iter()
                .map(|sp| MpostSourcePart {
                    part_id: sp.part_id,
                    ngranules: sp.ngranules,
                    part_gen_hash: sp.part_gen_hash,
                    is_v2,
                })
                .collect();
            workers.push(WorkerMpostSrc {
                msrc,
                meta: m,
                hdr: sh,
                parts: part_descs,
                src_parts,
            });
        }

        if status.is_ok() && ok && !workers.is_empty() {
            let (mut out_limit, mut out_shared) = (0u64, ptr::null_mut());
            sift_f2a_scpool_meta(&*out_pool, &mut out_limit, &mut out_shared);
            let mut w: SiftMpostWriterC = FromZeros::new_zeroed();
            let mcxt = sift_host_current_mcxt();
            status = crate::status_of(
                err,
                sift_rs_f2a_mpost_mw_init(&raw mut w, mcxt, out_limit, out_shared),
            );
            if status.is_ok() {
                let w = &mut w;
                let src_slices: Vec<&[MpostSourcePart]> =
                    workers.iter().map(|wk| wk.src_parts.as_slice()).collect();
                let plan = classify_mpost_merge_sources(&out_layout, w.use_v2, &src_slices);
                let mut merge_pids_vec: Vec<u64> = Vec::new();
                let mut merge_pids: HashSet<u64, FxBuildHasher> =
                    HashSet::with_hasher(FxBuildHasher::default());
                for entry in &plan {
                    if entry.action == MpostMergeAction::DecodeMerge {
                        merge_pids_vec.push(entry.part_id);
                        merge_pids.insert(entry.part_id);
                    }
                }

                let mut tmp_pool = [0u64; 184];
                let mut tmp_pool_open = false;
                let mut tmp_sec = crate::f2::cube::empty_section();
                let mut tmp_hdr = SiftMemberPostHdrC::default();
                let mut merged_by_pid: HashMap<u64, SiftMemberPostPartC, FxBuildHasher> =
                    HashMap::with_capacity_and_hasher(
                        merge_pids_vec.len(),
                        FxBuildHasher::default(),
                    );

                if !merge_pids.is_empty() {
                    let mut acc: SiftMpostAccC = FromZeros::new_zeroed();
                    let mut budget = inline_budget();
                    status = init_inline_mpost_acc(&raw mut acc, &mut budget, mcxt, err);
                    if status.is_ok() {
                        let acc = &mut acc;
                        let mut span_buf: Vec<SiftMpostSpanC> = Vec::with_capacity(8);
                        for wk in &workers {
                            if !ok || !status.is_ok() {
                                break;
                            }
                            if !wk.parts.iter().any(|sp| merge_pids.contains(&sp.part_id)) {
                                continue;
                            }
                            let src_layout = match build_meta_layout_index(wk.meta, err) {
                                Ok(v) => v,
                                Err(st) => {
                                    status = st;
                                    break;
                                }
                            };
                            let mr = &*wk.meta;
                            for sp in &wk.parts {
                                if !ok || !status.is_ok() {
                                    break;
                                }
                                if !merge_pids.contains(&sp.part_id) {
                                    continue;
                                }
                                let spl = fill_layout_c(&src_layout, sp.part_id, &mut span_buf);
                                match decode_part_to_acc(
                                    &mr.member_postings,
                                    &wk.hdr,
                                    sp,
                                    &spl,
                                    wk.msrc,
                                    acc,
                                    err,
                                ) {
                                    Ok(v) => ok = v,
                                    Err(st) => status = st,
                                }
                            }
                        }
                        if status.is_ok() && ok {
                            status = crate::status_of(
                                err,
                                sift_f2a_scpool_init(
                                    tmp_pool.as_mut_ptr().cast(),
                                    mcxt,
                                    SIFT_SCOPE_POOL_INLINE,
                                ),
                            );
                            if status.is_ok() {
                                tmp_pool_open = true;
                                let (f_parts, f_pids) = filter_entries_for_pids(
                                    &out_layout,
                                    out_parts,
                                    out_part_ids,
                                    &merge_pids_vec,
                                );
                                status = crate::status_of(
                                    err,
                                    sift_rs_f2a_mpost_finish_ver(
                                        acc,
                                        f_parts.as_ptr(),
                                        f_pids.as_ptr(),
                                        f_parts.len() as u32,
                                        w.use_v2,
                                        tmp_pool.as_mut_ptr().cast(),
                                        &mut tmp_sec,
                                    ),
                                );
                                if status.is_ok() && tmp_sec.len > 0 {
                                    match mpost_read_hdr(&tmp_sec, &mut tmp_hdr, None)
                                        .map_err(|e| crate::status_of(err, Err(e)))
                                    {
                                        Ok(true) => match read_part_table(&tmp_sec, &tmp_hdr, err) {
                                            Ok(tparts) => {
                                                for tp in tparts {
                                                    merged_by_pid.insert(tp.part_id, tp);
                                                }
                                            }
                                            Err(st) => status = st,
                                        },
                                        Ok(false) => {}
                                        Err(st) => status = st,
                                    }
                                }
                            }
                        }
                        let _ = sift_rs_f2a_mpost_close(acc);
                    }
                }

                for entry in &plan {
                    if !ok || !status.is_ok() {
                        break;
                    }
                    let Some(sum) = out_layout.summary(entry.part_id) else {
                        continue;
                    };
                    match entry.action {
                        MpostMergeAction::Verbatim {
                            source_idx,
                            part_idx,
                        } => {
                            let wk = &workers[source_idx as usize];
                            status = mw_copy_part_verbatim(
                                w,
                                &(*wk.meta).member_postings,
                                &wk.hdr,
                                &wk.parts[part_idx as usize],
                                sum.gen_hash,
                                sum.base_granule,
                                err,
                            );
                        }
                        MpostMergeAction::DecodeMerge => {
                            if let Some(tp) = merged_by_pid.get(&entry.part_id) {
                                status = mw_copy_part_verbatim(
                                    w,
                                    &tmp_sec,
                                    &tmp_hdr,
                                    tp,
                                    sum.gen_hash,
                                    sum.base_granule,
                                    err,
                                );
                            }
                        }
                    }
                }

                if tmp_pool_open {
                    let _ = sift_f2a_scpool_close(tmp_pool.as_mut_ptr().cast(), false);
                }
                if status.is_ok() && ok && w.nparts > 0 {
                    status =
                        crate::status_of(err, sift_rs_f2a_mpost_mw_serialize(w, out_pool, out_sec));
                }
                let _ = sift_rs_f2a_mpost_mw_close(w);
            }
        }

        if has_src {
            pfree(sowners);
            pfree(sparts);
        }
        free_job_tmp(srcs, metas);
        crate::try_status!(status);
        *ok_out = ok;
        SiftStatus::Ok
    })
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
                mpost_read_hdr(sec, hdr, None).map_err(|e| crate::status_of(err, Err(e)))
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
        let out_layout = build_layout_index(parts, part_ids, nparts);
        let live_pids = out_layout.live_pids();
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
                ) {
                    Ok(v) => v,
                    Err(e) => return crate::status_of(err, Err(e)),
                };
                let Some(sum) = out_layout.summary(pid) else {
                    exact = false;
                    break;
                };
                if op.part_id != pid
                    || op.ngranules != sum.ngranules
                    || op.part_gen_hash != sum.gen_hash
                    || op.base_granule != sum.base_granule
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
                *out =
                    crate::f2::cube::read_pod(ptr::from_ref(sec), h.parts_off + u64::from(m) * psz)
                        .map_err(|e| crate::status_of(err, Err(e)))?;
                match out.part_id.cmp(&pid) {
                    core::cmp::Ordering::Less => l = m + 1,
                    core::cmp::Ordering::Greater => r = m,
                    core::cmp::Ordering::Equal => return Ok(true),
                }
            }
            Ok(false)
        };
        let mut old_layout: Option<MpostLayoutIndex> = None;
        let mut fresh_layout: Option<MpostLayoutIndex> = None;
        let mut span_buf: Vec<SiftMpostSpanC> = Vec::with_capacity(8);
        let mut ok = true;
        let mut status = SiftStatus::Ok;
        for &pid in live_pids {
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
            let Some(sum) = out_layout.summary(pid) else {
                continue;
            };
            let verbatim_src = if in_old
                && op.ngranules == sum.ngranules
                && op.part_gen_hash == sum.gen_hash
                && (oh.version == SIFT_MPOST_V2_VER) == w.use_v2
            {
                Some((&oldr.member_postings, &oh, &op))
            } else if !in_old
                && in_fresh
                && fp.ngranules == sum.ngranules
                && fp.part_gen_hash == sum.gen_hash
                && (fh.version == SIFT_MPOST_V2_VER) == w.use_v2
            {
                Some((&freshr.member_postings, &fh, &fp))
            } else {
                None
            };
            if let Some((sec, hdr, part)) = verbatim_src {
                status =
                    mw_copy_part_verbatim(w, sec, hdr, part, sum.gen_hash, sum.base_granule, err);
            } else if in_old || in_fresh {
                let mut acc: SiftMpostAccC = FromZeros::new_zeroed();
                let mut budget = inline_budget();
                status = init_inline_mpost_acc(&raw mut acc, &mut budget, mcxt, err);
                if status.is_ok() {
                    let acc = &mut acc;
                    for (active, meta, cache, hdr, part) in [
                        (in_old, old, &mut old_layout, &oh, &op),
                        (in_fresh, fresh, &mut fresh_layout, &fh, &fp),
                    ] {
                        if !active || !ok || !status.is_ok() {
                            continue;
                        }
                        match decode_meta_part_cached(
                            meta,
                            cache,
                            pid,
                            hdr,
                            part,
                            &mut span_buf,
                            acc,
                            err,
                        ) {
                            Ok(v) => ok = v,
                            Err(st) => status = st,
                        }
                    }
                    if status.is_ok() && ok {
                        let mut tmp_pool = [0u64; 184];
                        status = crate::status_of(
                            err,
                            sift_f2a_scpool_init(
                                tmp_pool.as_mut_ptr().cast(),
                                mcxt,
                                SIFT_SCOPE_POOL_INLINE,
                            ),
                        );
                        if status.is_ok() {
                            let mut tmp_sec = crate::f2::cube::empty_section();
                            let (f_parts, f_pids) =
                                filter_entries_for_pids(&out_layout, parts, part_ids, &[pid]);
                            status = crate::status_of(
                                err,
                                sift_rs_f2a_mpost_finish(
                                    acc,
                                    f_parts.as_ptr(),
                                    f_pids.as_ptr(),
                                    f_parts.len() as u32,
                                    tmp_pool.as_mut_ptr().cast(),
                                    &mut tmp_sec,
                                ),
                            );
                            if status.is_ok() && tmp_sec.len > 0 {
                                let mut th = SiftMemberPostHdrC::default();
                                match mpost_read_hdr(&tmp_sec, &mut th, None)
                                    .map_err(|e| crate::status_of(err, Err(e)))
                                {
                                    Ok(true) => match read_part_table(&tmp_sec, &th, err) {
                                        Ok(tparts) => {
                                            if let Some(tp) =
                                                tparts.iter().find(|tp| tp.part_id == pid)
                                            {
                                                status = mw_copy_part_verbatim(
                                                    w,
                                                    &tmp_sec,
                                                    &th,
                                                    tp,
                                                    sum.gen_hash,
                                                    sum.base_granule,
                                                    err,
                                                );
                                            }
                                        }
                                        Err(st) => status = st,
                                    },
                                    Ok(false) => {}
                                    Err(st) => status = st,
                                }
                            }
                            let _ = sift_f2a_scpool_close(tmp_pool.as_mut_ptr().cast(), false);
                        }
                    }
                    let _ = sift_rs_f2a_mpost_close(acc);
                }
            }
        }
        if status.is_ok() && ok && w.nparts > 0 {
            status = crate::status_of(err, sift_rs_f2a_mpost_mw_serialize(w, out_pool, out_sec));
        }
        let _ = sift_rs_f2a_mpost_mw_close(w);
        crate::try_status!(status);
        *ok_out = ok;
        SiftStatus::Ok
    })
}
