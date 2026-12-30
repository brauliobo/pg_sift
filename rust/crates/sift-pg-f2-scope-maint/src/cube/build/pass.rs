use super::*;
fn live_rows(
    sp: &SiftBuildSpecSnapC,
    h: &SiftScopeGranHeadC,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    if (sp.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) == 0 {
        *out = h.nrows - h.nabsorbed;
        return Ok(());
    }
    if !h.has_filter_zone {
        return Err(crate::err_of(
            SiftStatus::ErrInvariant,
            "scope build: a granule of a null filtered scope has the zone of its filter leaf",
        ));
    }
    *out = h.filter.nnull;
    Ok(())
}
unsafe fn part_idx_in(parts: *const SiftScopePartMapEntryC, nparts: u32, gidx: u32) -> u32 {
    unsafe { sift_pg_base::guard::opt_slice(parts, nparts as usize) }
        .partition_point(|p| p.base_granule_idx + p.ngranules <= gidx) as u32
}
unsafe fn part_gen_in(parts: *const SiftScopePartMapEntryC, nparts: u32, gidx: u32) -> u64 {
    unsafe {
        let lo = part_idx_in(parts, nparts, gidx);
        if lo < nparts {
            sift_pg_base::guard::opt_slice(parts, nparts as usize)[lo as usize].part_gen
        } else {
            0
        }
    }
}
pub unsafe fn sift_rs_f2a_scope_build_on_granule(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (v, sp) = {
            let v = bld_view(&mut *b);
            let sp = bld_spec(&v);
            (v, sp)
        };
        let dual = (sp.flags & SIFT_SMETA_DUAL_EXCL) != 0;
        *v.caller_ptr = sift_pg_base::pg::mcxt_current();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(v.acc_cx);
        let mut status = sift_pg_base::pg::check_interrupts();
        if !status.is_ok() {
            return status;
        }
        let mut h = SiftScopeGranHeadC::default();
        let (mut active_gen, mut active_part_id, mut has_source) = (0u64, 0u64, false);
        let mut has_write_owners = false;
        sift_f2a_mcxt_reset(v.gran_cx);
        *v.in_granule = true;
        sift_f2a_bld_source_active(
            &*b,
            &mut active_gen,
            &mut active_part_id,
            &mut has_source,
            &mut has_write_owners,
        );
        *v.cur_part_id = if *v.has_part_ids {
            if has_write_owners {
                active_part_id
            } else {
                sift_scope_part_id_in(*v.parts_ptr, ptr::null(), *v.part_ids_ptr, *v.nparts, gidx)
            }
        } else {
            0
        };
        *v.cur_part_gen = if sp.l1_full_shape {
            part_gen_in(*v.parts_ptr, *v.nparts, gidx)
        } else {
            0
        };
        sift_em_set_part(*v.em_ptr, *v.cur_part_id);
        let _prev_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(*v.caller_ptr);
        status = sift_f2a_gran_source_head(src, gidx, &mut h);
        drop(_prev_mcxt);
        if !status.is_ok() {
            *v.in_granule = false;
            return status;
        }
        sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[CUBE_GRANULES] += 1;
        if h.nrows > 0 && (sp.flags & SIFT_SMETA_CLUSTERED_PP) != 0 {
            status = sift_rs_f2a_homes_runs(&mut *v.homes, src, gidx, &h, *v.caller_ptr);
            if status.is_ok() {
                let pgen = if has_source {
                    active_gen
                } else {
                    part_gen_in(*v.parts_ptr, *v.nparts, gidx)
                };
                status = sift_rs_f2a_homes_keep_part(&mut *v.homes, pgen);
            }
        }
        if status.is_ok()
            && sbld_mpost_want(&v, gidx)
            && ((sp.flags & SIFT_SMETA_CLUSTERED_PP) != 0
                || (h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max))
        {
            let homes = if (sp.flags & SIFT_SMETA_CLUSTERED_PP) != 0 {
                v.homes.cast_const()
            } else {
                ptr::null()
            };
            status = sift_rs_f2a_mpost_note_granule(
                v.mpost,
                *v.cur_part_id,
                gidx,
                &h,
                ptr::null(),
                homes,
                *v.caller_ptr,
            );
        }
        let mut nlive = 0u32;
        if status.is_ok() {
            status = live_rows(&sp, &h, &mut nlive);
        }
        if status.is_ok() {
            if h.nrows == 0 || (nlive == 0 && !dual) {
                sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_SKIPPED] += 1;
            } else if nlive == 0 && dual {
                let mut owners = crate::f2::cube::empty_owners();
                let (mut first, mut found) = (0u32, false);
                if h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max {
                    status = first_owner(v.pm, h.member.min, &mut owners, &mut first, &mut found);
                }
                if status.is_ok() {
                    if found {
                        status = granule_whole(b, &v, &sp, src, gidx, &h, owners, first, true);
                    } else {
                        let mut _t = false;
                        status = granule_cut(b, &v, &sp, src, gidx, &h, u32::MAX, &mut _t);
                    }
                }
                if status.is_ok() {
                    sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_SKIPPED] += 1;
                }
            } else if sp.row_filter || nlive < h.nrows || h.nabsorbed > 0 {
                let mut touched = false;
                status = granule_cut(b, &v, &sp, src, gidx, &h, u32::MAX, &mut touched);
                if status.is_ok() {
                    *v.stats_core
                        .add(if touched { ST_IMPURE } else { ST_SKIPPED }) += 1;
                }
            } else if h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max {
                let mut owners = crate::f2::cube::empty_owners();
                let (mut first, mut found) = (0u32, false);
                status = first_owner(v.pm, h.member.min, &mut owners, &mut first, &mut found);
                if status.is_ok() {
                    if found {
                        sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_PURE] += 1;
                        status = granule_whole(b, &v, &sp, src, gidx, &h, owners, first, false);
                    } else {
                        if em_want(&v, gidx) && sbld_em_in_shard(&sp, h.member.min) {
                            status = em_fold_granule(&v, &sp, src, gidx, &h, ptr::null(), 0);
                        }
                        if status.is_ok() {
                            sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_SKIPPED] += 1;
                        }
                    }
                }
            } else if (sp.flags & SIFT_SMETA_CLUSTERED) != 0
                && h.has_key_zone
                && h.key.nnull == 0
                && h.key.min == h.key.max
            {
                let mut ord = -1i32;
                if h.key.min != SIFT_SCOPE_UNASSIGNED_KEY {
                    status = spm_key_ordinal_res(&*v.pm, h.key.min, &mut ord);
                }
                if status.is_ok() && (sp.flags & SIFT_SMETA_CLUSTERED_11) != 0 {
                    status = sift_rs_f2a_homes_runs(&mut *v.homes, src, gidx, &h, *v.caller_ptr);
                }
                let (mut fit, o) = (0u32, ord as u32);
                if status.is_ok() {
                    status = sift_rs_f2a_homes_fit(&*v.homes, v.pm, o, &mut fit);
                }
                if status.is_ok() && ord >= 0 && (fit & SIFT_HOMES_LACK) == 0 {
                    sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_PURE] += 1;
                    let empty_ow = crate::f2::cube::empty_owners();
                    status = granule_whole(b, &v, &sp, src, gidx, &h, empty_ow, o, false);
                }
                if status.is_ok() {
                    if fit != 0 {
                        sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_IMPURE] += 1;
                        let skip = if (fit & SIFT_HOMES_LACK) != 0 {
                            u32::MAX
                        } else {
                            o
                        };
                        let mut _t = false;
                        status = granule_cut(b, &v, &sp, src, gidx, &h, skip, &mut _t);
                    } else {
                        if ord < 0 {
                            sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_SKIPPED] += 1;
                        }
                        if em_want(&v, gidx) {
                            status = em_fold_rows(&v, &sp, src, gidx);
                        }
                    }
                }
            } else {
                let mut hits_range = true;
                if h.member.has_min_max {
                    status = sift_rs_f2a_spm_range_hits(
                        v.pm,
                        h.member.min,
                        h.member.max,
                        &mut hits_range,
                    );
                }
                if status.is_ok() && h.member.has_min_max && !hits_range {
                    if sbld_mpost_want(&v, gidx) && (sp.flags & SIFT_SMETA_CLUSTERED_PP) == 0 {
                        status = sift_rs_f2a_mpost_note_granule(
                            v.mpost,
                            *v.cur_part_id,
                            gidx,
                            &h,
                            src,
                            ptr::null(),
                            *v.caller_ptr,
                        );
                    }
                    if status.is_ok() {
                        sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_SKIPPED] += 1;
                        if em_want(&v, gidx) {
                            status = em_fold_rows(&v, &sp, src, gidx);
                        }
                    }
                } else if status.is_ok() {
                    sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_IMPURE] += 1;
                    let mut _t = false;
                    status = granule_cut(b, &v, &sp, src, gidx, &h, u32::MAX, &mut _t);
                }
            }
        }
        if status.is_ok() {
            *v.run_granules += 1;
            *v.in_granule = false;
            status = sift_rs_f2a_sbld_enforce_budget(b);
        } else {
            *v.in_granule = false;
        }
        drop(_mcxt);
        status
    }
}
pub unsafe fn sift_rs_f2a_scope_build_pass2(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
) -> Result<(), sift_host::SiftError> {
    unsafe { build_pass_common(b, src, None) }
}
unsafe fn build_pass_common(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: Option<(*const u32, u32)>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let v = bld_view(&mut *b);
        let total_g = *v.total_granules;
        let count = match gidx {
            Some((_, n)) => n,
            None => total_g,
        };
        let gran_at = |idx: u32| -> u32 {
            match gidx {
                Some((ptr, n)) => sift_pg_base::guard::opt_slice(ptr, n as usize)[idx as usize],
                None => idx,
            }
        };
        let mut total = 0u64;
        for i in 0..count {
            sift_pg_base::pg::check_interrupts()?;
            let gi = gran_at(i);
            if gidx.is_some() && (gi >= total_g || (i > 0 && gran_at(i - 1) >= gi)) {
                return Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "scope build: a granule list that is not ascending or out of the parts",
                ));
            }
            let mut h = SiftScopeGranHeadC::default();
            sift_f2a_gran_source_head(src, gi, &mut h)?;
            total += u64::from(h.nrows);
        }
        sift_f2a_bld_progress_phase(c"scan".as_ptr(), total);
        let has_preagg = sift_f2a_bld_src_has_preagg(&*src);
        let mut i = 0u32;
        loop {
            if i >= count {
                break;
            }
            let gi = gran_at(i);
            if has_preagg {
                let (nparts, parts) = (*v.nparts, *v.parts_ptr);
                let lo = part_idx_in(parts, nparts, gi);
                if lo < nparts {
                    let p = &sift_pg_base::guard::opt_slice(parts, nparts as usize)[lo as usize];
                    let spans_part = p.base_granule_idx == gi
                        && p.ngranules > 0
                        && (gidx.is_none()
                            || (i + p.ngranules <= count
                                && gran_at(i + p.ngranules - 1) == gi + p.ngranules - 1));
                    if spans_part {
                        let mut ok = false;
                        sift_rs_f2a_scope_build_try_preagg_part(b, src, gi, p.ngranules, &mut ok)?;
                        if ok {
                            for j in 0..p.ngranules {
                                let mut h = SiftScopeGranHeadC::default();
                                sift_f2a_gran_source_head(src, gran_at(i + j), &mut h)?;
                                sift_f2a_bld_progress_rows(u64::from(h.nrows));
                            }
                            i += p.ngranules;
                            continue;
                        }
                    }
                }
            }
            let mut h = SiftScopeGranHeadC::default();
            sift_f2a_gran_source_head(src, gi, &mut h)?;
            sift_rs_f2a_scope_build_on_granule(b, src, gi)?;
            sift_f2a_bld_progress_rows(u64::from(h.nrows));
            i += 1;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_scope_build_pass_list(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: *const u32,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { build_pass_common(b, src, Some((gidx, n))) }
}
