use super::*;

/// FFI entrypoint for `sift_refresh_run`.
///
/// # Safety
/// `job` and `src` must be valid; `out` and `stats` may be null.
pub unsafe fn sift_rs_f2a_refresh_run(
    job: *mut c_void,
    src: *const c_void,
    out: *mut StringInfoDataC,
    stats: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut snap = MaybeUninit::<SiftRefreshJobSnapC>::zeroed();
    let mut sinfo = MaybeUninit::<SiftRefreshSpecInfoC>::zeroed();
    // SAFETY: reads `job` snapshot and spec info.
    let (mut snap, sinfo) = unsafe {
        sift_f2a_rjob_get(job.cast(), snap.as_mut_ptr());
        sift_f2a_rjob_spec_info(job.cast(), sinfo.as_mut_ptr());
        (snap.assume_init(), sinfo.assume_init())
    };
    let old = snap.old;
    // SAFETY: `old` is valid.
    let oldr = unsafe { &*old };
    if sinfo.ntopk_rings.max(1) != oldr.ntopk_rings {
        let msg = format!(
            "scope refresh: {} rings against the {} of the object",
            sinfo.ntopk_rings, oldr.ntopk_rings
        );
        return set_err(err, SiftStatus::ErrInvariant, &msg);
    }
    let nf_mask = SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL;
    // SAFETY: queries old null filter leaf.
    let old_nfl = unsafe { sift_scope_null_filter_leaf(old) };
    if (sinfo.flags & nf_mask) != (oldr.hdr.flags & nf_mask)
        || ((sinfo.flags & nf_mask) != 0 && i32::from(sinfo.null_filter_leaf) != old_nfl)
    {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope refresh: the null filter of the spec is not the object's",
        );
    }

    // SAFETY: computes base-granule part order and stores on `job`.
    let base_order = unsafe { sift_scope_parts_base_order(snap.parts, snap.nparts) };
    // SAFETY: stores `base_order` on `job`.
    unsafe { sift_f2a_rjob_set_base_order(job.cast(), base_order) };
    snap.base_order = base_order;

    let mut live_granules = 0u64;
    for i in 0..(snap.nparts as usize) {
        // SAFETY: `i < snap.nparts`.
        let pe = unsafe { &*snap.parts.add(i) };
        if pe.part_gen != 0 {
            live_granules += u64::from(pe.ngranules);
        }
    }

    let nl0 = oldr.hdr.nl0_slices;
    let mut dead = vec![false; (nl0 as usize).max(1)];
    for i in 0..nl0 {
        let mut sl = SiftScopeL0SliceEntryC::default();
        // SAFETY: reads L0 slice `i`.
        crate::try_status!(unsafe { scope_slice_at(old, i, &mut sl, err) });
        dead[i as usize] = sl.cube_len == 0;
    }
    for p in 0..(snap.nplans as usize) {
        // SAFETY: `p < snap.nplans`.
        let pl = unsafe { &*snap.plans.add(p) };
        for i in 0..(pl.ndead as usize) {
            // SAFETY: `i < pl.ndead`.
            let sid = unsafe { *pl.dead_slices.add(i) } as usize;
            dead[sid] = true;
        }
    }
    // SAFETY: builds slice swap table.
    let swap = unsafe { sift_scope_slice_swaps(snap.plans, snap.nplans, nl0) };

    let mut base = nl0;
    if snap.new_l0_slices == 0 {
        while base > 0 && dead[(base - 1) as usize] {
            base -= 1;
        }
    }
    let mut rank_vec = vec![0u32; (nl0 as usize).max(1)];
    let mut tomb = 0u32;
    let mut live = 0u32;
    for i in 0..(base as usize) {
        if dead[i] {
            tomb += 1;
        }
        rank_vec[i] = live;
        if !dead[i] {
            live += 1;
        }
    }
    let live_old = base - tomb;
    let renumber = snap.new_l0_slices == 0 && tomb > live_old;
    let wide = snap.total_granules > SIFT_TOPK_COMPACT_GRANS as u32;

    // Build per-key granule mask for subbuild
    // SAFETY: `snap.sub` is valid.
    let sub_nkeys = unsafe { (*snap.sub).nkeys };
    let mut by_ord: Vec<*const SiftCubeKeyPlanC> = vec![ptr::null(); (sub_nkeys as usize).max(1)];
    for p in 0..(snap.nplans as usize) {
        // SAFETY: `p < snap.nplans`.
        let pl = unsafe { snap.plans.add(p) };
        let mut ord = -1i32;
        // SAFETY: resolves ordinal in `snap.sub`.
        let st = unsafe { spm_key_ordinal_res(&*snap.sub, (*pl).key, &mut ord, err) };
        if !st.is_ok() {
            // SAFETY: frees `swap`.
            unsafe { pfree(swap.cast::<c_void>()) };
            return st;
        }
        if ord >= 0 {
            by_ord[ord as usize] = pl;
        }
    }
    let mut off = vec![0u32; (sub_nkeys as usize) + 1];
    let mut total_mask = 0u64;
    for o in 0..(sub_nkeys as usize) {
        let nm = if by_ord[o].is_null() {
            0
        } else {
            // SAFETY: `by_ord[o]` is non-null.
            unsafe { (*by_ord[o]).nmask }
        };
        total_mask += u64::from(nm);
        if total_mask > u64::from(u32::MAX) {
            // SAFETY: frees `swap`.
            unsafe { pfree(swap.cast::<c_void>()) };
            let msg = format!("scope refresh granule mask exceeds {} entries", u32::MAX);
            return set_err_hint(
                err,
                SiftStatus::ErrLimit,
                &msg,
                "Run a full summary rebuild or reduce dirty keys per refresh.",
            );
        }
        off[o + 1] = total_mask as u32;
    }
    // SAFETY: allocates huge granule mask array.
    let mgidx = unsafe { palloc_huge((total_mask.max(1) as usize) * 4, false) }.cast::<u32>();
    for o in 0..(sub_nkeys as usize) {
        if !by_ord[o].is_null() {
            // SAFETY: `by_ord[o]` is non-null.
            let pl = unsafe { &*by_ord[o] };
            if pl.nmask > 0 {
                // SAFETY: copies mask granules.
                unsafe {
                    ptr::copy_nonoverlapping(
                        pl.mask,
                        mgidx.add(off[o] as usize),
                        pl.nmask as usize,
                    );
                }
            }
        }
    }
    let mask = SiftScopeGranMaskC {
        off: off.as_ptr(),
        gidx: mgidx,
        all_lo: snap.all_lo,
        all_hi: snap.all_hi,
    };

    // SAFETY: reads inline pool cap and runs sub-build into `scratch_pool` or `spec.scratch`.
    let pool_inline = unsafe { sift_refresh_pool_inline(snap.spec_ptr) };
    let own_scratch = sinfo.scratch.is_null();
    let mut scratch_pool = MaybeUninit::<SiftScopePoolC>::zeroed();
    let mut rebuilt = crate::f2::cube::empty_section();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let st = unsafe {
        sift_f2a_rjob_subbuild(
            job,
            src,
            &mask,
            base + snap.new_l0_slices,
            pool_inline,
            stats,
            scratch_pool.as_mut_ptr(),
            &mut rebuilt,
            err,
        )
    };
    // SAFETY: frees `mgidx`.
    unsafe { pfree(mgidx.cast::<c_void>()) };
    if !st.is_ok() {
        // SAFETY: frees `swap` and closes `scratch_pool` if owned.
        unsafe {
            pfree(swap.cast::<c_void>());
            if own_scratch {
                sift_scpool_close(scratch_pool.as_mut_ptr());
            }
            sift_f2a_rjob_set_base_order(job.cast(), ptr::null_mut());
            pfree(base_order.cast::<c_void>());
        }
        return st;
    }

    let mut fresh = MaybeUninit::<SiftScopeMetaC>::zeroed();
    let mut open_ok = false;
    // SAFETY: opens `fresh` meta from rebuilt section.
    let st = unsafe {
        sift_rs_f2a_scope_meta_open_range(fresh.as_mut_ptr(), &rebuilt, 0, &mut open_ok, err)
    };
    if !st.is_ok() || !open_ok {
        // SAFETY: cleanup on failure.
        unsafe {
            pfree(swap.cast::<c_void>());
            if own_scratch {
                sift_scpool_close(scratch_pool.as_mut_ptr());
            }
            sift_f2a_rjob_set_base_order(job.cast(), ptr::null_mut());
            pfree(base_order.cast::<c_void>());
        }
        return if !st.is_ok() {
            st
        } else {
            set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope refresh: the rebuilt nodes do not open",
            )
        };
    }
    // SAFETY: `fresh` was opened successfully.
    let fresh = unsafe { fresh.assume_init_mut() };

    // Assemble merged L0 slices into `pool` & `entries_pool`
    // SAFETY: gets current context.
    let cur_cx = unsafe { sift_host_current_mcxt() };
    let mut pool = MaybeUninit::<SiftScopePoolC>::zeroed();
    let mut entries_pool = MaybeUninit::<SiftScopePoolC>::zeroed();
    // SAFETY: initializes L0 pools.
    crate::try_status!(unsafe {
        sift_rs_f2a_scpool_init(pool.as_mut_ptr(), cur_cx, pool_inline, err)
    });
    // SAFETY: initializes entries pool.
    crate::try_status!(unsafe {
        sift_rs_f2a_scpool_init_entries(entries_pool.as_mut_ptr(), cur_cx, err)
    });
    // SAFETY: pools initialized above.
    let (pool, entries_pool) = unsafe { (pool.assume_init_mut(), entries_pool.assume_init_mut()) };
    pool.borrow_source = if !sinfo.output.is_null() {
        // SAFETY: `sinfo.output` is non-null.
        unsafe { (*sinfo.output).borrow_source }
    } else {
        ptr::null()
    };
    let esz = size_of::<SiftScopeL0SliceEntryC>() as u64;
    let mut nentries = 0u32;

    for i in 0..base {
        let mut e = SiftScopeL0SliceEntryC::default();
        // SAFETY: reads old L0 slice `i`.
        crate::try_status!(unsafe { scope_slice_at(old, i, &mut e, err) });
        if dead[i as usize] && renumber {
            continue;
        }
        if dead[i as usize] {
            e = SiftScopeL0SliceEntryC::default();
        } else {
            // SAFETY: `i < nl0`.
            let sw = unsafe { *swap.add(i as usize) };
            if !sw.is_null() {
                // SAFETY: `sw` is non-null.
                let swr = unsafe { &*sw };
                e = swr.entry;
                // SAFETY: appends swapped slice bytes.
                crate::try_status!(unsafe {
                    sift_rs_f2a_scpool_append(
                        pool,
                        swr.bytes.cast::<c_void>(),
                        u64::from(e.cube_len),
                        err,
                    )
                });
            } else {
                let mut coff = 0u64;
                // SAFETY: computes old L0 cube offset.
                crate::try_status!(unsafe {
                    sift_rs_f2a_scope_l0_cube_off(old, i, &e, &mut coff, err)
                });
                let mut borrowed = false;
                // SAFETY: tries borrowing old L0 slice bytes.
                crate::try_status!(unsafe {
                    sift_rs_f2a_scpool_borrow(
                        ptr::from_mut(pool).cast::<c_void>(),
                        &oldr.l0,
                        coff,
                        u64::from(e.cube_len),
                        &mut borrowed,
                        err,
                    )
                });
                if !borrowed {
                    // SAFETY: copies slice bytes from `old.l0`.
                    crate::try_status!(unsafe {
                        sift_rs_f2a_scpool_append_section(
                            pool,
                            &oldr.l0,
                            coff,
                            u64::from(e.cube_len),
                            err,
                        )
                    });
                }
            }
        }
        e.cube_off = (pool.len - u64::from(e.cube_len)) as u32;
        // SAFETY: appends slice entry.
        crate::try_status!(unsafe {
            sift_rs_f2a_scpool_append(entries_pool, ptr::from_ref(&e).cast::<c_void>(), esz, err)
        });
        nentries += 1;
    }
    // SAFETY: frees `swap`.
    unsafe { pfree(swap.cast::<c_void>()) };

    if snap.new_l0_slices > 0 {
        let mut added: Vec<*const SiftSliceSwapC> = vec![ptr::null(); snap.new_l0_slices as usize];
        for p in 0..(snap.nplans as usize) {
            // SAFETY: `p < snap.nplans`.
            let pl = unsafe { &*snap.plans.add(p) };
            for i in 0..(pl.nslices as usize) {
                // SAFETY: `i < pl.nslices`.
                let sw = unsafe { pl.slices.cast::<SiftSliceSwapC>().add(i) };
                // SAFETY: `sw` is valid.
                let sid = unsafe { (*sw).slice_id };
                if sid >= base {
                    added[(sid - base) as usize] = sw;
                }
            }
        }
        for &sw in &added {
            // SAFETY: `sw` is non-null for every added slice.
            let swr = unsafe { &*sw };
            let mut e = swr.entry;
            // SAFETY: appends new slice bytes.
            crate::try_status!(unsafe {
                sift_rs_f2a_scpool_append(
                    pool,
                    swr.bytes.cast::<c_void>(),
                    u64::from(e.cube_len),
                    err,
                )
            });
            e.cube_off = (pool.len - u64::from(e.cube_len)) as u32;
            // SAFETY: appends slice entry.
            crate::try_status!(unsafe {
                sift_rs_f2a_scpool_append(
                    entries_pool,
                    ptr::from_ref(&e).cast::<c_void>(),
                    esz,
                    err,
                )
            });
            nentries += 1;
        }
    }
    for i in 0..fresh.hdr.nl0_slices {
        let mut e = SiftScopeL0SliceEntryC::default();
        // SAFETY: reads fresh L0 slice `i`.
        crate::try_status!(unsafe { scope_slice_at(fresh, i, &mut e, err) });
        let mut coff = 0u64;
        // SAFETY: computes fresh cube offset.
        crate::try_status!(unsafe { sift_rs_f2a_scope_l0_cube_off(fresh, i, &e, &mut coff, err) });
        // SAFETY: appends fresh slice bytes.
        crate::try_status!(unsafe {
            sift_rs_f2a_scpool_append_section(pool, &fresh.l0, coff, u64::from(e.cube_len), err)
        });
        e.cube_off = (pool.len - u64::from(e.cube_len)) as u32;
        // SAFETY: appends slice entry.
        crate::try_status!(unsafe {
            sift_rs_f2a_scpool_append(entries_pool, ptr::from_ref(&e).cast::<c_void>(), esz, err)
        });
        nentries += 1;
    }

    // Build SiftEmit descriptor
    let mut em = MaybeUninit::<SiftEmitC>::zeroed();
    // SAFETY: populates `em`.
    let em = unsafe {
        let p = em.assume_init_mut();
        p.hdr = oldr.hdr;
        p.hdr.flags = (p.hdr.flags & !SIFT_SMETA_DICT64) | (fresh.hdr.flags & SIFT_SMETA_DICT64);
        p.pairs = snap.pairs;
        if snap.nchanged == 0 && oldr.pair_ckpt_v2.len > 0 {
            p.pair_ckpt_v2 = oldr.pair_ckpt_v2;
        }
        p.map_meas = ptr::from_ref(&oldr.map_meas).cast::<c_void>();
        p.base_bins = if oldr.has_base_bins {
            ptr::from_ref(&oldr.base_bins).cast::<c_void>()
        } else {
            ptr::null()
        };
        p.list_meas = ptr::from_ref(&oldr.list_meas).cast::<c_void>();
        p.absorbed = sinfo.absorbed;
        p.hdr.meta_epoch = sinfo.meta_epoch;
        p.hdr.schema_hash = sinfo.schema_hash;
        p.hdr.nparts = snap.nparts;
        p.hdr.total_granules = u64::from(snap.total_granules);
        p.hdr.max_part_gen = snap.max_part_gen;
        ptr::copy_nonoverlapping(
            sinfo.stamps.as_ptr().cast::<u8>(),
            p.hdr.stamps.as_mut_ptr().cast::<u8>(),
            size_of::<[u64; 9]>(),
        );
        p.parts = snap.parts;
        p.part_owners = snap.part_ids;
        p.part_phys_first = snap.part_phys_first;
        p.l0 = sift_scpool_section(pool);
        p.l0_entries = ptr::null();
        p.l0_entries_sec = sift_scpool_section(entries_pool);
        p.l0_nentries = nentries;
        p.dict = if fresh.dict.len == oldr.dict.len && oldr.dict.len > 0 {
            oldr.dict
        } else {
            fresh.dict
        };
        p.dim_desc = oldr.dim_desc.as_ptr();
        p.ndims_meta = oldr.ndims_meta;
        p.rollup_def = oldr.rollup_def.as_ptr();
        p.nrollups_meta = oldr.nrollups_meta;
        if oldr.ent_route.len != 0 || fresh.ent_route.len != 0 {
            p.route_merge = true;
            p.route_a = oldr.ent_route;
            p.route_b = fresh.ent_route;
            p.retired_gens = snap.retired_gens;
            p.nretired_gens = snap.nretired_gens;
            p.route_max_gen = snap.max_part_gen;
        }
        p.legacy_f2 = sinfo.legacy_f2;
        p.opt_stream_v2 = sinfo.opt_stream_v2;
        p
    };

    let track_pcontrib = !snap.part_ids.is_null()
        && (oldr.hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0
        && shape_needs_pcontrib(&sinfo.shape)
        // SAFETY: checks whether multiple distinct partition IDs exist.
        && unsafe { part_ids_has_multi(snap.part_ids, snap.nparts) };

    if oldr.topk_packed {
        let mut tok = false;
        // SAFETY: unpacks old topk section.
        crate::try_status!(unsafe {
            sift_rs_f2a_scope_meta_ensure_topk(old.cast_mut(), &mut tok, err)
        });
        if !tok {
            return set_err(
                err,
                SiftStatus::ErrCorruptOtherData,
                "corrupt scope object: malformed topk section",
            );
        }
    }

    // Try fast in-place patch or O(delta) delta journal
    let mut fast_done = false;
    // SAFETY: tries in-place patch.
    crate::try_status!(unsafe {
        sift_rs_f2a_refresh_try_patch(
            job,
            old,
            fresh,
            em,
            renumber,
            track_pcontrib,
            wide,
            pool_inline,
            &mut fast_done,
            err,
        )
    });
    if !fast_done {
        // SAFETY: tries O(delta) delta journal.
        crate::try_status!(unsafe {
            super::delta_journal::refresh_try_delta_journal(
                job,
                &snap,
                &sinfo,
                old,
                fresh,
                em,
                renumber,
                track_pcontrib,
                wide,
                pool_inline,
                &mut fast_done,
                err,
            )
        });
    }
    if fast_done {
        // SAFETY: cleans up pools and `fresh` meta.
        unsafe {
            sift_scpool_close(pool);
            sift_scpool_close(entries_pool);
            let mut eb_c = SiftErrBuf::zeroed();
            let _ = sift_rs_f2a_scope_meta_close(fresh, &mut eb_c);
            if own_scratch {
                sift_scpool_close(scratch_pool.as_mut_ptr());
            }
            sift_f2a_rjob_set_base_order(job.cast(), ptr::null_mut());
            pfree(base_order.cast::<c_void>());
        }
        return SiftStatus::Ok;
    }

    // SAFETY: delegates streaming assembly and resource cleanup with valid state from above.
    unsafe {
        super::stream::refresh_run_stream_assembly(super::stream::RefreshStreamArgs {
            job,
            src,
            out,
            snap: &snap,
            sinfo: &sinfo,
            old,
            fresh,
            em,
            pool,
            entries_pool,
            rank_vec: &rank_vec,
            base,
            live_old,
            renumber,
            track_pcontrib,
            wide,
            pool_inline,
            live_granules,
            cur_cx,
            own_scratch,
            scratch_pool: scratch_pool.as_mut_ptr(),
            base_order,
            err,
        })
    }
}
