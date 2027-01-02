use super::lookup::{decode_part_to_acc, mw_copy_part_verbatim};
use super::*;
use crate::cube::abi::Section;
use crate::cube::abi::SiftMpostSpanC;
use crate::cube::mpost::serialize::sift_rs_f2a_mpost_finish_ver;
use crate::cube::views::PartBuffers;
use crate::cube::views::PartMap;
use crate::f2::cube::pool::sift_scpool_close;
use sift_abi::HostMemCtx;
use sift_abi::hash::FxBuildHasher;
use sift_f2_cube::mpost_layout::{
    MpostLayoutIndex, MpostMergeAction, MpostPartMapInput, MpostSourcePart, classify_mpost_merge_sources,
};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use std::collections::{HashMap, HashSet};

fn build_layout_index(parts: PartMap<'_>) -> MpostLayoutIndex {
    let inputs: Vec<_> = parts
        .entries
        .iter()
        .enumerate()
        .map(|(e, pe)| MpostPartMapInput {
            part_id: parts.owner(e),
            part_gen: pe.part_gen,
            base_granule_idx: pe.base_granule_idx,
            ngranules: pe.ngranules,
        })
        .collect();
    MpostLayoutIndex::build(&inputs)
}
fn fill_layout_c(idx: &MpostLayoutIndex, pid: u64, buf: &mut Vec<SiftMpostSpanC>) -> SiftMpostLayoutC {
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
        buf.push(SiftMpostSpanC { global_base: sp.global_base, local_base: sp.local_base, ngranules: sp.ngranules });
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

fn filter_entries_for_pids(
    out_layout: &MpostLayoutIndex,
    parts: PartMap<'_>,
    pids: &[u64],
) -> (Vec<SiftScopePartMapEntryC>, Vec<u64>) {
    pids.iter()
        .flat_map(|&pid| out_layout.spans(pid))
        .map(|span| {
            let i = span.entry_idx as usize;
            (parts.entries[i], parts.owner(i))
        })
        .unzip()
}
fn read_part_table(sec: Section<'_>, hdr: &SiftMemberPostHdrC) -> Result<Vec<SiftMemberPostPartC>, SiftError> {
    // SAFETY: caller validated `sec` and `hdr` via `mpost_read_hdr`.
    {
        let n = hdr.nparts as usize;
        let mut out = vec![SiftMemberPostPartC::default(); n];
        if n > 0 {
            sec.read_slice(hdr.parts_off, &mut out)?;
        }
        Ok(out)
    }
}

fn build_meta_layout_index(mv: crate::f2::cube::views::MetaView<'_>) -> Result<MpostLayoutIndex, SiftError> {
    let nparts = mv.hdr().nparts;
    let mut mp = vec![SiftScopePartMapEntryC::default(); nparts as usize];
    let mut pids = vec![0u64; nparts as usize];
    sift_f2a_v3_copy_parts(mv.raw(), &mut mp, Some(&mut pids), None)?;
    Ok(build_layout_index(PartMap { entries: &mp, owners: Some(&pids) }))
}

fn inline_budget() -> SiftScopePoolBudgetC {
    SiftScopePoolBudgetC { used: 0, peak: 0, limit: SIFT_SCOPE_POOL_INLINE, live_cx: ptr::null_mut() }
}

fn init_inline_mpost_acc(
    acc: &mut SiftMpostAccC,
    budget: &mut SiftScopePoolBudgetC,
    mcxt: &HostMemCtx,
) -> Result<(), SiftError> {
    sift_rs_f2a_mpost_init(acc, mcxt, ptr::NonNull::from(budget))
}

#[allow(clippy::too_many_arguments)]
fn decode_meta_part_cached(
    m: &SiftScopeMetaC,
    layout_cache: &mut Option<MpostLayoutIndex>,
    pid: u64,
    hdr: &SiftMemberPostHdrC,
    part: &SiftMemberPostPartC,
    span_buf: &mut Vec<SiftMpostSpanC>,
    acc: &mut SiftMpostAccC,
) -> Result<bool, SiftError> {
    sift_f2a_phase_visit_mpost_read(7);
    if layout_cache.is_none() {
        *layout_cache = Some(build_meta_layout_index(crate::f2::cube::views::MetaView::new(m))?);
    }
    let Some(ref idx) = *layout_cache else {
        return Ok(true);
    };
    let pl = fill_layout_c(idx, pid, span_buf);
    decode_part_to_acc(m.member_postings.get(), hdr, part, &pl, None, acc)
}

struct WorkerMpostSrc {
    msrc: *const c_void,
    meta: *const SiftScopeMetaC,
    hdr: SiftMemberPostHdrC,
    parts: Vec<SiftMemberPostPartC>,
    src_parts: Vec<MpostSourcePart>,
}

pub fn sift_rs_f2a_mpost_merge_sources(
    job: &crate::cube::abi::SiftScopeMergeJobC,
    out_pool: &mut SiftScopePoolC,
    out_sec: &mut SiftScopeSectionC,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2a_phase_visit_mpost_read(6);
        *out_sec = Default::default();
        *ok_out = true;
        let srcs = job.sources();
        let source = (*job.spec).source.as_ref().filter(|src| src.nparts > 0);
        if (job.nparts == 0 && source.is_none()) || !srcs.iter().any(|s| !(*s.meta).member_postings.get().is_empty()) {
            return Ok(());
        }
        let owned = source.map(|s| PartBuffers::read(s)).transpose()?;
        let parts =
            owned.as_ref().map_or_else(|| PartMap::from_raw(job.parts, job.part_ids, job.nparts), PartBuffers::view);
        let out_layout = build_layout_index(parts);
        let mut ok = true;
        let res = (|| -> Result<(), SiftError> {
            if out_layout.live_pids().is_empty() {
                return Ok(());
            }
            let mut workers = Vec::with_capacity(srcs.len());
            for src in srcs {
                let (msrc, m) = (ptr::from_ref(src).cast(), src.meta);
                let mr = &*m;
                let postings = mr.member_postings.get();
                if postings.is_empty() {
                    continue;
                }
                if !sift_rs_f2a_mpost_check(postings)? {
                    ok = false;
                    return Ok(());
                }
                let mut sh = SiftMemberPostHdrC::default();
                if !mpost_read_hdr(postings, &mut sh, None)? {
                    ok = false;
                    return Ok(());
                }
                let part_descs = read_part_table(postings, &sh)?;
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
                workers.push(WorkerMpostSrc { msrc, meta: m, hdr: sh, parts: part_descs, src_parts });
            }
            if workers.is_empty() {
                return Ok(());
            }
            let (out_limit, out_shared) = (out_pool.limit, out_pool.shared);
            let mut w: SiftMpostWriterC = FromZeros::new_zeroed();
            let mcxt = sift_host_current_mcxt();
            sift_rs_f2a_mpost_mw_init(
                &mut w,
                sift_pg_base::pg::context(mcxt),
                out_limit,
                ptr::NonNull::new(out_shared),
            )?;
            let w = &mut w;
            let mut tmp_pool = SiftScopePoolC::default();
            let mut tmp_pool_open = false;
            let inner_res = (|| -> Result<(), SiftError> {
                let src_slices: Vec<&[MpostSourcePart]> = workers.iter().map(|wk| wk.src_parts.as_slice()).collect();
                let plan = classify_mpost_merge_sources(&out_layout, w.use_v2, &src_slices);
                let mut merge_pids_vec: Vec<u64> = Vec::new();
                let mut merge_pids: HashSet<u64, FxBuildHasher> = HashSet::with_hasher(FxBuildHasher::default());
                for entry in &plan {
                    if entry.action == MpostMergeAction::DecodeMerge {
                        merge_pids_vec.push(entry.part_id);
                        merge_pids.insert(entry.part_id);
                    }
                }
                let mut tmp_sec = Section::EMPTY;
                let mut tmp_hdr = SiftMemberPostHdrC::default();
                let mut merged_by_pid: HashMap<u64, SiftMemberPostPartC, FxBuildHasher> =
                    HashMap::with_capacity_and_hasher(merge_pids_vec.len(), FxBuildHasher::default());
                if !merge_pids.is_empty() {
                    let mut acc: SiftMpostAccC = FromZeros::new_zeroed();
                    let mut budget = inline_budget();
                    init_inline_mpost_acc(&mut acc, &mut budget, sift_pg_base::pg::context(mcxt))?;
                    let acc = &mut acc;
                    let dec_res = (|| -> Result<(), SiftError> {
                        let mut span_buf: Vec<SiftMpostSpanC> = Vec::with_capacity(8);
                        for wk in &workers {
                            if !ok {
                                break;
                            }
                            if !wk.parts.iter().any(|sp| merge_pids.contains(&sp.part_id)) {
                                continue;
                            }
                            let src_layout = build_meta_layout_index(crate::f2::cube::views::MetaView::new(&*wk.meta))?;
                            let mr = &*wk.meta;
                            for sp in &wk.parts {
                                if !ok {
                                    break;
                                }
                                if !merge_pids.contains(&sp.part_id) {
                                    continue;
                                }
                                let spl = fill_layout_c(&src_layout, sp.part_id, &mut span_buf);
                                ok = decode_part_to_acc(
                                    mr.member_postings.get(),
                                    &wk.hdr,
                                    sp,
                                    &spl,
                                    wk.msrc.cast::<crate::cube::abi::SiftScopeMergeSrcC>().as_ref(),
                                    acc,
                                )?;
                            }
                        }
                        if ok {
                            tmp_pool.init(sift_pg_base::pg::context(mcxt), SIFT_SCOPE_POOL_INLINE)?;
                            tmp_pool_open = true;
                            let (f_parts, f_pids) = filter_entries_for_pids(&out_layout, parts, &merge_pids_vec);
                            tmp_sec = sift_rs_f2a_mpost_finish_ver(
                                acc,
                                PartMap { entries: &f_parts, owners: Some(&f_pids) },
                                w.use_v2,
                                &mut tmp_pool,
                            )?;
                            if tmp_sec.len() > 0 && mpost_read_hdr(tmp_sec, &mut tmp_hdr, None)? {
                                for tp in read_part_table(tmp_sec, &tmp_hdr)? {
                                    merged_by_pid.insert(tp.part_id, tp);
                                }
                            }
                        }
                        Ok(())
                    })();
                    let close_res = sift_rs_f2a_mpost_close(acc);
                    dec_res.and(close_res)?;
                }
                for entry in &plan {
                    if !ok {
                        break;
                    }
                    let Some(sum) = out_layout.summary(entry.part_id) else {
                        continue;
                    };
                    match entry.action {
                        MpostMergeAction::Verbatim { source_idx, part_idx } => {
                            let wk = &workers[source_idx as usize];
                            mw_copy_part_verbatim(
                                w,
                                (&*wk.meta).member_postings.get(),
                                &wk.hdr,
                                &wk.parts[part_idx as usize],
                                sum.gen_hash,
                                sum.base_granule,
                            )?;
                        }
                        MpostMergeAction::DecodeMerge => {
                            if let Some(tp) = merged_by_pid.get(&entry.part_id) {
                                mw_copy_part_verbatim(w, tmp_sec, &tmp_hdr, tp, sum.gen_hash, sum.base_granule)?;
                            }
                        }
                    }
                }
                if ok && w.nparts > 0 {
                    (*out_sec).set(sift_rs_f2a_mpost_mw_serialize(w, out_pool)?);
                }
                Ok(())
            })();
            if tmp_pool_open {
                sift_scpool_close(&mut tmp_pool);
            }
            let close_res = sift_rs_f2a_mpost_mw_close(w);
            inner_res.and(close_res)
        })();
        res?;
        *ok_out = ok;
        Ok(())
    }
}

