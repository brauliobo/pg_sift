use super::*;
use sift_pg_base::zero::FromZeros;
pub unsafe fn sift_rs_f2a_refresh_run(
    job: *mut crate::cube::abi::RustRefreshJob,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    out: *mut StringInfoDataC,
    stats: *mut sift_abi::HostScopeBuildStats,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut snap: SiftRefreshJobSnapC = FromZeros::new_zeroed();
        let mut sinfo: SiftRefreshSpecInfoC = FromZeros::new_zeroed();
        let (mut snap, sinfo) = {
            sift_f2a_rjob_get(&*job, &raw mut snap);
            sift_f2a_rjob_spec_info(job, &raw mut sinfo);
            (snap, sinfo)
        };
        let old = snap.old;
        let oldr = &*old;
        if sinfo.ntopk_rings.max(1) != oldr.ntopk_rings {
            let msg = format!(
                "scope refresh: {} rings against the {} of the object",
                sinfo.ntopk_rings, oldr.ntopk_rings
            );
            return set_err(err, SiftStatus::ErrInvariant, &msg);
        }
        let nf_mask = SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL;
        let old_nfl = sift_scope_null_filter_leaf(&*old);
        if (sinfo.flags & nf_mask) != (oldr.hdr.flags & nf_mask)
            || ((sinfo.flags & nf_mask) != 0 && i32::from(sinfo.null_filter_leaf) != old_nfl)
        {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope refresh: the null filter of the spec is not the object's",
            );
        }
        let base_order = sift_scope_parts_base_order(snap.parts, snap.nparts);
        sift_f2a_rjob_set_base_order(&mut *job, base_order);
        snap.base_order = base_order;
        let mut live_granules = 0u64;
        for pe in sift_pg_base::guard::opt_slice(snap.parts, snap.nparts as usize) {
            if pe.part_gen != 0 {
                live_granules += u64::from(pe.ngranules);
            }
        }
        let nl0 = oldr.hdr.nl0_slices;
        let mut dead = vec![false; (nl0 as usize).max(1)];
        for i in 0..nl0 {
            let mut sl = SiftScopeL0SliceEntryC::default();
            crate::try_status!(crate::status_of(err, scope_slice_at(old, i, &mut sl)));
            dead[i as usize] = sl.cube_len == 0;
        }
        for pl in sift_pg_base::guard::opt_slice(snap.plans, snap.nplans as usize) {
            for i in 0..(pl.ndead as usize) {
                let sid = (*pl.dead_slices.add(i)) as usize;
                dead[sid] = true;
            }
        }
        let swap = sift_scope_slice_swaps(snap.plans, snap.nplans, nl0);
        let mut base = nl0;
        if snap.new_l0_slices == 0 {
            while base > 0 && dead[(base - 1) as usize] {
                base -= 1;
            }
        }
        let mut rank_vec = vec![0u32; (nl0 as usize).max(1)];
        let (mut tomb, mut live) = (0u32, 0u32);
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
        let sub_nkeys = (*snap.sub).nkeys;
        let mut by_ord: Vec<*const SiftCubeKeyPlanC> =
            vec![ptr::null(); (sub_nkeys as usize).max(1)];
        for p in 0..(snap.nplans as usize) {
            let pl = snap.plans.add(p);
            let mut ord = -1i32;
            let st = crate::status_of(err, spm_key_ordinal_res(&*snap.sub, (*pl).key, &mut ord));
            if !st.is_ok() {
                pfree(swap);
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
                (*by_ord[o]).nmask
            };
            total_mask += u64::from(nm);
            if total_mask > u64::from(u32::MAX) {
                pfree(swap);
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
        let mgidx = palloc_huge((total_mask.max(1) as usize) * 4, false).cast::<u32>();
        for o in 0..(sub_nkeys as usize) {
            if !by_ord[o].is_null() {
                let pl = &*by_ord[o];
                if pl.nmask > 0 {
                    ptr::copy_nonoverlapping(
                        pl.mask,
                        mgidx.add(off[o] as usize),
                        pl.nmask as usize,
                    );
                }
            }
        }
        let mask = SiftScopeGranMaskC {
            off: off.as_ptr(),
            gidx: mgidx,
            all_lo: snap.all_lo,
            all_hi: snap.all_hi,
        };
        let pool_inline = sift_refresh_pool_inline(&*snap.spec_ptr);
        let own_scratch = sinfo.scratch.is_null();
        let mut scratch_pool: SiftScopePoolC = FromZeros::new_zeroed();
        let mut rebuilt = crate::f2::cube::empty_section();
        let st = crate::status_of(
            err,
            sift_f2a_rjob_subbuild(
                job,
                src,
                &mask,
                base + snap.new_l0_slices,
                pool_inline,
                stats,
                &raw mut scratch_pool,
                &mut rebuilt,
            ),
        );
        pfree(mgidx);
        if !st.is_ok() {
            pfree(swap);
            if own_scratch {
                sift_scpool_close(&raw mut scratch_pool);
            }
            sift_f2a_rjob_set_base_order(&mut *job, ptr::null_mut());
            pfree(base_order);
            return st;
        }
        let mut fresh: SiftScopeMetaC = FromZeros::new_zeroed();
        let mut open_ok = false;
        let st = crate::status_of(
            err,
            sift_rs_f2a_scope_meta_open_range(&raw mut fresh, &rebuilt, 0, &mut open_ok),
        );
        if !st.is_ok() || !open_ok {
            pfree(swap);
            if own_scratch {
                sift_scpool_close(&raw mut scratch_pool);
            }
            sift_f2a_rjob_set_base_order(&mut *job, ptr::null_mut());
            pfree(base_order);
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
        let fresh = &mut fresh;
        let cur_cx = sift_host_current_mcxt();
        let mut pool: SiftScopePoolC = FromZeros::new_zeroed();
        let mut entries_pool: SiftScopePoolC = FromZeros::new_zeroed();
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_scpool_init(&raw mut pool, cur_cx, pool_inline)
        ));
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_scpool_init_entries(&raw mut entries_pool, cur_cx)
        ));
        let (pool, entries_pool) = (&mut pool, &mut entries_pool);
        pool.borrow_source = if !sinfo.output.is_null() {
            (*sinfo.output).borrow_source
        } else {
            ptr::null()
        };
        let esz = size_of::<SiftScopeL0SliceEntryC>() as u64;
        let mut nentries = 0u32;
        for i in 0..base {
            let mut e = SiftScopeL0SliceEntryC::default();
            crate::try_status!(crate::status_of(err, scope_slice_at(old, i, &mut e)));
            if dead[i as usize] && renumber {
                continue;
            }
            if dead[i as usize] {
                e = SiftScopeL0SliceEntryC::default();
            } else {
                let sw = *swap.add(i as usize);
                if !sw.is_null() {
                    let swr = &*sw;
                    e = swr.entry;
                    crate::try_status!(crate::status_of(
                        err,
                        sift_rs_f2a_scpool_append(pool, swr.bytes.cast(), u64::from(e.cube_len))
                    ));
                } else {
                    let mut coff = 0u64;
                    crate::try_status!(crate::status_of(
                        err,
                        sift_rs_f2a_scope_l0_cube_off(old, i, &e, &mut coff)
                    ));
                    let mut borrowed = false;
                    crate::try_status!(crate::status_of(
                        err,
                        sift_rs_f2a_scpool_borrow(
                            ptr::from_mut(pool).cast(),
                            &oldr.l0,
                            coff,
                            u64::from(e.cube_len),
                            &mut borrowed
                        )
                    ));
                    if !borrowed {
                        crate::try_status!(crate::status_of(
                            err,
                            sift_rs_f2a_scpool_append_section(
                                pool,
                                &oldr.l0,
                                coff,
                                u64::from(e.cube_len)
                            )
                        ));
                    }
                }
            }
            e.cube_off = (pool.len - u64::from(e.cube_len)) as u32;
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scpool_append(entries_pool, ptr::from_ref(&e).cast(), esz)
            ));
            nentries += 1;
        }
        pfree(swap);
        if snap.new_l0_slices > 0 {
            let mut added: Vec<*const SiftSliceSwapC> =
                vec![ptr::null(); snap.new_l0_slices as usize];
            for pl in sift_pg_base::guard::opt_slice(snap.plans, snap.nplans as usize) {
                for i in 0..(pl.nslices as usize) {
                    let sw = pl.slices.cast::<SiftSliceSwapC>().add(i);
                    let sid = (*sw).slice_id;
                    if sid >= base {
                        added[(sid - base) as usize] = sw;
                    }
                }
            }
            for &sw in &added {
                let swr = &*sw;
                let mut e = swr.entry;
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_scpool_append(pool, swr.bytes.cast(), u64::from(e.cube_len))
                ));
                e.cube_off = (pool.len - u64::from(e.cube_len)) as u32;
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_scpool_append(entries_pool, ptr::from_ref(&e).cast(), esz)
                ));
                nentries += 1;
            }
        }
        for i in 0..fresh.hdr.nl0_slices {
            let mut e = SiftScopeL0SliceEntryC::default();
            crate::try_status!(crate::status_of(err, scope_slice_at(fresh, i, &mut e)));
            let mut coff = 0u64;
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scope_l0_cube_off(fresh, i, &e, &mut coff)
            ));
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scpool_append_section(pool, &fresh.l0, coff, u64::from(e.cube_len))
            ));
            e.cube_off = (pool.len - u64::from(e.cube_len)) as u32;
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scpool_append(entries_pool, ptr::from_ref(&e).cast(), esz)
            ));
            nentries += 1;
        }
        let mut em: SiftEmitC = FromZeros::new_zeroed();
        let em = {
            let p = &mut em;
            p.hdr = oldr.hdr;
            p.hdr.flags =
                (p.hdr.flags & !SIFT_SMETA_DICT64) | (fresh.hdr.flags & SIFT_SMETA_DICT64);
            p.pairs = snap.pairs;
            if snap.nchanged == 0 && oldr.pair_ckpt_v2.len > 0 {
                p.pair_ckpt_v2 = oldr.pair_ckpt_v2;
            }
            p.map_meas = ptr::from_ref(&oldr.map_meas).cast();
            p.base_bins = if oldr.has_base_bins {
                ptr::from_ref(&oldr.base_bins).cast()
            } else {
                ptr::null()
            };
            p.list_meas = ptr::from_ref(&oldr.list_meas).cast();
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
            && crate::f2::cube::abi::part_ids_has_multi(sift_pg_base::guard::opt_slice(
                snap.part_ids,
                snap.nparts as usize,
            ));
        if oldr.topk_packed {
            let mut tok = false;
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scope_meta_ensure_topk(old.cast_mut(), &mut tok)
            ));
            if !tok {
                return set_err(
                    err,
                    SiftStatus::ErrCorruptOtherData,
                    "corrupt scope object: malformed topk section",
                );
            }
        }
        let mut fast_done = false;
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_refresh_try_patch(
                job,
                old,
                fresh,
                em,
                renumber,
                track_pcontrib,
                wide,
                pool_inline,
                &mut fast_done
            )
        ));
        if !fast_done {
            crate::try_status!(crate::status_of(
                err,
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
                    &mut fast_done
                )
            ));
        }
        if fast_done {
            sift_scpool_close(pool);
            sift_scpool_close(entries_pool);
            let mut eb_c = SiftErrBuf::default();
            let _ = crate::status_of(&mut eb_c, sift_rs_f2a_scope_meta_close(fresh));
            if own_scratch {
                sift_scpool_close(&raw mut scratch_pool);
            }
            sift_f2a_rjob_set_base_order(&mut *job, ptr::null_mut());
            pfree(base_order);
            return SiftStatus::Ok;
        }
        crate::status_of(
            err,
            super::stream::refresh_run_stream_assembly(
                job,
                src,
                out,
                &snap,
                &sinfo,
                old,
                fresh,
                em,
                pool,
                entries_pool,
                &rank_vec,
                base,
                live_old,
                renumber,
                track_pcontrib,
                wide,
                pool_inline,
                live_granules,
                cur_cx,
                own_scratch,
                &raw mut scratch_pool,
                base_order,
            ),
        )
    })
}
