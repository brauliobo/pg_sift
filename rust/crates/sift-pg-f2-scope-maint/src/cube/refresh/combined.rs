use super::dirty::{keys_touched, pass_list, prepare_part_swap};
use super::*;
use crate::cube::object::root_at;
use crate::cube::views::PartMap;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
unsafe fn plan_combined_key(
    old: &SiftScopeMetaC,
    spec: &crate::cube::abi::SiftScopeBuildSpecC,
    pm: &SiftScopePairMapC,
    r: Option<&SiftScopeL2RootC>,
    mut r_ord: u32,
    key: i64,
    takes_new: bool,
    d: Option<&SiftScopeDirtyC>,
    h: Option<&[u32]>,
    held: &[u32],
    src: &crate::cube::abi::SiftScopeGranSourceC,
    retired: &[SiftScopeGranRangeC],
    pr: &mut SiftCubeKeyPlanC,

    job: &mut crate::cube::abi::RustRefreshJob<'_>,
    planned_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *planned_out = false;
        let oldr = old;
        let meas_only = (oldr.hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
        let mut key_old = old;
        pr.key = key;
        if let Some(r) = r {
            if !oldr.delta_overlay.is_null() {
                key_old = resolve_old_key(old, key, &mut pr.old_root, &mut r_ord, &mut pr.from_overlay)?
                    .ok_or_else(|| sift_host::SiftError::invariant("scope refresh: missing previous key"))?;
            } else {
                pr.old_root = *r;
            }
        }
        pr.old = if r.is_some() { &pr.old_root } else { ptr::null() };
        pr.old_ord = if r.is_some() { r_ord } else { u32::MAX };
        let l1c = if r.is_some() { pr.old_root.l1_count } else { 0 };
        pr.dirty_node = palloc((l1c as usize).max(1), true).cast::<bool>();
        if meas_only && r.is_some() {
            pr.dirty_refs = palloc((l1c as usize).max(1) * 8, true).cast::<u64>();
        }
        if meas_only
            && r.is_some()
            && retired.is_empty()
            && !held.is_empty()
            && let Some(d) = d
        {
            let mut took = false;
            sift_rs_f2a_scope_take_rows(key_old, spec, pm, d, src, held, h.unwrap_or_default(), pr, job, &mut took)?;
            if took {
                *planned_out = true;
                return Ok(());
            }
        }
        let mut any = false;
        if r.is_some() && (!retired.is_empty() || d.is_some()) {
            let dirty_node_s = sift_pg_base::guard::opt_slice_mut(pr.dirty_node, (l1c) as usize);
            for i in 0..l1c {
                let (nd, hits_node) = load_node_and_hits(key_old, pr.old_root.l1_first + i, d)?;
                let mut nt = 0u32;
                if !retired.is_empty() || h.is_some_and(|s| !s.is_empty()) {
                    let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
                    let mut _nr = 0u32;
                    sift_rs_f2a_scope_node_refs(key_old, &nd, refs.as_mut_ptr(), &mut _nr)?;
                    for (q, r) in refs.iter().enumerate().take(usize::from(nd.nrefs)) {
                        let g = r.global_granule_idx;
                        if in_ranges(retired, g) || h.is_some_and(|s| s.binary_search(&g).is_ok()) {
                            if meas_only {
                                sift_pg_base::guard::opt_slice_mut(pr.dirty_refs, (l1c) as usize)[i as usize] |=
                                    1u64 << q;
                            }
                            nt += 1;
                        }
                    }
                }
                if nt > 0 || (!meas_only && hits_node) {
                    any = true;
                    if !meas_only || nt == u32::from(nd.nrefs) {
                        dirty_node_s[i as usize] = true;
                        if !pr.dirty_refs.is_null() {
                            pr.dirty_refs.add(i as usize).write(0);
                        }
                    }
                }
            }
        }
        if !any && !takes_new && d.is_none() {
            pfree(pr.dirty_refs);
            pfree(pr.dirty_node);
            *pr = sift_pg_base::zero::FromZeros::new_zeroed();
            return Ok(());
        }
        sift_rs_f2a_plan_drops_ex(key_old, spec, pm, d, src, retired, pr, job)?;
        let mut kept = Vec::with_capacity(pr.ndrop as usize);
        for &g in opt_slice(pr.drop, pr.ndrop as usize) {
            if !in_ranges(retired, g) {
                kept.push(g);
            }
        }
        let mask_v = match h {
            Some(hs) if !hs.is_empty() => union_sorted(&kept, hs),
            _ => kept,
        };
        pr.mask = palloc(mask_v.len().max(1) * 4, false).cast::<u32>();
        sift_pg_base::guard::write_slice(pr.mask, mask_v.as_ref());
        pr.nmask = mask_v.len() as u32;
        *planned_out = true;
        Ok(())
    }
}
unsafe fn finish_part_swap_job(
    job: &mut crate::cube::abi::RustRefreshJob<'_>,
    old: &SiftScopeMetaC,
    spec: &crate::cube::abi::SiftScopeBuildSpecC,
    pm: &SiftScopePairMapC,
    keys: &[i64],
    src: &crate::cube::abi::SiftScopeGranSourceC,
    mut stats: Option<&mut crate::cube::abi::direct_orch::BuildStats>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut sinfo: SiftRefreshSpecInfoC = FromZeros::new_zeroed();
        sift_f2a_refresh_spec_info_raw(spec, &mut sinfo);
        let nkeys = keys.len() as u32;
        let (mut pass, mut npass) = (ptr::null_mut(), 0u32);
        let mut status = PairSubset::select(job.pairs, keys, (sinfo.flags & SIFT_SMETA_MULTISET) != 0)
            .map(|sub| job.sub = Some(sub));
        if status.is_ok() {
            status = pass_list(
                job.total_granules,
                job.all_lo,
                job.all_hi,
                opt_slice(job.plans, nkeys as usize),
                &mut pass,
                &mut npass,
            );
        }
        let mut rebuild = false;
        if status.is_ok() {
            job.pass = pass;
            job.npass = npass;
            let mut live = 0u64;
            for pe in opt_slice(job.parts, job.nparts as usize) {
                if pe.part_gen != 0 {
                    live += u64::from(pe.ngranules);
                }
            }
            let cost_granules = if job.nchanged == 0 && sinfo.remapped_compaction {
                u64::from(job.all_hi - job.all_lo)
            } else {
                u64::from(npass)
            };
            if crate::f2::cube::part_contrib::sift_refresh_all_parts_dirty(&*job) {
                status = sift_f2a_refresh_rebuild_cost(spec, keys, nkeys, cost_granules, live, &mut rebuild);
            }
            if status.is_ok() {
                let reason = if rebuild {
                    Some(c"rebuild_cost")
                } else {
                    let plans = sift_pg_base::guard::opt_slice(job.plans, nkeys as usize);
                    let total_mask: u64 = plans.iter().map(|plan| u64::from(plan.nmask)).sum();
                    rebuild = sinfo.has_defer_rebuild && sinfo.mem_budget > 0 && total_mask > sinfo.mem_budget / 4;
                    rebuild.then_some(c"refresh_budget")
                };
                if let Some(reason) = reason {
                    status = sift_f2a_refresh_compact_rebuild(
                        old,
                        spec,
                        pm,
                        PartMap::from_raw(job.parts, job.part_ids, job.nparts),
                        sift_pg_base::guard::some_slice(job.part_phys_first, job.nparts as usize),
                        src,
                        stats,
                        reason,
                    );
                } else {
                    status = sift_rs_f2a_refresh_run(job, src, stats.as_deref_mut());
                    if status.is_ok() {
                        sift_f2a_rjob_flush_stats(job, stats);
                    }
                }
            }
        }

        pfree(pass);

        let _ = sift_rs_f2a_refresh_free_plans(job);
        pfree(job.parts);
        pfree(job.part_ids);
        pfree(job.part_phys_first);
        pfree(job.dirty_part_ids);
        pfree(job.changed);
        if status.is_ok() && !rebuild && sinfo.has_dirty_keys_out {
            let pg_keys = palloc(keys.len().max(1) * 8, false).cast::<i64>();
            sift_pg_base::guard::write_slice(pg_keys, keys.as_ref());
            sift_f2a_refresh_set_dirty_out(spec, pg_keys, nkeys);
        }
        status
    }
}
pub(crate) unsafe fn sift_rs_f2a_scope_refresh_parts(
    old: &SiftScopeMetaC,
    spec: &crate::cube::abi::SiftScopeBuildSpecC,
    pm: &SiftScopePairMapC,
    swap: &SiftScopePartSwapC,
    src: &crate::cube::abi::SiftScopeGranSourceC,
    stats: *mut sift_abi::HostScopeBuildStats,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut retired = Vec::new();
        let job = &mut RustRefreshJob::new(old, spec, pm);
        let mut proceed = false;
        prepare_part_swap(
            old,
            spec,
            pm,
            swap,
            src,
            stats.cast::<crate::cube::abi::direct_orch::BuildStats>().as_mut(),
            job,
            &mut retired,
            &mut proceed,
        )?;
        if !proceed {
            return Ok(());
        };
        let oldr = old;
        let mut touched = Vec::new();
        let mut status = keys_touched(pm, src, job.all_lo, job.all_hi, &mut touched);
        let cap =
            if retired.is_empty() { touched.len().max(1) } else { ((oldr.hdr.nkeys as usize) + touched.len()).max(1) };
        let plans = palloc(cap * size_of::<SiftCubeKeyPlanC>(), true).cast::<SiftCubeKeyPlanC>();
        let mut keys = Vec::with_capacity(cap);
        if status.is_ok() {
            let mut plan_one = |old_root: Option<&SiftScopeL2RootC>,
                                r_ord: u32,
                                key: i64,
                                takes_new: bool|
             -> Result<(), sift_host::SiftError> {
                let mut planned = false;
                plan_combined_key(
                    old,
                    spec,
                    pm,
                    old_root,
                    r_ord,
                    key,
                    takes_new,
                    None,
                    None,
                    &[],
                    src,
                    &retired,
                    &mut *plans.add(keys.len()),
                    job,
                    &mut planned,
                )?;
                if planned {
                    keys.push(key);
                }
                Ok(())
            };
            if retired.is_empty() {
                for &tk in &touched {
                    status = sift_rs_f2a_scope_l2_find_ord(old, tk).and_then(|found| {
                        let ord = found.as_ref().map_or(u32::MAX, |f| f.0);
                        let root = found.as_ref().map(|f| &f.1);
                        plan_one(root, ord, tk, true)
                    });
                    if status.is_err() {
                        break;
                    }
                }
            } else {
                let mut ik = 0u32;
                let mut t_rest = touched.as_slice();
                loop {
                    let has_old = ik < oldr.hdr.nkeys;
                    if !has_old && t_rest.is_empty() {
                        break;
                    }
                    let mut peek = SiftScopeL2RootC::default();
                    if has_old {
                        status = root_at(old, ik).map(|root| peek = root);
                        if status.is_err() {
                            break;
                        }
                    }
                    let r_ord = ik;
                    let take_old = has_old && t_rest.first().is_none_or(|&t0| peek.scope_key <= t0);
                    let key = if take_old { peek.scope_key } else { t_rest[0] };
                    let takes_new = t_rest.first() == Some(&key);
                    if takes_new {
                        t_rest = &t_rest[1..];
                    }
                    if take_old {
                        ik += 1;
                    }
                    let root_p = take_old.then_some(&peek);
                    status = plan_one(root_p, r_ord, key, takes_new);
                    if status.is_err() {
                        break;
                    }
                }
            }
        }
        if status.is_ok() {
            job.plans = plans;
            job.nplans = keys.len() as u32;
            status = finish_part_swap_job(
                job,
                old,
                spec,
                pm,
                &keys,
                src,
                stats.cast::<crate::cube::abi::direct_orch::BuildStats>().as_mut(),
            );
        }

        status
    }
}
pub(crate) unsafe fn sift_rs_f2a_scope_refresh_combined(
    old: &SiftScopeMetaC,
    spec: &crate::cube::abi::SiftScopeBuildSpecC,
    pm: &SiftScopePairMapC,
    swap: &SiftScopePartSwapC,
    dirty: &[SiftScopeDirtyC],
    src: &crate::cube::abi::SiftScopeGranSourceC,
    stats: *mut sift_abi::HostScopeBuildStats,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ndirty = dirty.len() as u32;
        let mut retired = Vec::new();
        let job = &mut RustRefreshJob::new(old, spec, pm);
        let mut proceed = false;
        prepare_part_swap(
            old,
            spec,
            pm,
            swap,
            src,
            stats.cast::<crate::cube::abi::direct_orch::BuildStats>().as_mut(),
            job,
            &mut retired,
            &mut proceed,
        )?;
        if !proceed {
            return Ok(());
        };
        let mut sinfo: SiftRefreshSpecInfoC = FromZeros::new_zeroed();
        let (sinfo, oldr) = {
            sift_f2a_refresh_spec_info_raw(spec, &mut sinfo);
            (sinfo, old)
        };
        let mut hits: Vec<Vec<u32>> = vec![Vec::new(); (ndirty as usize).max(1)];
        let mut status = granules_hit(
            old,
            PartMap::from_raw(job.parts, job.part_ids, oldr.hdr.nparts),
            dirty,
            ndirty,
            src,
            (sinfo.flags & SIFT_SMETA_CODED_MEM) != 0,
            &mut hits,
        );
        let held = sinfo.held.cast::<SiftScopeRowHitsC>().as_ref();
        let mut touched = Vec::new();
        if status.is_ok() {
            status = keys_touched(pm, src, job.all_lo, job.all_hi, &mut touched);
        }
        let cap = ((oldr.hdr.nkeys as usize) + touched.len() + (ndirty as usize)).max(1);
        let plans = palloc(cap * size_of::<SiftCubeKeyPlanC>(), true).cast::<SiftCubeKeyPlanC>();
        let mut keys = Vec::with_capacity(cap);
        if status.is_ok() {
            let (mut ik, mut id) = (0u32, 0u32);
            let mut t_rest = touched.as_slice();
            loop {
                let has_old = ik < oldr.hdr.nkeys;
                let has_new = !t_rest.is_empty();
                let has_dirty = id < ndirty;
                if !has_old && !has_new && !has_dirty {
                    break;
                }
                let mut peek = SiftScopeL2RootC::default();
                if has_old {
                    status = root_at(old, ik).map(|root| peek = root);
                    if status.is_err() {
                        break;
                    }
                }
                let mut key = if has_old {
                    peek.scope_key
                } else if has_new {
                    t_rest[0]
                } else {
                    dirty[id as usize].key
                };
                if let Some(&tk) = t_rest.first()
                    && tk < key
                {
                    key = tk;
                }
                if has_dirty {
                    let dk = dirty[id as usize].key;
                    if dk < key {
                        key = dk;
                    }
                }
                let r_ord = ik;
                let take_old = has_old && peek.scope_key == key;
                if take_old {
                    ik += 1;
                }
                let takes_new = t_rest.first() == Some(&key);
                if takes_new {
                    t_rest = &t_rest[1..];
                }
                let take_dirty = has_dirty && dirty[id as usize].key == key;
                let d_ptr = take_dirty.then(|| &dirty[id as usize]);
                let hk =
                    d_ptr.map(|dk| held_granules_hit(held, dk, job.all_lo, &mut hits[id as usize])).unwrap_or_default();
                let h_opt = take_dirty.then(|| hits[id as usize].as_slice());
                let mut planned = false;
                status = plan_combined_key(
                    old,
                    spec,
                    pm,
                    take_old.then_some(&peek),
                    r_ord,
                    key,
                    takes_new,
                    d_ptr,
                    h_opt,
                    &hk,
                    src,
                    &retired,
                    &mut *plans.add(keys.len()),
                    job,
                    &mut planned,
                );
                if status.is_err() {
                    break;
                }
                if planned {
                    keys.push(key);
                }
                if take_dirty {
                    id += 1;
                }
            }
        }

        if status.is_ok() {
            status = sift_rs_f2a_refresh_job_changed(job, dirty);
        }
        if status.is_ok() {
            job.plans = plans;
            job.nplans = keys.len() as u32;
            status = finish_part_swap_job(
                job,
                old,
                spec,
                pm,
                &keys,
                src,
                stats.cast::<crate::cube::abi::direct_orch::BuildStats>().as_mut(),
            );
        }

        status
    }
}
