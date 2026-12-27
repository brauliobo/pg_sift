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
    for p in 0..(nplans as usize) {
        // SAFETY: `p < nplans`.
        let pl = unsafe { &*plans.add(p) };
        for i in 0..(pl.nmask as usize) {
            // SAFETY: `i < pl.nmask`.
            let g = unsafe { *pl.mask.add(i) };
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
    spec: *const c_void,
    pm: *mut SiftScopePairMapC,
    dirty: *const SiftScopeDirtyC,
    ndirty: u32,
    src: *const c_void,
    out: *mut StringInfoDataC,
    stats: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut job: *mut c_void = ptr::null_mut();
    // SAFETY: records phase visit and allocates `SiftRefreshJob` inside `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_f2a_phase_visit_refresh(5);
        sift_f2a_rjob_alloc(&mut job, err)
    };
    crate::try_status!(st);
    let mut sinfo = MaybeUninit::<SiftRefreshSpecInfoC>::zeroed();
    // SAFETY: reads spec info and borrows `old`.
    let (sinfo, oldr) = unsafe {
        sift_f2a_refresh_spec_info_raw(spec.cast(), sinfo.as_mut_ptr());
        (sinfo.assume_init(), &*old)
    };
    let np = oldr.hdr.nparts;
    // SAFETY: allocates part arrays.
    let parts = unsafe {
        palloc(
            (np as usize).max(1) * size_of::<SiftScopePartMapEntryC>(),
            false,
        )
    }
    .cast::<SiftScopePartMapEntryC>();
    let is_pa = (oldr.hdr.flags & SIFT_SMETA_PART_ALIGNED) != 0;
    let part_ids = if is_pa {
        // SAFETY: allocates `part_ids`.
        unsafe { palloc((np as usize).max(1) * 8, true) }.cast::<u64>()
    } else {
        ptr::null_mut()
    };
    let part_phys_first = if is_pa {
        // SAFETY: allocates `part_phys_first`.
        unsafe { palloc((np as usize).max(1) * 4, true) }.cast::<u32>()
    } else {
        ptr::null_mut()
    };

    // SAFETY: copies part map from `old`.
    let mut status = unsafe {
        sift_rs_f2a_v3_copy_parts(old.cast::<c_void>(), parts, part_ids, part_phys_first, err)
    };
    if status.is_ok() {
        // SAFETY: initializes kept pool on `job`.
        status = unsafe { sift_rs_f2a_refresh_kept_init(job, spec, err) };
    }
    let mut hits: Vec<Vec<u32>> = vec![Vec::new(); (ndirty as usize).max(1)];
    if status.is_ok() {
        // SAFETY: finds granules hit by dirty members.
        status = unsafe {
            granules_hit(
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
            )
        };
    }
    let mut held: *mut u32 = ptr::null_mut();
    let mut held_off: *mut u32 = ptr::null_mut();
    if status.is_ok() {
        // SAFETY: merges held-member row-update granules into `hits`.
        status = unsafe {
            held_granules_hit(
                sinfo.held,
                dirty,
                ndirty,
                oldr.hdr.total_granules as u32,
                &mut hits,
                &mut held,
                &mut held_off,
                err,
            )
        };
    }

    // SAFETY: allocates plans array.
    let plans = unsafe {
        palloc(
            (ndirty as usize).max(1) * size_of::<SiftCubeKeyPlanC>(),
            true,
        )
    }
    .cast::<SiftCubeKeyPlanC>();
    // SAFETY: gets pointer to `job->sub_granules`.
    let sub_g_ptr = unsafe { sift_f2a_rjob_sub_granules_ptr(job.cast()) };
    let mut keys = Vec::with_capacity(ndirty as usize);
    if status.is_ok() {
        for (k, hit_k) in hits.iter().enumerate().take(ndirty as usize) {
            // SAFETY: `k < ndirty`.
            let dk = unsafe { dirty.add(k) };
            // SAFETY: `dk` is valid.
            keys.push(unsafe { (*dk).key });
            let (hk, nhk): (*const u32, u32) = if !held.is_null() {
                // SAFETY: `k < ndirty`.
                let (o0, o1) =
                    unsafe { (*held_off.add(k) as usize, *held_off.add(k + 1) as usize) };
                // SAFETY: `o0 <= o1`.
                (unsafe { held.add(o0).cast_const() }, (o1 - o0) as u32)
            } else {
                (ptr::null(), 0)
            };
            // SAFETY: plans dirty key `k`.
            status = unsafe {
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
                    err,
                )
            };
            if !status.is_ok() {
                break;
            }
        }
    }
    // SAFETY: frees `held` and `held_off`.
    unsafe {
        pfree(held.cast::<c_void>());
        pfree(held_off.cast::<c_void>());
    }

    let mut sub: *mut SiftScopePairMapC = ptr::null_mut();
    let mut pass: *mut u32 = ptr::null_mut();
    let mut npass = 0u32;
    if status.is_ok() {
        // SAFETY: builds subset pairmap for dirty keys.
        status = unsafe {
            key_pairs(
                pm,
                &keys,
                (sinfo.flags & SIFT_SMETA_MULTISET) != 0,
                &mut sub,
                err,
            )
        };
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
        // SAFETY: populates `job` fields and records changed members.
        unsafe {
            sift_f2a_rjob_init_fields(
                job.cast(),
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
        }
        // SAFETY: computes deduped changed member list on `job`.
        status = unsafe { sift_rs_f2a_refresh_job_changed(job, dirty, ndirty, err) };
    }
    if status.is_ok() {
        // SAFETY: runs refresh assembly.
        status = unsafe { sift_rs_f2a_refresh_run(job, src, out, stats, err) };
    }
    if status.is_ok() {
        // SAFETY: flushes optional SIFT_TESTING counters into `stats`.
        unsafe { sift_f2a_rjob_flush_stats(job.cast(), stats) };
    }

    // Cleanup
    let mut eb_c = SiftErrBuf::zeroed();
    let mut snap = MaybeUninit::<SiftRefreshJobSnapC>::zeroed();
    // SAFETY: cleans up `sub`, `pass`, plans, parts, changed, and `job`.
    unsafe {
        if !sub.is_null() {
            let _ = sift_rs_f2a_spm_free(sub, &mut eb_c);
        }
        pfree(pass.cast::<c_void>());
        sift_f2a_rjob_set_plans(job.cast(), plans, ndirty);
        let _ = sift_rs_f2a_refresh_free_plans(job, &mut eb_c);
        sift_f2a_rjob_get(job.cast(), snap.as_mut_ptr());
        let sn = snap.assume_init();
        pfree(parts.cast::<c_void>());
        pfree(part_ids.cast::<c_void>());
        pfree(part_phys_first.cast::<c_void>());
        pfree(sn.changed.cast::<c_void>());
        sift_f2a_rjob_free(job);
    }
    status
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
    // SAFETY: `arg` points to `TouchedHitCtx`.
    let c = unsafe { &mut *arg.cast::<TouchedHitCtx>() };
    if !c.status.is_ok() {
        return;
    }
    let mut it = crate::f2::cube::empty_owners();
    // SAFETY: queries owners of `m`.
    let st = unsafe { spm_owners_res(pm, m, &mut it, &mut c.err) };
    if !st.is_ok() {
        c.status = st;
        return;
    }
    let mut ord = 0u32;
    loop {
        let mut more = false;
        // SAFETY: advances iterator.
        let st = unsafe { spm_next_res(&mut it, &mut ord, &mut more, &mut c.err) };
        if !st.is_ok() {
            c.status = st;
            return;
        }
        if !more {
            break;
        }
        // SAFETY: `ord < c.nkeys`.
        unsafe { *c.hit.add(ord as usize) = true };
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
    // SAFETY: `pm` and `arg` are valid.
    let (pmr, c) = unsafe { (&*pm, &mut *arg.cast::<TouchedHitCtx>()) };
    if !c.status.is_ok() {
        return false;
    }
    if !has_mm {
        // SAFETY: marks every key hit.
        unsafe { ptr::write_bytes(c.hit, 1, c.nkeys as usize) };
        return false;
    }
    let mut i = 0u32;
    // SAFETY: finds lower bound of `lo_m`.
    let st = unsafe { spm_member_lower_bound_res(pmr, lo_m, &mut i, &mut c.err) };
    if !st.is_ok() {
        c.status = st;
        return false;
    }
    while i < pmr.nmembers {
        let mut span = SiftScopeMemberSpanC::default();
        // SAFETY: reads member span `i`.
        let st = unsafe { spm_member_at_res(pmr, i, &mut span, &mut c.err) };
        if !st.is_ok() {
            c.status = st;
            return false;
        }
        if span.id > hi_m {
            break;
        }
        for j in span.first..span.end {
            let mut ord = 0u32;
            // SAFETY: reads ordinal `j`.
            let st = unsafe { spm_ordinal_at_res(pmr, j, &mut ord, &mut c.err) };
            if !st.is_ok() {
                c.status = st;
                return false;
            }
            // SAFETY: `ord < c.nkeys`.
            unsafe { *c.hit.add(ord as usize) = true };
        }
        i += 1;
    }
    true
}

pub(super) unsafe fn keys_touched(
    pm: *const SiftScopePairMapC,
    src: *const c_void,
    lo: u32,
    hi: u32,
    out: &mut Vec<i64>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks if `pm->probe->lazy_keys`.
    let pmr = unsafe { &*pm };
    let mut lazy = false;
    if !pmr.probe.is_null() {
        let mut _ns = 0u32;
        let mut _rep = false;
        let mut _hm = false;
        let mut _fm = 0i64;
        let mut _hlb = false;
        let mut _hlm = false;
        let mut _hrh = false;
        // SAFETY: reads probe metadata.
        unsafe {
            crate::f2::cube::abi::sift_f2a_probe_meta(
                pmr.probe, &mut _ns, &mut _rep, &mut _hm, &mut lazy, &mut _fm, &mut _hlb,
                &mut _hlm, &mut _hrh,
            );
        }
    }
    if lazy {
        let mut n = 0u32;
        let mut ptr_k: *mut i64 = ptr::null_mut();
        // SAFETY: runs lazy-keys touched walk.
        let st = unsafe { sift_rs_f2a_pck2_keys_touched(pm, src, lo, hi, &mut n, &mut ptr_k, err) };
        if st.is_ok() && n > 0 && !ptr_k.is_null() {
            // SAFETY: copies touched keys.
            out.extend_from_slice(unsafe { core::slice::from_raw_parts(ptr_k, n as usize) });
        }
        // SAFETY: frees PG array.
        unsafe { pfree(ptr_k.cast::<c_void>()) };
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
    // SAFETY: walks `[lo, hi)` granules via `sift_pck2_walk_touched`.
    let st = unsafe {
        sift_f2a_refresh_walk_touched(
            pm,
            src,
            lo,
            hi,
            ptr::from_mut(&mut ctx).cast::<c_void>(),
            err,
        )
    };
    // SAFETY: checks walk and callback status.
    crate::try_status!(unsafe { crate::f2::cube::finish_cb_status(st, ctx.status, &ctx.err, err) });
    for (o, &h) in hit.iter().enumerate() {
        if h {
            let mut kv = 0i64;
            // SAFETY: reads key `o`.
            crate::try_status!(unsafe { spm_key_of_res(pmr, o as u32, &mut kv, err) });
            out.push(kv);
        }
    }
    out.sort_unstable();
    SiftStatus::Ok
}

/* ---- Part retirement, swap preparation, and combined key planning ---- */

unsafe fn retire_parts(
    old: *const SiftScopeMetaC,
    swap: &SiftScopePartSwapC,
    parts: *mut SiftScopePartMapEntryC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows `old`.
    let nparts = unsafe {
        sift_f2a_phase_visit_refresh(6);
        (*old).hdr.nparts as usize
    };
    let mut ix: Vec<(u64, usize)> = (0..nparts)
        // SAFETY: `p < nparts`.
        .map(|p| (unsafe { (*parts.add(p)).part_gen }, p))
        .collect();
    ix.sort_unstable_by_key(|&(g, _)| g);
    for i in 0..(swap.nold as usize) {
        // SAFETY: `i < swap.nold`.
        let pgen = unsafe { *swap.old_gens.add(i) };
        let Ok(mut pos) = ix.binary_search_by_key(&pgen, |&(g, _)| g) else {
            let msg = format!("scope refresh: part {pgen} is not in the summary");
            return set_err(err, SiftStatus::ErrInvariant, &msg);
        };
        while pos > 0 && ix[pos - 1].0 == pgen {
            pos -= 1;
        }
        while pos < ix.len() && ix[pos].0 == pgen {
            // SAFETY: `ix[pos].1 < nparts`.
            unsafe { (*parts.add(ix[pos].1)).part_gen = 0 };
            pos += 1;
        }
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn prepare_part_swap(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    pm: *mut SiftScopePairMapC,
    swap: *const SiftScopePartSwapC,
    src: *const c_void,
    out: *mut StringInfoDataC,
    stats: *mut c_void,
    job: *mut c_void,
    retired_out: &mut Vec<SiftScopeGranRangeC>,
    proceed_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *proceed_out = false;
    // SAFETY: records phase visit and borrows `old`, `swap`.
    let (oldr, swr) = unsafe {
        sift_f2a_phase_visit_refresh(7);
        (&*old, &*swap)
    };
    let cap_p = (oldr.hdr.nparts + swr.nadded + 1) as usize;
    // SAFETY: allocates part arrays.
    let parts = unsafe { palloc(cap_p * size_of::<SiftScopePartMapEntryC>(), false) }
        .cast::<SiftScopePartMapEntryC>();
    let is_pa = (oldr.hdr.flags & SIFT_SMETA_PART_ALIGNED) != 0;
    let part_ids = if is_pa {
        // SAFETY: allocates `part_ids`.
        unsafe { palloc(cap_p * 8, true) }.cast::<u64>()
    } else {
        ptr::null_mut()
    };
    let part_phys_first = if is_pa {
        // SAFETY: allocates `part_phys_first`.
        unsafe { palloc(cap_p * 4, true) }.cast::<u32>()
    } else {
        ptr::null_mut()
    };
    let dirty_part_ids = if is_pa {
        // SAFETY: allocates `dirty_part_ids`.
        unsafe { palloc(((oldr.hdr.nparts + swr.nadded) as usize).max(1) * 8, false) }.cast::<u64>()
    } else {
        ptr::null_mut()
    };
    let mut ndirty_part_ids = 0u32;

    // SAFETY: copies part map from `old`.
    crate::try_status!(unsafe {
        sift_rs_f2a_v3_copy_parts(old.cast::<c_void>(), parts, part_ids, part_phys_first, err)
    });
    // SAFETY: retires parts named in `swap`.
    crate::try_status!(unsafe { retire_parts(old, swr, parts, err) });
    for p in 0..oldr.hdr.nparts {
        // SAFETY: `p < oldr.hdr.nparts`.
        let pe = unsafe { &*parts.add(p as usize) };
        if pe.part_gen == 0 {
            let mut old_pe = SiftScopePartMapEntryC::default();
            // SAFETY: reads original part `p`.
            crate::try_status!(unsafe {
                sift_f2a_scope_part_at(old.cast::<c_void>(), p, &mut old_pe, err)
            });
            if old_pe.part_gen != 0 {
                retired_out.push(SiftScopeGranRangeC {
                    lo: pe.base_granule_idx,
                    hi: pe.base_granule_idx + pe.ngranules,
                });
                if !part_ids.is_null() {
                    // SAFETY: `p < oldr.hdr.nparts`.
                    let pid = unsafe { *part_ids.add(p as usize) };
                    if pid != 0 {
                        // SAFETY: `ndirty_part_ids < oldr.hdr.nparts + swr.nadded`.
                        unsafe { *dirty_part_ids.add(ndirty_part_ids as usize) = pid };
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
    for i in 0..(swr.nadded as usize) {
        // SAFETY: `i < swr.nadded`.
        let add = unsafe { &*swr.added.add(i) };
        if !part_ids.is_null() {
            // SAFETY: `nparts < cap_p`.
            unsafe { *part_ids.add(nparts as usize) = add.part_id };
            if add.part_id != 0 {
                // SAFETY: `ndirty_part_ids < oldr.hdr.nparts + swr.nadded`.
                unsafe { *dirty_part_ids.add(ndirty_part_ids as usize) = add.part_id };
                ndirty_part_ids += 1;
            }
        }
        if !part_phys_first.is_null() {
            // SAFETY: `nparts < cap_p`.
            unsafe { *part_phys_first.add(nparts as usize) = add.phys_first };
        }
        // SAFETY: `nparts < cap_p`.
        unsafe {
            *parts.add(nparts as usize) = SiftScopePartMapEntryC {
                part_gen: add.part_gen,
                base_granule_idx: total64 as u32,
                ngranules: add.ngranules,
            };
        }
        nparts += 1;
        total64 += u64::from(add.ngranules);
        if add.part_gen > max_part_gen {
            max_part_gen = add.part_gen;
        }
    }
    if !dirty_part_ids.is_null() {
        // SAFETY: sorts and deduplicates `dirty_part_ids`.
        ndirty_part_ids = unsafe { sift_u64_sort_dedup(dirty_part_ids, ndirty_part_ids) };
    }

    let mut live_granules = 0u64;
    for i in 0..(nparts as usize) {
        // SAFETY: `i < nparts`.
        let pe = unsafe { &*parts.add(i) };
        if pe.part_gen != 0 {
            live_granules += u64::from(pe.ngranules);
        }
    }
    if live_granules > u64::from(u32::MAX) {
        // SAFETY: frees allocated arrays before returning limit error.
        unsafe {
            pfree(parts.cast::<c_void>());
            pfree(part_ids.cast::<c_void>());
            pfree(part_phys_first.cast::<c_void>());
            pfree(dirty_part_ids.cast::<c_void>());
        }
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
        // SAFETY: runs compact full rebuild when granule ordinal space overflows 32 bits.
        let st = unsafe {
            sift_f2a_refresh_compact_rebuild(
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
            )
        };
        // SAFETY: frees part swap arrays.
        unsafe {
            pfree(parts.cast::<c_void>());
            pfree(part_ids.cast::<c_void>());
            pfree(part_phys_first.cast::<c_void>());
            pfree(dirty_part_ids.cast::<c_void>());
        }
        return st;
    }

    // SAFETY: initializes `job` with prepared part arrays and kept pool.
    unsafe {
        sift_f2a_rjob_init_fields(
            job.cast(),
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
    }
    // SAFETY: initializes kept pool.
    let st = unsafe { sift_rs_f2a_refresh_kept_init(job, spec, err) };
    if st.is_ok() {
        *proceed_out = true;
    }
    st
}
