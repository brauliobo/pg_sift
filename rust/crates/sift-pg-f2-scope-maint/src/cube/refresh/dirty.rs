use super::*;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub(super) fn pass_list(
    total_granules: u32,
    all_lo: u32,
    all_hi: u32,
    plans: &[SiftCubeKeyPlanC],
    pass_out: &mut *mut u32,
    npass_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nwords = (u64::from(total_granules).div_ceil(64) as usize).max(1);
        let mut bits = vec![0u64; nwords];
        for pl in plans {
            for &g in opt_slice(pl.mask, pl.nmask as usize) {
                if g >= total_granules {
                    let msg = format!("scope refresh: granule {g} out of {total_granules}");
                    return Err(crate::err_of(SiftStatus::ErrInvariant, &msg));
                }
                bits[(g >> 6) as usize] |= 1u64 << (g & 63);
            }
        }
        for g in all_lo..all_hi {
            bits[(g >> 6) as usize] |= 1u64 << (g & 63);
        }
        let count: u32 = bits.iter().map(|w| w.count_ones()).sum();
        let all = (palloc((count as usize).max(1) * 4, false)).cast::<u32>();
        let mut n = 0usize;
        for (w, &v_init) in bits.iter().enumerate() {
            let mut v = v_init;
            while v != 0 {
                let g = (w as u32) * 64 + v.trailing_zeros();
                *all.add(n) = g;
                n += 1;
                v &= v - 1;
            }
        }
        *pass_out = all;
        *npass_out = count;
        Ok(())
    }
}

