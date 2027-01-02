use super::*;
use crate::cube::object::part_at;
use crate::cube::pairmap::for_each_owner_key;
use crate::cube::views::PartMap;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use std::collections::HashSet;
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
        let all_sl = sift_pg_base::guard::opt_slice_mut(all, count as usize);
        let mut n = 0usize;
        for (w, &v_init) in bits.iter().enumerate() {
            let mut v = v_init;
            while v != 0 {
                all_sl[n] = (w as u32) * 64 + v.trailing_zeros();
                n += 1;
                v &= v - 1;
            }
        }
        *pass_out = all;
        *npass_out = count;
        Ok(())
    }
}

pub(in crate::cube) fn sift_rs_f2a_scope_refresh_dirty(
    old: &SiftScopeMetaC,
    spec: &crate::cube::abi::SiftScopeBuildSpecC,
    pm: &SiftScopePairMapC,
    dirty: &[SiftScopeDirtyC],
    src: &crate::cube::abi::SiftScopeGranSourceC,
    mut stats: Option<&mut crate::cube::abi::direct_orch::BuildStats>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ndirty = dirty.len() as u32;
        sift_f2a_phase_visit_refresh(5);
        let job = &mut RustRefreshJob::new(old, spec, pm);
        let mut sinfo: SiftRefreshSpecInfoC = FromZeros::new_zeroed();
        let (sinfo, oldr) = {
            sift_f2a_refresh_spec_info_raw(spec, &mut sinfo);
            (sinfo, old)
        };
        let np = oldr.hdr.nparts;
        let parts =
            palloc((np as usize).max(1) * size_of::<SiftScopePartMapEntryC>(), false).cast::<SiftScopePartMapEntryC>();
        let is_pa = (oldr.hdr.flags & SIFT_SMETA_PART_ALIGNED) != 0;
        let part_ids = if is_pa { palloc((np as usize).max(1) * 8, true).cast::<u64>() } else { ptr::null_mut() };
        let part_phys_first =
            if is_pa { palloc((np as usize).max(1) * 4, true).cast::<u32>() } else { ptr::null_mut() };
        let mut status = sift_rs_f2a_v3_copy_parts(
            old,
            sift_pg_base::guard::opt_slice_mut(parts, np as usize),
            (!part_ids.is_null()).then(|| sift_pg_base::guard::opt_slice_mut(part_ids, np as usize)),
            (!part_phys_first.is_null()).then(|| sift_pg_base::guard::opt_slice_mut(part_phys_first, np as usize)),
        );
        if status.is_ok() {
            status = sift_rs_f2a_refresh_kept_init(job, &*spec);
        }
        let mut hits: Vec<Vec<u32>> = vec![Vec::new(); (ndirty as usize).max(1)];
        if status.is_ok() {
            status = granules_hit(
                old,
                PartMap::from_raw(parts, part_ids, np),
                dirty,
                ndirty,
                src,
                (sinfo.flags & SIFT_SMETA_CODED_MEM) != 0,
                &mut hits,
            );
        }
        let held = sinfo.held.cast::<SiftScopeRowHitsC>().as_ref();
        let plans = palloc((ndirty as usize).max(1) * size_of::<SiftCubeKeyPlanC>(), true).cast::<SiftCubeKeyPlanC>();

        let mut keys = Vec::with_capacity(ndirty as usize);
        if status.is_ok() {
            let plans_sl = sift_pg_base::guard::opt_slice_mut(plans, ndirty as usize);
            for (k, hit_k) in hits.iter_mut().enumerate().take(ndirty as usize) {
                let dk = &dirty[k];
                keys.push((*dk).key);
                let hk = held_granules_hit(held, dk, oldr.hdr.total_granules as u32, hit_k);
                status = plan_dirty_key(old, spec, pm, dk, src, hit_k, &hk, &mut plans_sl[k], job);
                if !status.is_ok() {
                    break;
                }
            }
        }

        let (mut pass, mut npass) = (ptr::null_mut(), 0u32);
        if status.is_ok() {
            status = PairSubset::select(job.pairs, &keys, (sinfo.flags & SIFT_SMETA_MULTISET) != 0)
                .map(|sub| job.sub = Some(sub));
        }
        if status.is_ok() {
            status = pass_list(
                oldr.hdr.total_granules as u32,
                0,
                0,
                opt_slice(plans, ndirty as usize),
                &mut pass,
                &mut npass,
            );
        }
        if status.is_ok() {
            job.plans = plans;
            job.nplans = ndirty;
            job.parts = parts;
            job.part_ids = part_ids;
            job.part_phys_first = part_phys_first;
            job.nparts = np;
            job.total_granules = oldr.hdr.total_granules as u32;
            job.max_part_gen = oldr.hdr.max_part_gen;
            job.pass = pass;
            job.npass = npass;
            status = sift_rs_f2a_refresh_job_changed(job, dirty);
        }
        if status.is_ok() {
            status = sift_rs_f2a_refresh_run(job, src, stats.as_deref_mut());
        }
        if status.is_ok() {
            sift_f2a_rjob_flush_stats(job, stats);
        }

        pfree(pass);
        job.plans = plans;
        job.nplans = ndirty;
        status = status.and(sift_rs_f2a_refresh_free_plans(job));

        pfree(parts);
        pfree(part_ids);
        pfree(part_phys_first);
        pfree(job.changed);

        status
    }
}
/* ---- Touched-key discovery for part swaps ---- */
pub(super) fn keys_touched(
    pm: &SiftScopePairMapC,
    src: &crate::cube::abi::SiftScopeGranSourceC,
    lo: u32,
    hi: u32,
    out: &mut Vec<i64>,
) -> Result<(), sift_host::SiftError> {
    let pmr = pm;
    if crate::f2::cube::abi::probe_of(pm).is_some_and(|pr| pr.lazy_keys) {
        let mut keys = HashSet::with_capacity(64);
        src.visit_members(pm, lo..hi, &mut |member| {
            for_each_owner_key(pm, member, |key| {
                keys.insert(key);
                Ok(())
            })
        })?;
        out.extend(keys);
        out.sort_unstable();
        return Ok(());
    }
    if pmr.nkeys == 0 || lo >= hi {
        return Ok(());
    }
    let mut hit = vec![false; pmr.nkeys as usize];
    src.visit_members(pm, lo..hi, &mut |member| {
        let mut owners = crate::f2::cube::empty_owners();
        spm_owners_res(pm, member, &mut owners)?;
        loop {
            let (mut ord, mut more) = (0u32, false);
            spm_next_res(&mut owners, &mut ord, &mut more)?;
            if !more {
                return Ok(());
            }
            hit[ord as usize] = true;
        }
    })?;
    for (o, &h) in hit.iter().enumerate() {
        if h {
            let mut kv = 0i64;
            spm_key_of_res(pmr, o as u32, &mut kv)?;
            out.push(kv);
        }
    }
    out.sort_unstable();
    Ok(())
}
/* ---- Part retirement, swap preparation, and combined key planning ---- */
fn retire_parts(swap: &SiftScopePartSwapC, parts: &mut [SiftScopePartMapEntryC]) -> Result<(), sift_host::SiftError> {
    sift_f2a_phase_visit_refresh(6);
    let mut ix: Vec<_> = parts.iter().enumerate().map(|(i, p)| (p.part_gen, i)).collect();
    sift_host::sort::sort_unstable_by_key(&mut ix[..], |&(g, _)| g);
    let old_gens = unsafe { opt_slice(swap.old_gens, swap.nold as usize) };
    for &pgen in old_gens {
        let pos = ix.partition_point(|&(g, _)| g < pgen);
        if pos == ix.len() || ix[pos].0 != pgen {
            let msg = format!("scope refresh: part {pgen} is not in the summary");
            return Err(crate::err_of(SiftStatus::ErrInvariant, &msg));
        }
        for &(_, idx) in ix[pos..].iter().take_while(|&&(g, _)| g == pgen) {
            parts[idx].part_gen = 0;
        }
    }
    Ok(())
}
pub(super) fn prepare_part_swap(
    job: &mut RustRefreshJob<'_>,
    swap: &SiftScopePartSwapC,
    src: &crate::cube::abi::SiftScopeGranSourceC,
    stats: Option<&mut crate::cube::abi::direct_orch::BuildStats>,
) -> Result<Option<Vec<SiftScopeGranRangeC>>, sift_host::SiftError> {
    unsafe {
        let (old, spec, pm) = (job.old, job.spec, job.pairs);
        let mut retired_out = Vec::new();
        let (oldr, swr) = {
            sift_f2a_phase_visit_refresh(7);
            (old, &*swap)
        };
        let cap_p = (oldr.hdr.nparts + swr.nadded + 1) as usize;
        let parts = palloc(cap_p * size_of::<SiftScopePartMapEntryC>(), false).cast::<SiftScopePartMapEntryC>();
        let is_pa = (oldr.hdr.flags & SIFT_SMETA_PART_ALIGNED) != 0;
        let part_ids = if is_pa { palloc(cap_p * 8, true).cast::<u64>() } else { ptr::null_mut() };
        let part_phys_first = if is_pa { palloc(cap_p * 4, true).cast::<u32>() } else { ptr::null_mut() };
        let dirty_cap = ((oldr.hdr.nparts + swr.nadded) as usize).max(1);
        let dirty_part_ids = if is_pa { palloc(dirty_cap * 8, false).cast::<u64>() } else { ptr::null_mut() };
        let mut ndirty_part_ids = 0u32;
        sift_rs_f2a_v3_copy_parts(
            old,
            sift_pg_base::guard::opt_slice_mut(parts, oldr.hdr.nparts as usize),
            (!part_ids.is_null()).then(|| sift_pg_base::guard::opt_slice_mut(part_ids, oldr.hdr.nparts as usize)),
            (!part_phys_first.is_null())
                .then(|| sift_pg_base::guard::opt_slice_mut(part_phys_first, oldr.hdr.nparts as usize)),
        )?;
        retire_parts(swr, sift_pg_base::guard::opt_slice_mut(parts, oldr.hdr.nparts as usize))?;
        let parts_mut = sift_pg_base::guard::opt_slice_mut(parts, cap_p);
        let part_ids_mut = if is_pa { sift_pg_base::guard::opt_slice_mut(part_ids, cap_p) } else { &mut [] };
        let part_phys_mut = if is_pa { sift_pg_base::guard::opt_slice_mut(part_phys_first, cap_p) } else { &mut [] };
        let dirty_ids_mut = if is_pa { sift_pg_base::guard::opt_slice_mut(dirty_part_ids, dirty_cap) } else { &mut [] };
        for p in 0..oldr.hdr.nparts {
            let pe = &parts_mut[p as usize];
            if pe.part_gen == 0 {
                let old_pe = part_at(old, p)?;
                if old_pe.part_gen != 0 {
                    retired_out
                        .push(SiftScopeGranRangeC { lo: pe.base_granule_idx, hi: pe.base_granule_idx + pe.ngranules });
                    if !part_ids_mut.is_empty() {
                        let pid = part_ids_mut[p as usize];
                        if pid != 0 {
                            dirty_ids_mut[ndirty_part_ids as usize] = pid;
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
            if !part_ids_mut.is_empty() {
                part_ids_mut[nparts as usize] = add.part_id;
                if add.part_id != 0 {
                    dirty_ids_mut[ndirty_part_ids as usize] = add.part_id;
                    ndirty_part_ids += 1;
                }
            }
            if !part_phys_mut.is_empty() {
                part_phys_mut[nparts as usize] = add.phys_first;
            }
            parts_mut[nparts as usize] = SiftScopePartMapEntryC {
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
            ndirty_part_ids =
                sift_u64_sort_dedup(sift_pg_base::guard::opt_slice_mut(dirty_part_ids, ndirty_part_ids as usize))
                    as u32;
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
            let msg = format!("scope summary live granule count {live_granules} exceeds {} limit", u32::MAX);
            return Err(crate::err_of_hint(
                SiftStatus::ErrLimit,
                &msg,
                "Partition the table or reduce rows per scope summary.",
            ));
        }
        if total64 > u64::from(u32::MAX) {
            let st = sift_f2a_refresh_compact_rebuild(
                old,
                spec,
                pm,
                PartMap::from_raw(parts, part_ids, nparts),
                sift_pg_base::guard::some_slice(part_phys_first, nparts as usize),
                src,
                stats,
                c"part_compaction",
            );
            pfree(parts);
            pfree(part_ids);
            pfree(part_phys_first);
            pfree(dirty_part_ids);
            return st.map(|()| None);
        }
        job.parts = parts;
        job.part_ids = part_ids;
        job.part_phys_first = part_phys_first;
        job.dirty_part_ids = dirty_part_ids;
        job.ndirty_part_ids = ndirty_part_ids;
        job.nparts = nparts;
        job.total_granules = total64 as u32;
        job.max_part_gen = max_part_gen;
        job.all_lo = oldr.hdr.total_granules as u32;
        job.all_hi = total64 as u32;
        job.retired_gens = swr.old_gens;
        job.nretired_gens = swr.nold;
        sift_rs_f2a_refresh_kept_init(job, spec)?;
        Ok(Some(retired_out))
    }
}
