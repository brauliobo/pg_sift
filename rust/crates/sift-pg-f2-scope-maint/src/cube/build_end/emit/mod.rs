use crate::cube::abi::Section;
use crate::cube::common::pg_bytes;
use sift_pg_base::pg::PgBytes;
use sift_pg_base::zero::FromZeros;
pub(crate) mod exports;
pub use self::exports::sift_rs_f2a_sbld_emit;
use super::*;
unsafe fn build_end_emit(
    b: *mut crate::cube::abi::RustScopeBuild,
    stp: &mut *mut SiftEmitStreamState,
    em_pool: *mut SiftScopePoolC,
    em_pool_inited: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (v, sp) = {
            sift_f2a_bld_phase_visit(3);
            sift_f2a_bld_phase_visit(4);
            let v = bld_view(&mut *b);
            let sp = bld_spec(&v);
            (v, sp)
        };
        let wide = *v.total_granules > SIFT_TOPK_COMPACT_GRANS as u32;
        let has_time = sp.time_leaf >= 0;
        let _run_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(v.run_cx);
        let res = (|| -> Result<(), sift_host::SiftError> {
            let out = sp.output.required()?;
            (*v.open).release();
            (*v.open_small).release();
            (*v.l2m_heap).release();
            if !(*v.open_size_ptr).is_null() {
                pfree((*v.open_size_ptr).cast::<c_void>());
                *v.open_size_ptr = ptr::null_mut();
            }
            if !(*v.l2m_size_ptr).is_null() {
                pfree((*v.l2m_size_ptr).cast::<c_void>());
                *v.l2m_size_ptr = ptr::null_mut();
            }
            if !(&*v.homes).runs.is_null() {
                pfree((&*v.homes).runs.cast::<c_void>());
                (&mut *v.homes).runs = ptr::null_mut();
            }
            let mut em: SiftEmitC = FromZeros::new_zeroed();
            let mut base_bins: SiftScopeBaseBinsC = FromZeros::new_zeroed();
            let em = {
                let p = &mut em;
                p.hdr.scope_ord = sp.scope_ord;
                p.map_meas = sp.map_meas;
                let mut bin_meas = sp.shape.bin_meas;
                if !sp.list_meas.is_null() {
                    let lm = &*sp.list_meas.cast::<crate::shared::CListMeasures>();
                    if lm.n > 0 {
                        bin_meas = mm_and(bin_meas, mm_low_bits(u32::from(lm.entry[0].avg_slot)));
                    }
                }
                sift_f2a_bld_base_bins_of(bin_meas, sp.bin_cut_ptr, sp.map_meas, &raw mut base_bins);
                let bb = &base_bins;
                p.base_bins = if mm_any(bb.bin_meas) { (&raw const base_bins).cast::<c_void>() } else { ptr::null() };
                p.list_meas = sp.list_meas;
                p.absorbed = sp.absorbed;
                p.hdr.njournals = if (sp.flags & SIFT_SMETA_TWO_HOP) != 0 { 3 } else { 1 };
                p.hdr.flags = sp.flags;
                for (to, from, flag) in [
                    (&p.list_cube, &*v.list_cube, SIFT_SMETA_LIST_CUBE),
                    (&p.member_list_cube, &*v.member_list_cube, SIFT_SMETA_MEMBER_LIST_CUBE),
                ] {
                    to.set(from.get());
                    p.hdr.flags |= if from.is_empty() { 0 } else { flag };
                }
                p.hdr.member_leaf = sp.member_leaf;
                p.hdr.time_leaf = sp.time_leaf;
                p.hdr.topk = u16::from(sp.topk);
                sift_emit_parts(&mut *p, sp.source, *v.parts_ptr, *v.nparts);
                p.hdr.total_granules = u64::from(*v.total_granules);
                p.hdr.schema_hash = sp.schema_hash;
                p.hdr.meta_epoch = sp.meta_epoch;
                sift_pg_base::guard::copy_opt(
                    sp.stamps.as_ptr().cast::<u8>(),
                    p.hdr.stamps.as_mut_ptr().cast::<u8>(),
                    size_of::<[u64; 9]>(),
                );
                if (sp.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 {
                    p.hdr.reserved[1] = sp.null_filter_leaf as i64 as u64;
                }
                if (sp.flags & SIFT_SMETA_DSETS) != 0 && sp.shape.ndsets >= 2 && sp.dset_filter_meas >= 0 {
                    p.hdr.dset_filter_meas_p1 = (sp.dset_filter_meas + 1) as u16;
                }
                let nrings = *v.nrings;
                if nrings > 1 {
                    let mut d = [0u8; 8];
                    d[0] = nrings as u8;
                    d[1] = ((1u32 << nrings) - 1) as u8;
                    let mut ex = [-1i16; 3];
                    let n = nrings as usize - 1;
                    ex[..n].copy_from_slice(&sp.extra_leaf[..n]);
                    sift_pg_base::guard::copy_opt(ex.as_ptr().cast::<u8>(), d.as_mut_ptr().add(2), 6);
                    p.hdr.reserved[0] = u64::from_ne_bytes(d);
                }
                p.l0.set(match out.len() {
                    0 => sift_scpool_section(v.l0pool),
                    len => Section::unreadable(len),
                });
                p.l0_entries_sec.set(sift_scpool_section(v.entries_pool));
                p.l0_entries_untimed = !has_time;
                p.legacy_f2 = sp.legacy_f2;
                p.opt_stream_v2 = sp.opt_stream_v2;
                p.no_opt_streams = sp.no_opt_streams;
                p.ndims_meta = sp.shape.ndims;
                p.nrollups_meta = sp.shape.nrollups;
                p.l0_nentries = (p.l0_entries_sec.len() / (scope_l0_entry_bytes(p.l0_entries_untimed) as u64)) as u32;
                #[cfg(feature = "testing")]
                if p.l0_nentries > 0 {
                    crate::cube::fanout::producer(&*b, p);
                }
                p
            };
            let tfl = sift_f2a_temp_file_limit();
            let pool_limit = if tfl == 0 {
                ((*v.budget) as u64).max(BLCKSZ as u64)
            } else if sp.pool_limit > 0 {
                sift_rs_f2a_sbld_stream_room(&mut *b).min(sp.pool_limit)
            } else {
                sift_rs_f2a_sbld_stream_room(&mut *b)
            };
            let _out_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(v.out_cx);
            let mut st = ptr::null_mut();
            let res_begin =
                sift_rs_f2a_emit_stream_begin(out, em, pool_limit, sift_pg_base::pg::context(v.run_cx), &mut st);
            drop(_out_mcxt);
            res_begin?;
            *stp = st;
            sift_emit_stream_set_budget(&mut *st, *v.pool_budget_ptr);
            if !sp.end_peak_bytes.is_null() {
                sift_emit_stream_set_peak(&mut *st, sift_pg_base::pg::context(v.mcxt), sp.end_peak_bytes);
            }
            sift_scpool_close(v.l0pool);
            sift_scpool_close(v.entries_pool);
            let zero_sec = Section::EMPTY;
            em.l0.set(zero_sec);
            em.l0_entries_sec.set(zero_sec);
            let em_acc = *v.em_ptr;
            if !em_acc.is_null() {
                let em_lim = pool_limit.max(if sp.pool_limit > 0 {
                    sp.pool_limit.min(((*v.budget) as u64) / 4)
                } else {
                    ((*v.budget) as u64) / 4
                });
                sift_rs_f2a_scpool_init_blk(em_pool, sift_pg_base::pg::context(v.run_cx), em_lim, BLCKSZ as u32, 1)?;
                *em_pool_inited = true;
                sift_scpool_attach_budget(&mut *em_pool, *v.pool_budget_ptr);
                let mut em_ok = false;
                let res_fin = sift_rs_f2a_em_finish(em_acc, &mut *em_pool, &mut em_ok);
                *v.em_ptr = ptr::null_mut();
                res_fin?;
                if em_ok {
                    (*em_pool).seal()?;
                    em.entity_month.set(sift_scpool_section(em_pool));
                    if em.entity_month.len() > 0 {
                        em.hdr.flags |= SIFT_SMETA_EM_DAY_MASKS;
                    }
                } else {
                    em.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
                }
            } else {
                em.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
            }
            let mut out_pcw = SiftPartContribWriterC::default();
            let l1_lim = (&*v.l1pool).limit;
            sift_rs_f2a_sbld_pcontrib_prepare(b, &mut out_pcw, l1_lim.min(pool_limit))?;
            let nactive = (*v.nactive) as usize;
            let nnodes = (*v.nnodes) as usize;
            let evictions = *v.evictions;
            if nactive > 1 {
                let ks = sift_pg_base::guard::opt_slice_mut(*v.keys_ptr, nactive);
                sift_host::sort::sort_unstable_by_key(&mut ks[..], |kp| (**kp).ord);
            }
            if nnodes > 1 {
                let ns = sift_pg_base::guard::opt_slice_mut(*v.nodes_ptr, nnodes);
                if evictions > 0 {
                    sift_host::sort::sort_unstable_by(&mut ns[..], &mut |x, y| {
                        x.pm_ord.cmp(&y.pm_ord).then_with(|| x.first_arrival.cmp(&y.first_arrival))
                    });
                } else {
                    sift_host::sort::sort_unstable_by(&mut ns[..], &mut |a, b| node_ord(a, b));
                }
            }
            (*v.l1pool).seal()?;
            if *v.spills_open {
                (*v.spills).seal()?;
            }
            let l1_sec = sift_scpool_section(v.l1pool);
            update_stream_room(&mut *b, &sp, &mut *st);
            let mut key_cx = ptr::null_mut();
            sift_f2a_allocset_exact_create(
                sift_pg_base::pg::context(v.run_cx),
                c"scope build end key".as_ptr(),
                &mut key_cx,
            )?;
            sift_f2a_bld_register_key_cb(b, sift_pg_base::pg::context(key_cx))?;
            let (nruns, pm_nkeys) = (*v.nruns, (&*v.pm).nkeys);
            if !sp.partial {
                let total = if nruns > 0 { pm_nkeys } else { nactive as u32 };
                sift_f2a_bld_progress_phase(c"summaries".as_ptr(), u64::from(total));
            }
            let mut raw = ptr::null_mut();
            if nruns > 0 {
                if let Err(e) = sift_rs_f2a_sbld_raw_open(b, &mut raw) {
                    sift_f2a_mcxt_delete_release(sift_pg_base::pg::context(key_cx));
                    return Err(e);
                }
            }
            let cmp_u32_cb = sift_f2a_bld_cmp_u32_cb();
            let nrings = *v.nrings;
            let mut n = 0u32;
            let mut loop_res: Result<(), sift_host::SiftError> = Ok(());
            for ki in 0..=pm_nkeys {
                if let Err(e) = sift_pg_base::pg::check_interrupts() {
                    loop_res = Err(e);
                    break;
                }
                let _key_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(key_cx);
                let mut k = ptr::null_mut();
                let mut ev_nodes = zero_sec;
                let mut ev_n = 0u32;
                match end_next_key(b, &v, raw.as_mut(), l1_sec, ki, &mut n, &mut ev_nodes, &mut ev_n, &mut k) {
                    Ok(()) if !k.is_null() => {}
                    res => {
                        loop_res = res;
                        break;
                    }
                }
                let mut rec: SiftKeyRecC = FromZeros::new_zeroed();
                let rec = &mut rec;
                let mut l2_years: SiftScopeYearTableC = FromZeros::new_zeroed();
                let l2_years = &mut l2_years;
                let mut excl_rec: SiftKeyExclC = FromZeros::new_zeroed();
                let excl_rec = &mut excl_rec;
                let mut final_node = NodeRecC::default();
                let mut final_g = 0u32;
                let remap = v.end_remap;
                let (mut final_blk, mut l2, mut slot, mut mm) = (None, None, None, None);
                let key_res = (|| -> Result<(), sift_host::SiftError> {
                    settle_key(&sp, k)?;
                    let raw_n = ev_n + u32::from((&*k).nrefs > 0);
                    let fuse_l2_coal = (&*k).l2_from_l1 && evictions > 0 && raw_n > 1;
                    if (&*k).l2_from_l1 && !fuse_l2_coal {
                        sift_rs_f2a_sbld_l2_from_nodes(b, k, l1_sec, ev_nodes, ev_n)?;
                    }
                    if (&*k).spill_file >= 0 {
                        sift_rs_f2a_sbld_unspill(b, k, l1_sec, ev_nodes, ev_n)?;
                    }
                    sift_scsort_init(
                        remap,
                        sift_pg_base::pg::context(key_cx),
                        *v.pool_budget_ptr,
                        size_of::<SiftArrivalRangeC>() as u32,
                        cmp_u32_cb,
                        false,
                    );
                    if (&*k).nrefs > 0 {
                        final_blk = Some(sift_rs_f2a_sbld_encode_l1_node(b, k, &mut final_node)?);
                        sift_rs_f2a_sbld_fold_l1_to_l2(b, k)?;
                        sift_sbld_release_open_l1(k);
                    }
                    let pc_folded = sift_rs_f2a_sbld_pcontrib_fold_key(b, k, &raw mut out_pcw, ki)?;
                    sift_rs_f2a_emit_stream_key_begin(&mut *st)?;
                    let final_bytes = final_blk.as_ref().map_or(&[][..], PgBytes::as_slice);
                    if evictions > 0 && raw_n > 1 {
                        let mut mtotal = 0u64;
                        emit_key_nodes_coalesced_stream(
                            &v,
                            &sp,
                            st,
                            l1_sec,
                            ev_nodes,
                            ev_n,
                            if final_blk.is_some() { (&raw const final_node) } else { ptr::null() },
                            final_bytes,
                            pool_limit,
                            remap,
                            if fuse_l2_coal { Some((b, k)) } else { None },
                            &mut rec.nnodes,
                            &mut final_g,
                            &mut mtotal,
                        )?;
                        rec.root.member_count = mtotal.min(u64::from(u32::MAX)) as u32;
                    } else {
                        let mut pending = final_blk.is_some();
                        for j in 0..ev_n {
                            let mut node: NodeRecC = FromZeros::new_zeroed();
                            raw_node_at(ev_nodes, ev_n, ptr::null(), j, &mut node)?;
                            if pending && node_ord(&node, &final_node) != Ordering::Less {
                                pending = false;
                                emit_node_direct(
                                    &mut *st,
                                    l1_sec,
                                    &final_node,
                                    final_bytes.as_ptr().cast(),
                                    &mut *remap,
                                    &mut final_g,
                                )?;
                            }
                            emit_node_direct(&mut *st, l1_sec, &node, ptr::null(), &mut *remap, &mut final_g)?;
                        }
                        if pending {
                            emit_node_direct(
                                &mut *st,
                                l1_sec,
                                &final_node,
                                final_bytes.as_ptr().cast(),
                                &mut *remap,
                                &mut final_g,
                            )?;
                        }
                        rec.nnodes = raw_n;
                        rec.root.member_count = (&*k).member_total.min(u64::from(u32::MAX)) as u32;
                    }
                    final_blk = None;
                    let part_local = pc_folded && !sp.partial && !sp.legacy_f2 && (&*v.end_time_order).n == 0;
                    sift_rs_f2a_sbld_time_cut(b, k, true)?;
                    let kr = &mut *k;
                    rec.root.scope_key = kr.scope_key;
                    rec.root.key_epoch = sp.meta_epoch;
                    if has_time {
                        rec.root.flags |=
                            SIFT_L2_NULL_TIME_KNOWN | if kr.has_null_time { SIFT_L2_HAS_NULL_TIME } else { 0 };
                    }
                    rec.root.row_count = kr.l2_all.row_count;
                    rec.root.time_min = if kr.l2_all.has_time { kr.l2_all.time_min } else { 0 };
                    rec.root.time_max = if kr.l2_all.has_time { kr.l2_all.time_max } else { 0 };
                    if rec.nnodes == 1 {
                        rec.root.flags |= SIFT_L2_SINGLE_L1;
                    }
                    if part_local {
                        rec.root.flags |= SIFT_L2_PART_LOCAL;
                    } else {
                        if kr.l2_months.n > 0 {
                            rec.root.flags |= SIFT_L2_HAS_MONTHS;
                        }
                        if (&*v.end_time_order).n == 0 {
                            let top2_min = if sift_emit_stream_is_shard(st) || sp.no_opt_streams {
                                2
                            } else {
                                ext_top2_key_min(kr.l2_all.row_count)
                            };
                            let l2 = l2.insert(pg_bytes(1024)?);
                            sift_rs_f2a_l2_block_ex(
                                l2,
                                &mut rec.root,
                                &kr.l2_all,
                                &kr.l2_months,
                                sift_emit_stream_opt(st).as_mut(),
                                top2_min,
                            )?;
                            rec.l2block = l2.as_slice().as_ptr().cast();
                            rec.l2block_len = l2.len() as u32;
                        }
                        if has_time {
                            if kr.l2_months.n > 1 {
                                sift_rs_f2a_syear_from_months(l2_years, sp.shape, &kr.l2_months)?;
                            }
                            rec.l2_years = l2_years;
                            rec.l2_days = &mut kr.l2_days;
                        }
                    }
                    if !kr.excl.is_null() && (&*kr.excl).all.row_count > 0 {
                        let er = &mut *kr.excl;
                        sift_rs_f2a_syear_from_months(&mut excl_rec.years, sp.shape, &er.months)?;
                        excl_rec.all = core::mem::take(&mut er.all);
                        excl_rec.months = er.months;
                        excl_rec.days = core::mem::take(&mut er.days);
                        rec.excl = excl_rec;
                    }
                    let rings = sift_pg_base::guard::opt_slice_mut(kr.ring, nrings as usize);
                    if rings.iter().any(|rq| rq.n > 0 || rq.invalid) {
                        let slot = slot.insert(pg_bytes(1024)?);
                        let ring_res = sift_rs_f2a_rings_write(rings, 0, wide, slot, &mut rec.root);
                        if ring_res.is_ok() {
                            if !rec.excl.is_null() {
                                (*rec.excl).ring_excl_mask = sift_rings_excl_masks(rings);
                            }
                            rec.topk = slot.as_mut_slice().as_mut_ptr().cast();
                            rec.topk_wide = wide;
                        }
                        for ring in rings {
                            sift_topk_release(ring);
                        }
                        ring_res?;
                    }
                    if (&*v.end_time_order).n > 0 {
                        sift_rs_f2a_sbld_time_emit(b, st.cast::<c_void>(), k, rec)?;
                    }
                    if mmap_stored(&kr.mmap, final_g, u32::from(rec.root.nmonths)) {
                        let ranges = sift_rs_f2a_scsort_finish(remap)?;
                        let mm = mm.insert(pg_bytes(1024)?);
                        sift_rs_f2a_mmap_write(&mut kr.mmap, kr.narrivals, ranges, mm)?;
                        rec.monthmap = mm.as_slice().as_ptr().cast();
                        rec.root.monthmap_len = mm.len() as u32;
                        rec.root.flags |= SIFT_L2_HAS_MONTHMAP;
                    }
                    if !sp.end_peak_bytes.is_null() && ((ki & 15) == 0 || (ki as usize) + 1 == nactive) {
                        let cur_bytes = sift_f2a_mcxt_mem_allocated(sift_pg_base::pg::context(v.mcxt), true) as u64;
                        if cur_bytes > *sp.end_peak_bytes {
                            *sp.end_peak_bytes = cur_bytes;
                        }
                    }
                    if (ki & 15) == 0 {
                        update_stream_room(&mut *b, &sp, &mut *st);
                    }
                    sift_rs_f2a_emit_stream_key_finish(&mut *st, rec)?;
                    if !sp.partial {
                        crate::host::sift_progress_build_unit();
                    }
                    Ok(())
                })();
                drop(final_blk);
                sift_scsort_close(&mut *remap);
                if !raw.is_null() {
                    sift_scpool_close(v.end_nodes);
                }
                if l2.is_none() {
                    sift_scpool_close(v.end_time_block);
                    sift_f2a_bld_zero_time_runs(&mut *b);
                }
                if has_time {
                    sift_syear_free(l2_years);
                }
                if !rec.excl.is_null() {
                    (*(*k).excl).all = core::mem::take(&mut (*rec.excl).all);
                    sift_syear_free(&mut (&mut *rec.excl).years);
                    (&mut *rec.excl).days.reset();
                }
                drop((l2, slot, mm));
                release_key_acc(k);
                drop(_key_mcxt);
                sift_f2a_mcxt_reset(key_cx);
                let key_res = key_res.and(sift_f2a_bld_register_key_cb(b, sift_pg_base::pg::context(key_cx)));
                if key_res.is_err() {
                    loop_res = key_res;
                    break;
                }
            }
            if !raw.is_null() {
                sift_rs_f2a_sbld_raw_close(raw.as_mut());
                let rp = if *v.raw_at == 0 { v.raw0 } else { v.raw1 };
                sift_scpool_close(rp);
            }
            sift_f2a_mcxt_delete_release(sift_pg_base::pg::context(key_cx));
            loop_res?;
            sift_scpool_close(v.l1pool);
            if *v.spills_open {
                sift_scpool_close(v.spills);
                *v.spills_open = false;
            }
            if !(*v.nodes_ptr).is_null() {
                pfree((*v.nodes_ptr).cast::<c_void>());
                *v.nodes_ptr = ptr::null_mut();
            }
            pfree((*v.keys_ptr).cast::<c_void>());
            *v.keys_ptr = ptr::null_mut();
            let homes_parts = (&mut *v.homes).parts.as_mut_ptr().cast::<SiftScopeSortC>();
            if (&*homes_parts).n > 0 {
                em.route_parts.set(sift_rs_f2a_scsort_finish(homes_parts)?);
            }
            em.dim_desc = sp.dim_desc;
            em.rollup_def = sp.rollup_def;
            em.pairs = if (*v.mask_ptr).is_null() && !sp.partial { v.pm } else { ptr::null() };
            em.dict_src = v.dict.cast_const();
            if *v.has_part_ids && (sp.source.is_null() || !sp.source_has_write_owners) {
                em.part_owners = *v.part_ids_ptr;
                em.part_phys_first = *v.part_phys_first_ptr;
            }
            if out_pcw.inited {
                sift_rs_f2a_pcw_finish(&mut out_pcw, sp.shape, has_time, (sp.flags & SIFT_SMETA_DUAL_EXCL) != 0, true)
                    .map(|sec| em.part_contrib.set(sec))?;
            }
            let mut mp_pool: SiftScopePoolC = FromZeros::new_zeroed();
            let mp_active = (&*v.mpost).active;
            if mp_active {
                crate::cube::pool::sift_rs_f2a_scpool_init_blk(
                    &raw mut mp_pool,
                    sift_pg_base::pg::context(v.run_cx),
                    l1_lim,
                    crate::f2::cube::abi::SIFT_SCOPE_POOL_BLK,
                    crate::f2::cube::abi::SIFT_SCOPE_SPILL_SLOTS,
                )?;
                sift_scpool_attach_budget(&mut mp_pool, *v.pool_budget_ptr);
                let pids = if *v.has_part_ids { *v.part_ids_ptr } else { ptr::null() };
                sift_rs_f2a_mpost_finish_source(
                    &mut *v.mpost,
                    sp.source.cast(),
                    *v.parts_ptr,
                    pids,
                    *v.nparts,
                    &raw mut mp_pool,
                )
                .map(|sec| em.member_postings.set(sec))?;
            }
            let _out_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(v.out_cx);
            let fin_res = sift_rs_f2a_emit_stream_finish(st, em);
            if mp_active {
                sift_scpool_close(&raw mut mp_pool);
            }
            let _ = sift_rs_f2a_pcw_close(&raw mut out_pcw);
            let _ = sift_rs_f2a_pcw_close(v.pcw);
            sift_scsort_close(&mut *homes_parts);
            let _ = sift_rs_f2a_mpost_close(v.mpost);
            if fin_res.is_ok() {
                *stp = ptr::null_mut();
            }
            fin_res
        })();
        drop(_run_mcxt);
        res
    }
}