pub(crate) unsafe fn sift_rs_f2a_scope_refresh_dirty(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    dirty: *const SiftScopeDirtyC,
    ndirty: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut StringInfoDataC,
    stats: *mut sift_abi::HostScopeBuildStats,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut job = ptr::null_mut();
        let st = {
            sift_f2a_phase_visit_refresh(5);
            crate::status_of(err, sift_f2a_rjob_alloc(&mut job))
        };
        crate::try_status!(st);
        let mut sinfo: SiftRefreshSpecInfoC = FromZeros::new_zeroed();
        let (sinfo, oldr) = {
            sift_f2a_refresh_spec_info_raw(&*spec, &raw mut sinfo);
            (sinfo, &*old)
        };
        let np = oldr.hdr.nparts;
        let parts = palloc(
            (np as usize).max(1) * size_of::<SiftScopePartMapEntryC>(),
            false,
        )
        .cast::<SiftScopePartMapEntryC>();
        let is_pa = (oldr.hdr.flags & SIFT_SMETA_PART_ALIGNED) != 0;
        let part_ids = if is_pa {
            palloc((np as usize).max(1) * 8, true).cast::<u64>()
        } else {
            ptr::null_mut()
        };
        let part_phys_first = if is_pa {
            palloc((np as usize).max(1) * 4, true).cast::<u32>()
        } else {
            ptr::null_mut()
        };
        let mut status = crate::status_of(
            err,
            sift_rs_f2a_v3_copy_parts(old, parts, part_ids, part_phys_first),
        );
        if status.is_ok() {
            status = crate::status_of(err, sift_rs_f2a_refresh_kept_init(job, &*spec));
        }
        let mut hits: Vec<Vec<u32>> = vec![Vec::new(); (ndirty as usize).max(1)];
        if status.is_ok() {
            status = granules_hit(
                &*old,
                parts,
                part_ids,
                np,
                dirty,
                ndirty,
                src,
                (sinfo.flags & SIFT_SMETA_CODED_MEM) != 0,
                &mut hits,
                err,
            );
        }
        let (mut held, mut held_off) = (ptr::null_mut(), ptr::null_mut());
        if status.is_ok() {
            status = held_granules_hit(
                sinfo.held.cast(),
                dirty,
                ndirty,
                oldr.hdr.total_granules as u32,
                &mut hits,
                &mut held,
                &mut held_off,
                err,
            );
        }
        let plans = palloc(
            (ndirty as usize).max(1) * size_of::<SiftCubeKeyPlanC>(),
            true,
        )
        .cast::<SiftCubeKeyPlanC>();
        let sub_g_ptr = sift_f2a_rjob_sub_granules_ptr(job);
        let mut keys = Vec::with_capacity(ndirty as usize);
        if status.is_ok() {
            for (k, hit_k) in hits.iter().enumerate().take(ndirty as usize) {
                let dk = dirty.add(k);
                keys.push((*dk).key);
                let (hk, nhk): (*const u32, u32) = if !held.is_null() {
                    let (o0, o1) = (*held_off.add(k) as usize, *held_off.add(k + 1) as usize);
                    (held.add(o0).cast_const(), (o1 - o0) as u32)
                } else {
                    (ptr::null(), 0)
                };
                status = crate::status_of(
                    err,
                    plan_dirty_key(
                        old,
                        spec,
                        pm,
                        dk,
                        src,
                        hit_k,
                        hk,
                        nhk,
                        plans.add(k),
                        sub_g_ptr,
                        job,
                    ),
                );
                if !status.is_ok() {
                    break;
                }
            }
        }
        pfree(held);
        pfree(held_off);
        let (mut sub, mut pass, mut npass) = (ptr::null_mut(), ptr::null_mut(), 0u32);
        if status.is_ok() {
            status = key_pairs(
                pm,
                &keys,
                (sinfo.flags & SIFT_SMETA_MULTISET) != 0,
                &mut sub,
                err,
            );
        }
        if status.is_ok() {
            status = crate::status_of(
                err,
                pass_list(
                    oldr.hdr.total_granules as u32,
                    0,
                    0,
                    opt_slice(plans, ndirty as usize),
                    &mut pass,
                    &mut npass,
                ),
            );
        }
        if status.is_ok() {
            sift_f2a_rjob_init_fields(
                &mut *job,
                old,
                &*spec,
                sub,
                pm,
                plans,
                ndirty,
                parts,
                part_ids,
                part_phys_first,
                ptr::null_mut(),
                0,
                np,
                oldr.hdr.total_granules as u32,
                oldr.hdr.max_part_gen,
                0,
                0,
                pass,
                npass,
                ptr::null(),
                0,
            );
            status = crate::status_of(
                err,
                sift_rs_f2a_refresh_job_changed(&mut *job, dirty, ndirty),
            );
        }
        if status.is_ok() {
            status = crate::status_of(err, sift_rs_f2a_refresh_run(job, src, out, stats));
        }
        if status.is_ok() {
            sift_f2a_rjob_flush_stats(job, stats);
        }
        let mut eb_c = SiftErrBuf::default();
        let mut snap = SiftRefreshJobSnapC::default();
        if !sub.is_null() {
            let _ = crate::status_of(&mut eb_c, sift_rs_f2a_spm_free(sub));
        }
        pfree(pass);
        sift_f2a_rjob_set_plans(&mut *job, plans, ndirty);
        let _ = crate::status_of(&mut eb_c, sift_rs_f2a_refresh_free_plans(job));
        sift_f2a_rjob_get(&*job, &raw mut snap);
        let sn = snap;
        pfree(parts);
        pfree(part_ids);
        pfree(part_phys_first);
        pfree(sn.changed);
        sift_f2a_rjob_free(job);
        status
    })
}
/* ---- Touched-key discovery for part swaps ---- */
struct TouchedHitCtx {
    hit: *mut bool,
    nkeys: u32,
    status: SiftStatus,
    err: SiftErrBuf,
}
pub unsafe extern "C" fn sift_rs_f2a_refresh_touched_member(
    pm: *const SiftScopePairMapC,
    m: i64,
    arg: *mut c_void,
) {
    unsafe {
        let c = &mut *arg.cast::<TouchedHitCtx>();
        if !c.status.is_ok() {
            return;
        }
        let mut it = crate::f2::cube::empty_owners();
        let st = crate::status_of(&mut c.err, spm_owners_res(pm, m, &mut it));
        if !st.is_ok() {
            c.status = st;
            return;
        }
        let mut ord = 0u32;
        loop {
            let mut more = false;
            let st = crate::status_of(&mut c.err, spm_next_res(&mut it, &mut ord, &mut more));
            if !st.is_ok() {
                c.status = st;
                return;
            }
            if !more {
                break;
            }
            *c.hit.add(ord as usize) = true;
        }
    }
}
pub unsafe extern "C" fn sift_rs_f2a_refresh_touched_fallback(
    pm: *const SiftScopePairMapC,
    has_mm: bool,
    lo_m: i64,
    hi_m: i64,
    arg: *mut c_void,
) -> bool {
    unsafe {
        let (pmr, c) = (&*pm, &mut *arg.cast::<TouchedHitCtx>());
        if !c.status.is_ok() {
            return false;
        }
        if !has_mm {
            ptr::write_bytes(c.hit, 1, c.nkeys as usize);
            return false;
        }
        let mut i = 0u32;
        let st = crate::status_of(&mut c.err, spm_member_lower_bound_res(pmr, lo_m, &mut i));
        if !st.is_ok() {
            c.status = st;
            return false;
        }
        while i < pmr.nmembers {
            let mut span = SiftScopeMemberSpanC::default();
            let st = crate::status_of(&mut c.err, spm_member_at_res(pmr, i, &mut span));
            if !st.is_ok() {
                c.status = st;
                return false;
            }
            if span.id > hi_m {
                break;
            }
            for j in span.first..span.end {
                let mut ord = 0u32;
                let st = crate::status_of(&mut c.err, spm_ordinal_at_res(pmr, j, &mut ord));
                if !st.is_ok() {
                    c.status = st;
                    return false;
                }
                *c.hit.add(ord as usize) = true;
            }
            i += 1;
        }
        true
    }
}
pub(super) unsafe fn keys_touched(
    pm: *const SiftScopePairMapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    lo: u32,
    hi: u32,
    out: &mut Vec<i64>,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (pmr, mut lazy) = (&*pm, false);
        if !pmr.probe.is_null() {
            let (mut _ns, mut _rep, mut _hm, mut _fm) = (0u32, false, false, 0i64);
            let (mut _hlb, mut _hlm, mut _hrh) = (false, false, false);
            crate::f2::cube::abi::sift_f2a_probe_meta(
                pmr.probe, &mut _ns, &mut _rep, &mut _hm, &mut lazy, &mut _fm, &mut _hlb,
                &mut _hlm, &mut _hrh,
            );
        }
        if lazy {
            let (mut n, mut ptr_k) = (0u32, ptr::null_mut());
            let st = crate::status_of(
                &mut *err,
                sift_rs_f2a_pck2_keys_touched(pm, src, lo, hi, &mut n, &mut ptr_k),
            );
            if st.is_ok() && n > 0 && !ptr_k.is_null() {
                out.extend_from_slice(core::slice::from_raw_parts(ptr_k, n as usize));
            }
            pfree(ptr_k);
            return st;
        }
        if pmr.nkeys == 0 || lo >= hi {
            return SiftStatus::Ok;
        }
        let mut hit = vec![false; pmr.nkeys as usize];
        let mut ctx = TouchedHitCtx {
            hit: hit.as_mut_ptr(),
            nkeys: pmr.nkeys,
            status: SiftStatus::Ok,
            err: SiftErrBuf::default(),
        };
        let st = crate::status_of(
            &mut *err,
            sift_f2a_refresh_walk_touched(
                pm,
                src,
                lo,
                hi,
                ptr::from_mut(&mut ctx).cast::<c_void>(),
            ),
        );
        crate::try_status!(crate::status_of(
            err,
            crate::f2::cube::finish_cb_status(st, ctx.status, &ctx.err)
        ));
        for (o, &h) in hit.iter().enumerate() {
            if h {
                let mut kv = 0i64;
                crate::try_status!(crate::status_of(
                    err,
                    spm_key_of_res(pmr, o as u32, &mut kv)
                ));
                out.push(kv);
            }
        }
        out.sort_unstable();
        SiftStatus::Ok
    })
}
/* ---- Part retirement, swap preparation, and combined key planning ---- */
unsafe fn retire_parts(
    old: &SiftScopeMetaC,
    swap: &SiftScopePartSwapC,
    parts: *mut SiftScopePartMapEntryC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let nparts = {
            sift_f2a_phase_visit_refresh(6);
            old.hdr.nparts as usize
        };
        let mut ix: Vec<(u64, usize)> =
            (0..nparts).map(|p| ((*parts.add(p)).part_gen, p)).collect();
        sift_host::sort::sort_unstable_by_key(&mut ix[..], |&(g, _)| g);
        for &pgen in opt_slice(swap.old_gens, swap.nold as usize) {
            let Ok(mut pos) = ix.binary_search_by_key(&pgen, |&(g, _)| g) else {
                let msg = format!("scope refresh: part {pgen} is not in the summary");
                return set_err(err, SiftStatus::ErrInvariant, &msg);
            };
            while pos > 0 && ix[pos - 1].0 == pgen {
                pos -= 1;
            }
            while pos < ix.len() && ix[pos].0 == pgen {
                (*parts.add(ix[pos].1)).part_gen = 0;
                pos += 1;
            }
        }
        SiftStatus::Ok
    }
}
pub(super) unsafe fn prepare_part_swap(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut StringInfoDataC,
    stats: *mut sift_abi::HostScopeBuildStats,
    job: *mut crate::cube::abi::RustRefreshJob,
    retired_out: &mut Vec<SiftScopeGranRangeC>,
    proceed_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *proceed_out = false;
        let (oldr, swr) = {
            sift_f2a_phase_visit_refresh(7);
            (&*old, &*swap)
        };
        let cap_p = (oldr.hdr.nparts + swr.nadded + 1) as usize;
        let parts = palloc(cap_p * size_of::<SiftScopePartMapEntryC>(), false)
            .cast::<SiftScopePartMapEntryC>();
        let is_pa = (oldr.hdr.flags & SIFT_SMETA_PART_ALIGNED) != 0;
        let part_ids = if is_pa {
            palloc(cap_p * 8, true).cast::<u64>()
        } else {
            ptr::null_mut()
        };
        let part_phys_first = if is_pa {
            palloc(cap_p * 4, true).cast::<u32>()
        } else {
            ptr::null_mut()
        };
        let dirty_part_ids = if is_pa {
            palloc(((oldr.hdr.nparts + swr.nadded) as usize).max(1) * 8, false).cast::<u64>()
        } else {
            ptr::null_mut()
        };
        let mut ndirty_part_ids = 0u32;
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_v3_copy_parts(old, parts, part_ids, part_phys_first)
        ));
        crate::try_status!(retire_parts(&*(old), swr, parts, err));
        for p in 0..oldr.hdr.nparts {
            let pe = &*parts.add(p as usize);
            if pe.part_gen == 0 {
                let mut old_pe = SiftScopePartMapEntryC::default();
                crate::try_status!(crate::status_of(
                    err,
                    sift_f2a_scope_part_at(old, p, &mut old_pe)
                ));
                if old_pe.part_gen != 0 {
                    retired_out.push(SiftScopeGranRangeC {
                        lo: pe.base_granule_idx,
                        hi: pe.base_granule_idx + pe.ngranules,
                    });
                    if !part_ids.is_null() {
                        let pid = *part_ids.add(p as usize);
                        if pid != 0 {
                            *dirty_part_ids.add(ndirty_part_ids as usize) = pid;
                            ndirty_part_ids += 1;
                        }
                    }
                }
            }
        }
        sift_host::sort::sort_unstable_by_key(&mut retired_out[..], |r| r.lo);
        let (mut nparts, mut max_part_gen) = (oldr.hdr.nparts, oldr.hdr.max_part_gen);
        let mut total64 = oldr.hdr.total_granules;
        for add in opt_slice(swr.added, swr.nadded as usize) {
            if !part_ids.is_null() {
                *part_ids.add(nparts as usize) = add.part_id;
                if add.part_id != 0 {
                    *dirty_part_ids.add(ndirty_part_ids as usize) = add.part_id;
                    ndirty_part_ids += 1;
                }
            }
            if !part_phys_first.is_null() {
                *part_phys_first.add(nparts as usize) = add.phys_first;
            }
            *parts.add(nparts as usize) = SiftScopePartMapEntryC {
                part_gen: add.part_gen,
                base_granule_idx: total64 as u32,
                ngranules: add.ngranules,
            };
            nparts += 1;
            total64 += u64::from(add.ngranules);
            if add.part_gen > max_part_gen {
                max_part_gen = add.part_gen;
            }
        }
        if !dirty_part_ids.is_null() {
            ndirty_part_ids = sift_u64_sort_dedup(dirty_part_ids, ndirty_part_ids);
        }
        let mut live_granules = 0u64;
        for pe in opt_slice(parts, nparts as usize) {
            if pe.part_gen != 0 {
                live_granules += u64::from(pe.ngranules);
            }
        }
        if live_granules > u64::from(u32::MAX) {
            pfree(parts);
            pfree(part_ids);
            pfree(part_phys_first);
            pfree(dirty_part_ids);
            let msg = format!(
                "scope summary live granule count {live_granules} exceeds {} limit",
                u32::MAX
            );
            return set_err_hint(
                err,
                SiftStatus::ErrLimit,
                &msg,
                "Partition the table or reduce rows per scope summary.",
            );
        }
        if total64 > u64::from(u32::MAX) {
            let st = crate::status_of(
                err,
                sift_f2a_refresh_compact_rebuild(
                    old,
                    &*spec,
                    pm,
                    parts,
                    part_ids,
                    part_phys_first,
                    nparts,
                    src,
                    out,
                    stats,
                    c"part_compaction".as_ptr(),
                ),
            );
            pfree(parts);
            pfree(part_ids);
            pfree(part_phys_first);
            pfree(dirty_part_ids);
            return st;
        }
        sift_f2a_rjob_init_fields(
            &mut *job,
            old,
            &*spec,
            ptr::null_mut(),
            pm,
            ptr::null_mut(),
            0,
            parts,
            part_ids,
            part_phys_first,
            dirty_part_ids,
            ndirty_part_ids,
            nparts,
            total64 as u32,
            max_part_gen,
            oldr.hdr.total_granules as u32,
            total64 as u32,
            ptr::null(),
            0,
            swr.old_gens,
            swr.nold,
        );
        let st = crate::status_of(err, sift_rs_f2a_refresh_kept_init(job, &*spec));
        if st.is_ok() {
            *proceed_out = true;
        }
        st
    }
}