pub(in crate::cube) fn sift_rs_f2a_mpost_refresh_merge(
    old: &SiftScopeMetaC,
    fresh: &SiftScopeMetaC,
    job: &crate::cube::abi::RustRefreshJob<'_>,
    out_pool: &mut SiftScopePoolC,
    out_sec: &mut SiftScopeSectionC,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2a_phase_visit_mpost_read(8);
        *out_sec = Default::default();
        *ok_out = false;
        let (oldr, freshr) = (old, fresh);
        let has_old = oldr.member_postings.len() > 0;
        let has_fresh = freshr.member_postings.len() > 0;
        let (mut oh, mut fh) = (SiftMemberPostHdrC::default(), SiftMemberPostHdrC::default());
        let check_and_read_hdr = |sec: Section<'_>, hdr: &mut SiftMemberPostHdrC| -> Result<bool, SiftError> {
            Ok(sift_rs_f2a_mpost_check(sec)? && mpost_read_hdr(sec, hdr, None)?)
        };
        if has_old && !check_and_read_hdr(oldr.member_postings.get(), &mut oh)? {
            return Ok(());
        }
        if has_fresh && !check_and_read_hdr(freshr.member_postings.get(), &mut fh)? {
            return Ok(());
        }
        let parts = job.part_map();
        if (!has_old && !has_fresh) || parts.entries.is_empty() {
            *ok_out = true;
            return Ok(());
        }
        let out_layout = build_layout_index(parts);
        let live_pids = out_layout.live_pids();
        if live_pids.is_empty() {
            *ok_out = true;
            return Ok(());
        }
        let psz = size_of::<SiftMemberPostPartC>() as u64;
        if has_old
            && !has_fresh
            && (oh.nparts as usize) == live_pids.len()
            && (oh.version == SIFT_MPOST_V2_VER) == crate::f2::cube::abi::sift_f2a_mpost_write_v2()
        {
            let mut exact = true;
            for (i, &pid) in live_pids.iter().enumerate() {
                let op: SiftMemberPostPartC = oldr.member_postings.get().read(oh.parts_off + (i as u64) * psz)?;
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
                (*out_sec).set(oldr.member_postings.get());
                *ok_out = true;
                return Ok(());
            }
        }
        let (out_limit, out_shared) = (out_pool.limit, out_pool.shared);
        let mut w: SiftMpostWriterC = FromZeros::new_zeroed();
        let mcxt = sift_host_current_mcxt();
        sift_rs_f2a_mpost_mw_init(&mut w, sift_pg_base::pg::context(mcxt), out_limit, ptr::NonNull::new(out_shared))?;
        let w = &mut w;
        let find_part = |sec: Section<'_>,
                         h: &SiftMemberPostHdrC,
                         pid: u64,
                         out: &mut SiftMemberPostPartC|
         -> Result<bool, SiftError> {
            let lo = crate::f2::cube::lower_bound_u32(h.nparts, |m| {
                let p: SiftMemberPostPartC = sec.read(h.parts_off + u64::from(m) * psz)?;
                Ok::<_, SiftError>(p.part_id < pid)
            })?;
            if lo < h.nparts {
                *out = sec.read(h.parts_off + u64::from(lo) * psz)?;
                return Ok(out.part_id == pid);
            }
            Ok(false)
        };
        let mut old_layout: Option<MpostLayoutIndex> = None;
        let mut fresh_layout: Option<MpostLayoutIndex> = None;
        let mut span_buf: Vec<SiftMpostSpanC> = Vec::with_capacity(8);
        let mut ok = true;
        let run_res = (|| -> Result<(), SiftError> {
            for &pid in live_pids {
                if !ok {
                    break;
                }
                let mut op = SiftMemberPostPartC::default();
                let mut fp = SiftMemberPostPartC::default();
                let in_old = has_old && find_part(oldr.member_postings.get(), &oh, pid, &mut op)?;
                let in_fresh = has_fresh && find_part(freshr.member_postings.get(), &fh, pid, &mut fp)?;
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
                    mw_copy_part_verbatim(w, sec.get(), hdr, part, sum.gen_hash, sum.base_granule)?;
                } else if in_old || in_fresh {
                    let mut acc: SiftMpostAccC = FromZeros::new_zeroed();
                    let mut budget = inline_budget();
                    init_inline_mpost_acc(&mut acc, &mut budget, sift_pg_base::pg::context(mcxt))?;
                    let acc = &mut acc;
                    let dec_res = (|| -> Result<(), SiftError> {
                        for (active, meta, cache, hdr, part) in
                            [(in_old, old, &mut old_layout, &oh, &op), (in_fresh, fresh, &mut fresh_layout, &fh, &fp)]
                        {
                            if !active || !ok {
                                continue;
                            }
                            ok = decode_meta_part_cached(meta, cache, pid, hdr, part, &mut span_buf, acc)?;
                        }
                        if ok {
                            let mut tmp_pool = SiftScopePoolC::default();
                            tmp_pool.init(sift_pg_base::pg::context(mcxt), SIFT_SCOPE_POOL_INLINE)?;
                            let pool_res = (|| -> Result<(), SiftError> {
                                let (f_parts, f_pids) = filter_entries_for_pids(&out_layout, parts, &[pid]);
                                let tmp_sec = sift_rs_f2a_mpost_finish(
                                    acc,
                                    PartMap { entries: &f_parts, owners: Some(&f_pids) },
                                    &mut tmp_pool,
                                )?;
                                if tmp_sec.len() > 0 {
                                    let mut th = SiftMemberPostHdrC::default();
                                    if mpost_read_hdr(tmp_sec, &mut th, None)? {
                                        let tparts = read_part_table(tmp_sec, &th)?;
                                        if let Some(tp) = tparts.iter().find(|tp| tp.part_id == pid) {
                                            mw_copy_part_verbatim(w, tmp_sec, &th, tp, sum.gen_hash, sum.base_granule)?;
                                        }
                                    }
                                }
                                Ok(())
                            })();
                            sift_scpool_close(&mut tmp_pool);
                            pool_res?;
                        }
                        Ok(())
                    })();
                    let close_res = sift_rs_f2a_mpost_close(acc);
                    dec_res.and(close_res)?;
                }
            }
            if ok && w.nparts > 0 {
                (*out_sec).set(sift_rs_f2a_mpost_mw_serialize(w, out_pool)?);
            }
            Ok(())
        })();
        let close_res = sift_rs_f2a_mpost_mw_close(w);
        run_res.and(close_res)?;
        *ok_out = ok;
        Ok(())
    }
}
