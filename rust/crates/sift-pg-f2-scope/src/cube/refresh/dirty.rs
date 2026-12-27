use super::*;

pub(super) fn pass_list(
    total_granules: u32,
    all_lo: u32,
    all_hi: u32,
    plans: *const SiftCubeKeyPlanC,
    nplans: u32,
    pass_out: &mut *mut u32,
    npass_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let nwords = (u64::from(total_granules).div_ceil(64) as usize).max(1);
    let mut bits = vec![0u64; nwords];
    for pl in unsafe { sift_pg_base::guard::opt_slice(plans, nplans as usize) } {
        for &g in unsafe { sift_pg_base::guard::opt_slice(pl.mask, pl.nmask as usize) } {
            if g >= total_granules {
                let msg = format!("scope refresh: granule {g} out of {total_granules}");
                return set_err(err, SiftStatus::ErrInvariant, &msg);
            }
            bits[(g >> 6) as usize] |= 1u64 << (g & 63);
        }
    }
    for g in all_lo..all_hi {
        bits[(g >> 6) as usize] |= 1u64 << (g & 63);
    }
    let count: u32 = bits.iter().map(|w| w.count_ones()).sum();
    // SAFETY: allocates PG-owned pass list.
    let all = unsafe { palloc((count as usize).max(1) * 4, false) }.cast::<u32>();
    let mut n = 0usize;
    for (w, &v_init) in bits.iter().enumerate() {
        let mut v = v_init;
        while v != 0 {
            let g = (w as u32) * 64 + v.trailing_zeros();
            // SAFETY: `n < count`.
            unsafe { *all.add(n) = g };
            n += 1;
            v &= v - 1;
        }
    }
    *pass_out = all;
    *npass_out = count;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_refresh_dirty`.
///
/// # Safety
/// All required pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2a_scope_refresh_dirty(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    dirty: *const SiftScopeDirtyC,
    ndirty: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut StringInfoDataC,
    stats: *mut sift_abi::HostScopeBuildStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut job = ptr::null_mut();
        let st = {
            sift_f2a_phase_visit_refresh(5);
            sift_f2a_rjob_alloc(&mut job, err)
        };
        crate::try_status!(st);
        let mut sinfo = MaybeUninit::<SiftRefreshSpecInfoC>::zeroed();
        let (sinfo, oldr) = {
            sift_f2a_refresh_spec_info_raw(spec, sinfo.as_mut_ptr());
            (sinfo.assume_init(), &*old)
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

        let mut status = sift_rs_f2a_v3_copy_parts(old, parts, part_ids, part_phys_first, err);
        if status.is_ok() {
            status = sift_rs_f2a_refresh_kept_init(job, spec, err);
        }
        let mut hits: Vec<Vec<u32>> = vec![Vec::new(); (ndirty as usize).max(1)];
        if status.is_ok() {
            status = granules_hit(
                old,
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
        let mut held = ptr::null_mut();
        let mut held_off = ptr::null_mut();
        if status.is_ok() {
            status = held_granules_hit(
                sinfo.held,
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
                status = plan_dirty_key(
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
                    err,
                );
                if !status.is_ok() {
                    break;
                }
            }
        }

        pfree(held);
        pfree(held_off);

        let mut sub = ptr::null_mut();
        let mut pass = ptr::null_mut();
        let mut npass = 0u32;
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
            status = pass_list(
                oldr.hdr.total_granules as u32,
                0,
                0,
                plans,
                ndirty,
                &mut pass,
                &mut npass,
                err,
            );
        }
        if status.is_ok() {
            sift_f2a_rjob_init_fields(
                job,
                old,
                spec,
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

            status = sift_rs_f2a_refresh_job_changed(job, dirty, ndirty, err);
        }
        if status.is_ok() {
            status = sift_rs_f2a_refresh_run(job, src, out, stats, err);
        }
        if status.is_ok() {
            sift_f2a_rjob_flush_stats(job, stats);
        }

        // Cleanup
        let mut eb_c = SiftErrBuf::zeroed();
        let mut snap = MaybeUninit::<SiftRefreshJobSnapC>::zeroed();

        if !sub.is_null() {
            let _ = sift_rs_f2a_spm_free(sub, &mut eb_c);
        }
        pfree(pass);
        sift_f2a_rjob_set_plans(job, plans, ndirty);
        let _ = sift_rs_f2a_refresh_free_plans(job, &mut eb_c);
        sift_f2a_rjob_get(job, snap.as_mut_ptr());
        let sn = snap.assume_init();
        pfree(parts);
        pfree(part_ids);
        pfree(part_phys_first);
        pfree(sn.changed);
        sift_f2a_rjob_free(job);

        status
    }
}

/* ---- Touched-key discovery for part swaps ---- */

struct TouchedHitCtx {
    hit: *mut bool,
    nkeys: u32,
    status: SiftStatus,
    err: SiftErrBuf,
}

/// Callback invoked by `sift_pck2_walk_touched` for a single member.
///
/// # Safety
/// `pm` and `arg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2a_refresh_touched_member(
    pm: *const SiftScopePairMapC,
    m: i64,
    arg: *mut c_void,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let c = &mut *arg.cast::<TouchedHitCtx>();
        if !c.status.is_ok() {
            return;
        }
        let mut it = crate::f2::cube::empty_owners();
        let st = spm_owners_res(pm, m, &mut it, &mut c.err);
        if !st.is_ok() {
            c.status = st;
            return;
        }
        let mut ord = 0u32;
        loop {
            let mut more = false;
            let st = spm_next_res(&mut it, &mut ord, &mut more, &mut c.err);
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

/// Fallback callback invoked by `sift_pck2_walk_touched` for a member range.
///
/// # Safety
/// `pm` and `arg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2a_refresh_touched_fallback(
    pm: *const SiftScopePairMapC,
    has_mm: bool,
    lo_m: i64,
    hi_m: i64,
    arg: *mut c_void,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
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
        let st = spm_member_lower_bound_res(pmr, lo_m, &mut i, &mut c.err);
        if !st.is_ok() {
            c.status = st;
            return false;
        }
        while i < pmr.nmembers {
            let mut span = SiftScopeMemberSpanC::default();
            let st = spm_member_at_res(pmr, i, &mut span, &mut c.err);
            if !st.is_ok() {
                c.status = st;
                return false;
            }
            if span.id > hi_m {
                break;
            }
            for j in span.first..span.end {
                let mut ord = 0u32;
                let st = spm_ordinal_at_res(pmr, j, &mut ord, &mut c.err);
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pmr = &*pm;
        let mut lazy = false;
        if !pmr.probe.is_null() {
            let mut _ns = 0u32;
            let mut _rep = false;
            let mut _hm = false;
            let mut _fm = 0i64;
            let mut _hlb = false;
            let mut _hlm = false;
            let mut _hrh = false;

            crate::f2::cube::abi::sift_f2a_probe_meta(
                pmr.probe, &mut _ns, &mut _rep, &mut _hm, &mut lazy, &mut _fm, &mut _hlb,
                &mut _hlm, &mut _hrh,
            );
        }
        if lazy {
            let mut n = 0u32;
            let mut ptr_k = ptr::null_mut();
            let st = sift_rs_f2a_pck2_keys_touched(pm, src, lo, hi, &mut n, &mut ptr_k, err);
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
            err: SiftErrBuf::zeroed(),
        };
        let st = sift_f2a_refresh_walk_touched(
            pm,
            src,
            lo,
            hi,
            ptr::from_mut(&mut ctx).cast::<c_void>(),
            err,
        );
        crate::try_status!(crate::f2::cube::finish_cb_status(
            st, ctx.status, &ctx.err, err
        ));
        for (o, &h) in hit.iter().enumerate() {
            if h {
                let mut kv = 0i64;
                crate::try_status!(spm_key_of_res(pmr, o as u32, &mut kv, err));
                out.push(kv);
            }
        }
        out.sort_unstable();
        SiftStatus::Ok
    }
}

/* ---- Part retirement, swap preparation, and combined key planning ---- */

unsafe fn retire_parts(
    old: &SiftScopeMetaC,
    swap: &SiftScopePartSwapC,
    parts: *mut SiftScopePartMapEntryC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nparts = {
            sift_f2a_phase_visit_refresh(6);
            old.hdr.nparts as usize
        };
        let mut ix: Vec<(u64, usize)> =
            (0..nparts).map(|p| ((*parts.add(p)).part_gen, p)).collect();
        ix.sort_unstable_by_key(|&(g, _)| g);
        for &pgen in sift_pg_base::guard::opt_slice(swap.old_gens, swap.nold as usize) {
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

#[allow(clippy::too_many_arguments)]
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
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

        crate::try_status!(sift_rs_f2a_v3_copy_parts(
            old,
            parts,
            part_ids,
            part_phys_first,
            err
        ));
        crate::try_status!(retire_parts(&*(old), swr, parts, err));
        for p in 0..oldr.hdr.nparts {
            let pe = &*parts.add(p as usize);
            if pe.part_gen == 0 {
                let mut old_pe = SiftScopePartMapEntryC::default();
                crate::try_status!(sift_f2a_scope_part_at(old, p, &mut old_pe, err));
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
        retired_out.sort_unstable_by_key(|r| r.lo);

        let mut nparts = oldr.hdr.nparts;
        let mut max_part_gen = oldr.hdr.max_part_gen;
        let mut total64 = oldr.hdr.total_granules;
        for add in sift_pg_base::guard::opt_slice(swr.added, swr.nadded as usize) {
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
        for pe in sift_pg_base::guard::opt_slice(parts, nparts as usize) {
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
            let st = sift_f2a_refresh_compact_rebuild(
                old,
                spec,
                pm,
                parts,
                part_ids,
                part_phys_first,
                nparts,
                src,
                out,
                stats,
                c"part_compaction".as_ptr(),
                err,
            );

            pfree(parts);
            pfree(part_ids);
            pfree(part_phys_first);
            pfree(dirty_part_ids);

            return st;
        }

        sift_f2a_rjob_init_fields(
            job,
            old,
            spec,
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

        let st = sift_rs_f2a_refresh_kept_init(job, spec, err);
        if st.is_ok() {
            *proceed_out = true;
        }
        st
    }
}
