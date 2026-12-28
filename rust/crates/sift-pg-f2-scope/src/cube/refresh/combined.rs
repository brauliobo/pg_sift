use super::dirty::{PreparePartSwapArgs, keys_touched, pass_list, prepare_part_swap};
use super::*;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
struct PlanCombinedKeyArgs<'a0, 'a1, 'a2, 'a3> {
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *const SiftScopePairMapC,
    r: *const SiftScopeL2RootC,
    r_ord: u32,
    key: i64,
    takes_new: bool,
    d: *const SiftScopeDirtyC,
    h: Option<&'a0 [u32]>,
    held: *const u32,
    nheld: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    retired: &'a1 [SiftScopeGranRangeC],
    p: *mut SiftCubeKeyPlanC,
    sub_granules: *mut u64,
    job: *mut crate::cube::abi::RustRefreshJob,
    planned_out: &'a2 mut bool,
    err: &'a3 mut SiftErrBuf,
}
unsafe fn plan_combined_key(
    PlanCombinedKeyArgs {
        old,
        spec,
        pm,
        mut r,
        mut r_ord,
        key,
        takes_new,
        d,
        h,
        held,
        nheld,
        src,
        retired,
        p,
        sub_granules,
        job,
        planned_out,
        err,
    }: PlanCombinedKeyArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *planned_out = false;
        let (oldr, pr) = (&*old, &mut *p);
        let meas_only = (oldr.hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
        let mut key_old = old;
        pr.key = key;
        if !r.is_null() {
            if !oldr.delta_overlay.is_null() {
                crate::try_status!(resolve_old_key(
                    old,
                    key,
                    &mut pr.old_root,
                    &mut r_ord,
                    &mut pr.from_overlay,
                    &mut key_old,
                    err,
                ));
                r = &pr.old_root;
            } else {
                pr.old_root = *r;
            }
        }
        pr.old = if !r.is_null() {
            &pr.old_root
        } else {
            ptr::null()
        };
        pr.old_ord = if !r.is_null() { r_ord } else { u32::MAX };
        let l1c = if !r.is_null() {
            pr.old_root.l1_count
        } else {
            0
        };
        pr.dirty_node = palloc((l1c as usize).max(1), true).cast::<bool>();
        if meas_only && !r.is_null() {
            pr.dirty_refs = palloc((l1c as usize).max(1) * 8, true).cast::<u64>();
        }
        if meas_only && !r.is_null() && !d.is_null() && retired.is_empty() && nheld > 0 {
            let mut took = false;
            let (hg, hn) = match h {
                Some(s) => (s.as_ptr(), s.len() as u32),
                None => (ptr::null(), 0),
            };
            crate::try_status!(sift_rs_f2a_scope_take_rows(SiftRsF2aScopeTakeRowsArgs {
                old: key_old,
                spec,
                pm,
                d: &*d,
                src,
                taken: held,
                ntaken: nheld,
                live: hg,
                nlive: hn,
                p,
                job,
                ok_out: &mut took,
                err
            }));
            if took {
                *planned_out = true;
                return SiftStatus::Ok;
            }
        }
        let mut any = false;
        if !r.is_null() && (!retired.is_empty() || !d.is_null()) {
            for i in 0..l1c {
                let (nd, hits_node) =
                    match load_node_and_hits(key_old, pr.old_root.l1_first + i, d, err) {
                        Ok(v) => v,
                        Err(st) => return st,
                    };
                let mut nt = 0u32;
                if !retired.is_empty() || h.is_some_and(|s| !s.is_empty()) {
                    let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
                    let mut _nr = 0u32;
                    crate::try_status!(sift_rs_f2a_scope_node_refs(
                        key_old,
                        &nd,
                        refs.as_mut_ptr(),
                        &mut _nr,
                        err
                    ));
                    for (q, r) in refs.iter().enumerate().take(usize::from(nd.nrefs)) {
                        let g = r.global_granule_idx;
                        if in_ranges(retired, g) || h.is_some_and(|s| s.binary_search(&g).is_ok()) {
                            if meas_only {
                                *pr.dirty_refs.add(i as usize) |= 1u64 << q;
                            }
                            nt += 1;
                        }
                    }
                }
                if nt > 0 || (!meas_only && hits_node) {
                    any = true;
                    if !meas_only || nt == u32::from(nd.nrefs) {
                        *pr.dirty_node.add(i as usize) = true;
                        if !pr.dirty_refs.is_null() {
                            *pr.dirty_refs.add(i as usize) = 0;
                        }
                    }
                }
            }
        }
        if !any && !takes_new && d.is_null() {
            pfree(pr.dirty_refs);
            pfree(pr.dirty_node);
            ptr::write_bytes(p, 0, 1);
            return SiftStatus::Ok;
        }
        crate::try_status!(sift_rs_f2a_plan_drops_ex(SiftRsF2aPlanDropsExArgs {
            old: key_old,
            spec,
            pm,
            dirty: d,
            src,
            retired: retired.as_ptr(),
            nretired: retired.len() as u32,
            p,
            sub_granules,
            job,
            err
        }));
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
        SiftStatus::Ok
    }
}
struct FinishPartSwapJobArgs<'a0, 'a1, 'a2> {
    job: *mut crate::cube::abi::RustRefreshJob,
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    swap: &'a0 SiftScopePartSwapC,
    plans: *mut SiftCubeKeyPlanC,
    keys: &'a1 [i64],
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut StringInfoDataC,
    stats: *mut sift_abi::HostScopeBuildStats,
    err: &'a2 mut SiftErrBuf,
}
unsafe fn finish_part_swap_job(
    FinishPartSwapJobArgs {
        job,
        old,
        spec,
        pm,
        swap,
        plans,
        keys,
        src,
        out,
        stats,
        err,
    }: FinishPartSwapJobArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let mut snap: SiftRefreshJobSnapC = FromZeros::new_zeroed();
        let mut sinfo: SiftRefreshSpecInfoC = FromZeros::new_zeroed();
        let (snap, sinfo) = {
            sift_f2a_rjob_get(&*job, &raw mut snap);
            sift_f2a_refresh_spec_info_raw(&*spec, &raw mut sinfo);
            (snap, sinfo)
        };
        let nkeys = keys.len() as u32;
        let (mut sub, mut pass, mut npass) = (ptr::null_mut(), ptr::null_mut(), 0u32);
        let mut status = key_pairs(
            pm,
            keys,
            (sinfo.flags & SIFT_SMETA_MULTISET) != 0,
            &mut sub,
            err,
        );
        if status.is_ok() {
            status = pass_list(
                snap.total_granules,
                snap.all_lo,
                snap.all_hi,
                opt_slice(plans, nkeys as usize),
                &mut pass,
                &mut npass,
                err,
            );
        }
        let mut rebuild = false;
        if status.is_ok() {
            sift_f2a_rjob_init_fields(SiftF2aRjobInitFieldsArgs {
                job: &mut *job,
                old,
                spec: &*spec,
                sub,
                pairs: pm,
                plans,
                nplans: nkeys,
                parts: snap.parts,
                part_ids: snap.part_ids,
                part_phys_first: snap.part_phys_first,
                dirty_part_ids: snap.dirty_part_ids,
                ndirty_part_ids: snap.ndirty_part_ids,
                nparts: snap.nparts,
                total_granules: snap.total_granules,
                max_part_gen: snap.max_part_gen,
                all_lo: snap.all_lo,
                all_hi: snap.all_hi,
                pass,
                npass,
                retired_gens: swap.old_gens,
                nretired_gens: swap.nold,
            });
            let mut live = 0u64;
            for pe in opt_slice(snap.parts, snap.nparts as usize) {
                if pe.part_gen != 0 {
                    live += u64::from(pe.ngranules);
                }
            }
            let cost_granules = if snap.nchanged == 0 && sinfo.remapped_compaction {
                u64::from(snap.all_hi - snap.all_lo)
            } else {
                u64::from(npass)
            };
            if crate::f2::cube::part_contrib::sift_refresh_all_parts_dirty(&*job) {
                status = sift_f2a_refresh_rebuild_cost(
                    spec,
                    keys.as_ptr(),
                    nkeys,
                    cost_granules,
                    live,
                    &mut rebuild,
                    err,
                );
            }
            if status.is_ok() {
                if rebuild {
                    status = sift_f2a_refresh_compact_rebuild(
                        old,
                        &*spec,
                        pm,
                        snap.parts,
                        snap.part_ids,
                        snap.part_phys_first,
                        SiftF2aRefreshCompactRebuildArgs::new(
                            snap.nparts,
                            src,
                            out,
                            stats,
                            c"rebuild_cost".as_ptr(),
                            err,
                        ),
                    );
                } else {
                    let mut total_mask = 0u64;
                    for p in 0..(nkeys as usize) {
                        total_mask += u64::from((*plans.add(p)).nmask);
                    }
                    if sinfo.has_defer_rebuild
                        && sinfo.mem_budget > 0
                        && total_mask > sinfo.mem_budget / 4
                    {
                        rebuild = true;
                        status = sift_f2a_refresh_compact_rebuild(
                            old,
                            &*spec,
                            pm,
                            snap.parts,
                            snap.part_ids,
                            snap.part_phys_first,
                            SiftF2aRefreshCompactRebuildArgs::new(
                                snap.nparts,
                                src,
                                out,
                                stats,
                                c"refresh_budget".as_ptr(),
                                err,
                            ),
                        );
                    } else {
                        status = sift_rs_f2a_refresh_run(job, src, out, stats, err);
                        if status.is_ok() {
                            sift_f2a_rjob_flush_stats(job, stats);
                        }
                    }
                }
            }
        }
        let mut eb_c = SiftErrBuf::default();
        if !sub.is_null() {
            let _ = sift_rs_f2a_spm_free(sub, &mut eb_c);
        }
        pfree(pass);
        sift_f2a_rjob_set_plans(&mut *job, plans, nkeys);
        let _ = sift_rs_f2a_refresh_free_plans(job, &mut eb_c);
        pfree(snap.parts);
        pfree(snap.part_ids);
        pfree(snap.part_phys_first);
        pfree(snap.dirty_part_ids);
        pfree(snap.changed);
        if status.is_ok() && !rebuild && sinfo.has_dirty_keys_out {
            let pg_keys = palloc(keys.len().max(1) * 8, false).cast::<i64>();
            sift_pg_base::guard::write_slice(pg_keys, keys.as_ref());
            sift_f2a_refresh_set_dirty_out(&*spec, pg_keys, nkeys);
        }
        status
    }
}
struct AllocAndPrepareSwapArgs<'a0, 'a1> {
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut StringInfoDataC,
    stats: *mut sift_abi::HostScopeBuildStats,
    retired: &'a0 mut Vec<SiftScopeGranRangeC>,
    err: &'a1 mut SiftErrBuf,
}
unsafe fn alloc_and_prepare_swap(
    AllocAndPrepareSwapArgs {
        old,
        spec,
        pm,
        swap,
        src,
        out,
        stats,
        retired,
        err,
    }: AllocAndPrepareSwapArgs<'_, '_>,
) -> Result<Option<*mut crate::cube::abi::RustRefreshJob>, SiftStatus> {
    unsafe {
        let mut job = ptr::null_mut();
        crate::check_status(sift_f2a_rjob_alloc(&mut job, err))?;
        let mut proceed = false;
        let st = prepare_part_swap(PreparePartSwapArgs {
            old,
            spec,
            pm,
            swap,
            src,
            out,
            stats,
            job,
            retired_out: retired,
            proceed_out: &mut proceed,
            err,
        });
        if !st.is_ok() {
            sift_f2a_rjob_free(job);
            return Err(st);
        }
        if !proceed {
            sift_f2a_rjob_free(job);
            return Ok(None);
        }
        Ok(Some(job))
    }
}
pub(crate) struct SiftRsF2aScopeRefreshPartsArgs {
    pub(crate) stats: *mut sift_abi::HostScopeBuildStats,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f2a_scope_refresh_parts(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut StringInfoDataC,
    SiftRsF2aScopeRefreshPartsArgs { stats, err }: SiftRsF2aScopeRefreshPartsArgs,
) -> SiftStatus {
    unsafe {
        let mut retired = Vec::new();
        let job = match alloc_and_prepare_swap(AllocAndPrepareSwapArgs {
            old,
            spec,
            pm,
            swap,
            src,
            out,
            stats,
            retired: &mut retired,
            err: &mut *err,
        }) {
            Ok(Some(j)) => j,
            Ok(None) => return SiftStatus::Ok,
            Err(st) => return st,
        };
        let mut snap: SiftRefreshJobSnapC = FromZeros::new_zeroed();
        let (snap, oldr, sub_g_ptr) = {
            sift_f2a_rjob_get(&*job, &raw mut snap);
            (snap, &*old, sift_f2a_rjob_sub_granules_ptr(job))
        };
        let mut touched = Vec::new();
        let mut status = keys_touched(pm, src, snap.all_lo, snap.all_hi, &mut touched, err);
        let cap = if retired.is_empty() {
            touched.len().max(1)
        } else {
            ((oldr.hdr.nkeys as usize) + touched.len()).max(1)
        };
        let plans = palloc(cap * size_of::<SiftCubeKeyPlanC>(), true).cast::<SiftCubeKeyPlanC>();
        let mut keys = Vec::with_capacity(cap);
        if status.is_ok() {
            let mut plan_one = |old_root: *const SiftScopeL2RootC,
                                r_ord: u32,
                                key: i64,
                                takes_new: bool|
             -> SiftStatus {
                let mut planned = false;
                let st = plan_combined_key(PlanCombinedKeyArgs {
                    old,
                    spec,
                    pm,
                    r: old_root,
                    r_ord,
                    key,
                    takes_new,
                    d: ptr::null(),
                    h: None,
                    held: ptr::null(),
                    nheld: 0,
                    src,
                    retired: &retired,
                    p: plans.add(keys.len()),
                    sub_granules: sub_g_ptr,
                    job,
                    planned_out: &mut planned,
                    err: &mut *err,
                });
                if st.is_ok() && planned {
                    keys.push(key);
                }
                st
            };
            if retired.is_empty() {
                for &tk in &touched {
                    let mut rbuf = SiftScopeL2RootC::default();
                    let mut r_ord = u32::MAX;
                    let mut found_p = ptr::null();
                    status = sift_rs_f2a_scope_l2_find_ord(
                        &*old,
                        tk,
                        &mut rbuf,
                        &mut r_ord,
                        &mut found_p,
                        err,
                    );
                    if !status.is_ok() {
                        break;
                    }
                    let root_p = if !found_p.is_null() {
                        &rbuf as *const SiftScopeL2RootC
                    } else {
                        ptr::null()
                    };
                    status = plan_one(root_p, r_ord, tk, true);
                    if !status.is_ok() {
                        break;
                    }
                }
            } else {
                let (mut ik, mut it) = (0u32, 0usize);
                while ik < oldr.hdr.nkeys || it < touched.len() {
                    let mut peek = SiftScopeL2RootC::default();
                    let has_old = ik < oldr.hdr.nkeys;
                    if has_old {
                        status = scope_root_at(old, ik, &mut peek, err);
                        if !status.is_ok() {
                            break;
                        }
                    }
                    let r_ord = ik;
                    let take_old =
                        has_old && (it == touched.len() || peek.scope_key <= touched[it]);
                    let key = if take_old {
                        peek.scope_key
                    } else {
                        touched[it]
                    };
                    let takes_new = it < touched.len() && touched[it] == key;
                    if takes_new {
                        it += 1;
                    }
                    if take_old {
                        ik += 1;
                    }
                    let root_p = if take_old {
                        &peek as *const SiftScopeL2RootC
                    } else {
                        ptr::null()
                    };
                    status = plan_one(root_p, r_ord, key, takes_new);
                    if !status.is_ok() {
                        break;
                    }
                }
            }
        }
        complete_swap(CompleteSwapArgs {
            status,
            job,
            old,
            spec,
            pm,
            swap,
            plans,
            keys: &keys,
            src,
            out,
            stats,
            err: &mut *err,
        })
    }
}
pub(crate) struct SiftRsF2aScopeRefreshCombinedArgs<'a0> {
    pub(crate) old: *const SiftScopeMetaC,
    pub(crate) spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pub(crate) pm: *mut SiftScopePairMapC,
    pub(crate) swap: *const SiftScopePartSwapC,
    pub(crate) dirty: *const SiftScopeDirtyC,
    pub(crate) ndirty: u32,
    pub(crate) src: *const crate::cube::abi::SiftScopeGranSourceC,
    pub(crate) out: *mut StringInfoDataC,
    pub(crate) stats: *mut sift_abi::HostScopeBuildStats,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f2a_scope_refresh_combined(
    SiftRsF2aScopeRefreshCombinedArgs {
        old,
        spec,
        pm,
        swap,
        dirty,
        ndirty,
        src,
        out,
        stats,
        err,
    }: SiftRsF2aScopeRefreshCombinedArgs<'_>,
) -> SiftStatus {
    unsafe {
        let mut retired = Vec::new();
        let job = match alloc_and_prepare_swap(AllocAndPrepareSwapArgs {
            old,
            spec,
            pm,
            swap,
            src,
            out,
            stats,
            retired: &mut retired,
            err,
        }) {
            Ok(Some(j)) => j,
            Ok(None) => return SiftStatus::Ok,
            Err(st) => return st,
        };
        let mut snap: SiftRefreshJobSnapC = FromZeros::new_zeroed();
        let mut sinfo: SiftRefreshSpecInfoC = FromZeros::new_zeroed();
        let (snap, sinfo, oldr, sub_g_ptr) = {
            sift_f2a_rjob_get(&*job, &raw mut snap);
            sift_f2a_refresh_spec_info_raw(&*spec, &raw mut sinfo);
            (snap, sinfo, &*old, sift_f2a_rjob_sub_granules_ptr(job))
        };
        let mut hits: Vec<Vec<u32>> = vec![Vec::new(); (ndirty as usize).max(1)];
        let mut status = granules_hit(crate::cube::refresh::GranulesHitArgs {
            old: &*old,
            parts: snap.parts,
            part_ids: snap.part_ids,
            nparts: oldr.hdr.nparts,
            dirty,
            ndirty,
            src,
            coded: (sinfo.flags & SIFT_SMETA_CODED_MEM) != 0,
            hits: &mut hits,
            err,
        });
        let (mut held, mut held_off) = (ptr::null_mut(), ptr::null_mut());
        if status.is_ok() {
            status = held_granules_hit(crate::cube::refresh::HeldGranulesHitArgs {
                spec_held: sinfo.held.cast(),
                dirty,
                ndirty,
                below: snap.all_lo,
                hits: &mut hits,
                held_out: &mut held,
                off_out: &mut held_off,
                err,
            });
        }
        let mut touched = Vec::new();
        if status.is_ok() {
            status = keys_touched(pm, src, snap.all_lo, snap.all_hi, &mut touched, err);
        }
        let cap = ((oldr.hdr.nkeys as usize) + touched.len() + (ndirty as usize)).max(1);
        let plans = palloc(cap * size_of::<SiftCubeKeyPlanC>(), true).cast::<SiftCubeKeyPlanC>();
        let mut keys = Vec::with_capacity(cap);
        if status.is_ok() {
            let (mut ik, mut it, mut id) = (0u32, 0usize, 0u32);
            while ik < oldr.hdr.nkeys || it < touched.len() || id < ndirty {
                let has_old = ik < oldr.hdr.nkeys;
                let has_new = it < touched.len();
                let has_dirty = id < ndirty;
                let mut peek = SiftScopeL2RootC::default();
                if has_old {
                    status = scope_root_at(old, ik, &mut peek, err);
                    if !status.is_ok() {
                        break;
                    }
                }
                let mut key = if has_old {
                    peek.scope_key
                } else if has_new {
                    touched[it]
                } else {
                    (*dirty.add(id as usize)).key
                };
                if has_new && touched[it] < key {
                    key = touched[it];
                }
                if has_dirty {
                    let dk = (*dirty.add(id as usize)).key;
                    if dk < key {
                        key = dk;
                    }
                }
                let r_ord = ik;
                let take_old = has_old && peek.scope_key == key;
                if take_old {
                    ik += 1;
                }
                let takes_new = has_new && touched[it] == key;
                if takes_new {
                    it += 1;
                }
                let take_dirty = has_dirty && (*dirty.add(id as usize)).key == key;
                let d_ptr = if take_dirty {
                    dirty.add(id as usize)
                } else {
                    ptr::null()
                };
                let h_opt = if take_dirty {
                    Some(hits[id as usize].as_slice())
                } else {
                    None
                };
                let (hk, nhk): (*const u32, u32) = if take_dirty && !held.is_null() {
                    let (o0, o1) = (
                        *held_off.add(id as usize) as usize,
                        *held_off.add((id + 1) as usize) as usize,
                    );
                    (held.add(o0).cast_const(), (o1 - o0) as u32)
                } else {
                    (ptr::null(), 0)
                };
                let mut planned = false;
                status = plan_combined_key(PlanCombinedKeyArgs {
                    old,
                    spec,
                    pm,
                    r: if take_old { &peek } else { ptr::null() },
                    r_ord,
                    key,
                    takes_new,
                    d: d_ptr,
                    h: h_opt,
                    held: hk,
                    nheld: nhk,
                    src,
                    retired: &retired,
                    p: plans.add(keys.len()),
                    sub_granules: sub_g_ptr,
                    job,
                    planned_out: &mut planned,
                    err,
                });
                if !status.is_ok() {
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
        pfree(held);
        pfree(held_off);
        if status.is_ok() {
            status = sift_rs_f2a_refresh_job_changed(&mut *job, dirty, ndirty, err);
        }
        complete_swap(CompleteSwapArgs {
            status,
            job,
            old,
            spec,
            pm,
            swap,
            plans,
            keys: &keys,
            src,
            out,
            stats,
            err,
        })
    }
}
struct CompleteSwapArgs<'a0, 'a1> {
    status: SiftStatus,
    job: *mut crate::cube::abi::RustRefreshJob,
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    plans: *mut SiftCubeKeyPlanC,
    keys: &'a0 [i64],
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut StringInfoDataC,
    stats: *mut sift_abi::HostScopeBuildStats,
    err: &'a1 mut SiftErrBuf,
}
unsafe fn complete_swap(
    CompleteSwapArgs {
        mut status,
        job,
        old,
        spec,
        pm,
        swap,
        plans,
        keys,
        src,
        out,
        stats,
        err,
    }: CompleteSwapArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        if status.is_ok() {
            status = finish_part_swap_job(FinishPartSwapJobArgs {
                job,
                old,
                spec,
                pm,
                swap: &*(swap),
                plans,
                keys,
                src,
                out,
                stats,
                err,
            });
        }
        sift_f2a_rjob_free(job);
        status
    }
}
