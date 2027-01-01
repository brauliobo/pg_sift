use super::*;
use sift_pg_base::zero::FromZeros;
unsafe fn rebuild_affected_em(
    job: *const crate::cube::abi::RustRefreshJob,
    snap: &SiftRefreshJobSnapC,
    sinfo: &SiftRefreshSpecInfoC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    affected: Option<&[i64]>,
    scan_bits: &[u64],
    pool_inline: u64,
    out_pool: &mut SiftScopePoolC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        let has_time = sinfo.time_leaf >= 0;
        let dual = (sinfo.flags & SIFT_SMETA_DUAL_EXCL) != 0;
        let filt = (sinfo.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0;
        let cur_cx = sift_host_current_mcxt();
        let (mut em_cx, mut gcx) = (ptr::null_mut(), ptr::null_mut());
        sift_f2a_allocset_create(sift_pg_base::pg::context(cur_cx), c"scope refresh em".as_ptr(), &mut em_cx)?;
        let st =
            sift_f2a_allocset_create(sift_pg_base::pg::context(em_cx), c"scope refresh em gran".as_ptr(), &mut gcx);
        if !st.is_ok() {
            sift_f2a_mcxt_delete(em_cx);
            return st;
        }
        let bin_cut = if sinfo.bin_cut_ptr.is_null() {
            None
        } else {
            Some(sift_pg_base::guard::opt_slice(sinfo.bin_cut_ptr, crate::f2::cube::abi::SIFT_SCOPE_MEAS_CAP as usize))
        };
        let mut acc =
            match sift_rs_f2a_em_begin(sift_pg_base::pg::context(em_cx), sinfo.shape, bin_cut, sinfo.em_budget, 0) {
                Ok(acc) => acc,
                Err(e) => {
                    sift_f2a_mcxt_delete(em_cx);
                    return Err(e);
                }
            };
        let (has_rows, has_cube) = src.as_ref().map_or((false, false), |src| (src.has_rows(), src.has_cube()));
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        let mut aborted_no_rows = false;
        for (w, &bits_init) in scan_bits.iter().enumerate() {
            let mut bits = bits_init;
            while bits != 0 {
                let g = (w as u32) * 64 + bits.trailing_zeros();
                bits &= bits - 1;
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
                status = sift_pg_base::pg::check_interrupts();
                if status.is_ok() {
                    if !snap.part_ids.is_null() {
                        let pid = sift_scope_part_id_in(snap.parts, snap.base_order, snap.part_ids, snap.nparts, g);
                        sift_em_set_part(Some(acc.as_mut()), pid);
                    }
                    let head = (*src).head(g);
                    if let Err(e) = head {
                        status = Err(e);
                    } else if let Ok(h) = head {
                        if h.nrows > 0 {
                            let single_mem =
                                h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max;
                            let all_live = !filt || (h.has_filter_zone && h.filter.nnull == h.nrows);
                            let all_excl = filt && h.has_filter_zone && h.filter.nnull == 0;
                            let mut handled = false;
                            if single_mem && affected.is_some_and(|a| a.binary_search(&h.member.min).is_err()) {
                                handled = true;
                            } else if single_mem && !sinfo.row_filter && has_cube && (all_live || (dual && all_excl)) {
                                match em_fold_whole(acc.as_mut(), &*src, g, &h, has_time, u8::from(all_excl), has_rows)
                                {
                                    Ok(did) => {
                                        handled = did;
                                        if handled {
                                            sift_f2a_rjob_add_stats(&mut *job.cast_mut(), 0, 0, 0, u64::from(h.nrows));
                                        }
                                    }
                                    Err(e) => status = Err(e),
                                }
                            }
                            if status.is_ok() && !handled && (!all_excl || dual) && !has_rows {
                                aborted_no_rows = true;
                            } else if status.is_ok() && !handled && (!all_excl || dual) {
                                let mut rows: SiftScopeRowsFullC = FromZeros::new_zeroed();
                                let rows = {
                                    (*&raw mut rows).want_filter = filt || sinfo.row_filter;
                                    &mut rows
                                };
                                status = (*src).rows(g, rows);
                                if status.is_ok() {
                                    let rb = rows.as_rows();
                                    sift_f2a_rjob_add_stats(&mut *job.cast_mut(), 0, 0, 0, u64::from(rb.n));
                                    for r in 0..rb.n {
                                        let ri = r as usize;
                                        let excl = !rb.excluded.is_null() && {
                                            sift_pg_base::guard::opt_slice(rb.excluded, rb.n as usize)[ri] != 0
                                        };
                                        if !rb.member_null.is_null()
                                            && sift_pg_base::guard::opt_slice(rb.member_null, rb.n as usize)[ri] != 0
                                        {
                                            continue;
                                        }
                                        if excl && !dual {
                                            continue;
                                        }
                                        let mem = sift_pg_base::guard::opt_slice(rb.member, rb.n as usize)[ri];
                                        if affected.is_some_and(|a| a.binary_search(&mem).is_err()) {
                                            continue;
                                        }
                                        status =
                                            sift_rs_f2a_em_add_row_map(Some(acc.as_mut()), mem, rb, r, u8::from(excl));
                                        if !status.is_ok() {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                drop(_mcxt);
                sift_f2a_mcxt_reset(gcx);
                if !status.is_ok() || aborted_no_rows {
                    break;
                }
            }
            if !status.is_ok() || aborted_no_rows {
                break;
            }
        }
        if !status.is_ok() || aborted_no_rows {
            sift_em_drop(Some(acc.as_mut()));
            sift_f2a_mcxt_delete(em_cx);
            return status;
        }
        let st = crate::cube::pool::sift_rs_f2a_scpool_init_blk(
            out_pool,
            sift_pg_base::pg::context(cur_cx),
            pool_inline,
            crate::f2::cube::abi::SIFT_SCOPE_POOL_BLK,
            crate::f2::cube::abi::SIFT_SCOPE_SPILL_SLOTS,
        );
        if !st.is_ok() {
            sift_em_drop(Some(acc.as_mut()));
            sift_f2a_mcxt_delete(em_cx);
            return st;
        }
        let fin = sift_rs_f2a_em_finish(acc.as_mut(), &mut *out_pool);
        let ok = fin.as_ref().copied().unwrap_or(false);
        if fin.is_err() || !ok {
            sift_scpool_close(out_pool);
        }
        sift_f2a_mcxt_delete(em_cx);
        *ok_out = fin?;
        Ok(())
    }
}
unsafe fn finish_em_merge_into_pool(
    sinfo: &SiftRefreshSpecInfoC,
    fresh: &SiftScopeMetaC,
    added_grans: u64,
    pool_inline: u64,
    out_pool: &mut SiftScopePoolC,
    rebuilt_pool: &mut SiftScopePoolC,
    have_rebuilt: bool,
    ok_out: &mut bool,
    old_em: Option<Section<'_>>,
    opts: &EmMerge<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut secs: Vec<Section<'_>> = old_em.into_iter().collect();
        if have_rebuilt {
            let rlen = rebuilt_pool.len;
            if rlen > 0 {
                secs.push(sift_scpool_section(rebuilt_pool));
            }
        }
        if added_grans > 0 && !fresh.entity_month.is_empty() {
            secs.push(fresh.entity_month.get());
        }
        let cur_cx = sift_host_current_mcxt();
        if let Err(e) = crate::cube::pool::sift_rs_f2a_scpool_init_blk(
            out_pool,
            sift_pg_base::pg::context(cur_cx),
            pool_inline,
            crate::f2::cube::abi::SIFT_SCOPE_POOL_BLK,
            crate::f2::cube::abi::SIFT_SCOPE_SPILL_SLOTS,
        ) {
            if have_rebuilt {
                sift_scpool_close(rebuilt_pool);
            }
            return Err(e);
        }
        out_pool.borrow_source = sinfo.output.borrow_source();
        let res = em_merge_sections(&secs, opts, out_pool);
        if have_rebuilt {
            sift_scpool_close(rebuilt_pool);
        }
        res?;
        *ok_out = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_refresh_part_local_em(
    job: *const crate::cube::abi::RustRefreshJob,
    fresh: &SiftScopeMetaC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    added_grans: u64,
    pool_inline: u64,
    out_pool: &mut SiftScopePoolC,
    repair_all: bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        let mut snap: SiftRefreshJobSnapC = FromZeros::new_zeroed();
        let mut sinfo: SiftRefreshSpecInfoC = FromZeros::new_zeroed();
        let (snap, sinfo) = {
            sift_f2a_rjob_get(&*job, &mut snap);
            sift_f2a_rjob_spec_info(&*job, &mut sinfo);
            (snap, sinfo)
        };
        let nwords = (u64::from(snap.all_lo).div_ceil(64) as usize).max(1);
        let mut scan_bits = vec![0u64; nwords];
        let mut any_live_dirty = false;
        for (p, pe) in sift_pg_base::guard::opt_slice(snap.parts, snap.nparts as usize).iter().enumerate() {
            if pe.part_gen == 0 || pe.base_granule_idx >= snap.all_lo {
                continue;
            }
            if !repair_all {
                let pid = sift_pg_base::guard::opt_slice(snap.part_ids, snap.nparts as usize)[p];
                if pid == 0
                    || !sift_u64_in_sorted(
                        sift_pg_base::guard::opt_slice(snap.dirty_part_ids, (snap.ndirty_part_ids) as usize),
                        snap.ndirty_part_ids,
                        pid,
                    )
                {
                    continue;
                }
            }
            let end = (pe.base_granule_idx + pe.ngranules).min(snap.all_lo);
            for g in pe.base_granule_idx..end {
                bit_set(&mut scan_bits, g);
                any_live_dirty = true;
            }
        }
        let dirty_parts = sift_pg_base::guard::opt_slice(snap.dirty_part_ids, snap.ndirty_part_ids as usize);
        let mut rebuilt_pool = SiftScopePoolC::new_zeroed();
        let mut have_rebuilt = false;
        if any_live_dirty {
            rebuild_affected_em(
                job,
                &snap,
                &sinfo,
                src,
                None,
                &scan_bits,
                pool_inline,
                &mut rebuilt_pool,
                &mut have_rebuilt,
            )?;
            if !have_rebuilt {
                return Ok(());
            }
        }
        finish_em_merge_into_pool(
            &sinfo,
            fresh,
            added_grans,
            pool_inline,
            &mut *out_pool,
            &mut rebuilt_pool,
            have_rebuilt,
            ok_out,
            (!repair_all).then(|| (&*snap.old).entity_month.get()),
            &EmMerge { drop_parts: if repair_all { &[] } else { dirty_parts }, ..Default::default() },
        )
    }
}
pub(crate) unsafe fn sift_rs_f2a_refresh_partial_em(
    job: *const crate::cube::abi::RustRefreshJob,
    fresh: &SiftScopeMetaC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    live_old_grans: u64,
    added_grans: u64,
    pool_inline: u64,
    out_pool: &mut SiftScopePoolC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        let mut snap: SiftRefreshJobSnapC = FromZeros::new_zeroed();
        let mut sinfo: SiftRefreshSpecInfoC = FromZeros::new_zeroed();
        let (snap, sinfo) = {
            sift_f2a_rjob_get(&*job, &mut snap);
            sift_f2a_rjob_spec_info(&*job, &mut sinfo);
            (snap, sinfo)
        };
        let oldr = &*snap.old;
        let old_em = em_read_header(oldr.entity_month.get())?;
        if !snap.part_ids.is_null() && snap.ndirty_part_ids > 0 {
            if old_em.is_some_and(|hdr| hdr.npart_ids > 0) {
                return sift_rs_f2a_refresh_part_local_em(
                    job,
                    fresh,
                    src,
                    added_grans,
                    pool_inline,
                    &mut *out_pool,
                    false,
                    ok_out,
                );
            }
        }
        let old_entries = old_em.map_or(0, |hdr| hdr.nentries);
        let mut affected = Vec::new();
        let cok = em_collect_affected_ents(&snap, fresh, added_grans, &mut affected)?;
        if !cok {
            return Ok(());
        }
        if affected.len() > EM_AFFECTED_CAP
            || (live_old_grans > 256 && old_entries > 0 && (affected.len() as u64) * 4 > u64::from(old_entries))
        {
            return Ok(());
        }
        let mut rebuilt_pool = SiftScopePoolC::new_zeroed();
        let mut have_rebuilt = false;
        if !affected.is_empty() {
            let nwords = (u64::from(snap.all_lo).div_ceil(64) as usize).max(1);
            let mut scan_bits = vec![0u64; nwords];
            let mok = em_mark_affected_granules(&snap, src, &affected, live_old_grans, &mut scan_bits)?;
            if mok {
                rebuild_affected_em(
                    job,
                    &snap,
                    &sinfo,
                    src,
                    Some(&affected),
                    &scan_bits,
                    pool_inline,
                    &mut rebuilt_pool,
                    &mut have_rebuilt,
                )?;
            }
            if !mok || !have_rebuilt {
                if have_rebuilt {
                    sift_scpool_close(&mut rebuilt_pool);
                }
                return Ok(());
            }
        }
        finish_em_merge_into_pool(
            &sinfo,
            fresh,
            added_grans,
            pool_inline,
            &mut *out_pool,
            &mut rebuilt_pool,
            have_rebuilt,
            ok_out,
            Some(oldr.entity_month.get()),
            &EmMerge { drop_ents: &affected, ..Default::default() },
        )
    }
}
/* ---- In-place section patching (sift_refresh_try_patch) ---- */
