use super::*;
use crate::cube::views::PartMap;
fn live_rows(sp: &SiftBuildSpecSnapC, h: &SiftScopeGranHeadC, out: &mut u32) -> Result<(), sift_host::SiftError> {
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
fn part_idx_in(parts: &[SiftScopePartMapEntryC], gidx: u32) -> u32 {
    parts.partition_point(|p| p.base_granule_idx + p.ngranules <= gidx) as u32
}
fn part_gen_in(parts: &[SiftScopePartMapEntryC], nparts: u32, gidx: u32) -> u64 {
    let lo = part_idx_in(parts, gidx);
    if lo < nparts { parts[lo as usize].part_gen } else { 0 }
}
pub unsafe fn sift_rs_f2a_scope_build_on_granule(
    b: &mut crate::cube::abi::RustScopeBuild,
    src: &crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sp = bld_spec(b);
        let dual = (sp.flags & SIFT_SMETA_DUAL_EXCL) != 0;
        b.caller = sift_pg_base::pg::mcxt_current();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(b.acc_cx);
        let mut status = sift_pg_base::pg::check_interrupts();
        if !status.is_ok() {
            return status;
        }
        let mut h = SiftScopeGranHeadC::default();
        let (mut active_gen, mut active_part_id, mut has_source) = (0u64, 0u64, false);
        let mut has_write_owners = false;
        sift_f2a_mcxt_reset(b.gran_cx);
        b.in_granule = true;
        sift_f2a_bld_source_active(&*b, &mut active_gen, &mut active_part_id, &mut has_source, &mut has_write_owners);
        b.cur_part_id = if b.has_part_ids {
            if has_write_owners {
                active_part_id
            } else {
                PartMap::from_raw(b.parts, b.part_ids, b.nparts).part_id(None, gidx)
            }
        } else {
            0
        };
        b.cur_part_gen = if sp.l1_full_shape {
            part_gen_in(sift_pg_base::guard::opt_slice(b.parts, b.nparts as usize), b.nparts, gidx)
        } else {
            0
        };
        sift_em_set_part(b.em.as_mut(), b.cur_part_id);
        let _prev_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(b.caller);
        status = src.head(gidx).map(|head| h = head);
        drop(_prev_mcxt);
        if !status.is_ok() {
            b.in_granule = false;
            return status;
        }
        b.stats_core[CUBE_GRANULES] += 1;
        if h.nrows > 0 && (sp.flags & SIFT_SMETA_CLUSTERED_PP) != 0 {
            status = sift_rs_f2a_homes_runs(&mut b.homes, src, gidx, &h, sift_pg_base::pg::context(b.caller));
            if status.is_ok() {
                let pgen = if has_source {
                    active_gen
                } else {
                    part_gen_in(sift_pg_base::guard::opt_slice(b.parts, b.nparts as usize), b.nparts, gidx)
                };
                status = sift_rs_f2a_homes_keep_part(&mut b.homes, pgen);
            }
        }
        if status.is_ok()
            && sbld_mpost_want(b, gidx)
            && ((sp.flags & SIFT_SMETA_CLUSTERED_PP) != 0
                || (h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max))
        {
            let homes = if (sp.flags & SIFT_SMETA_CLUSTERED_PP) != 0 { &raw const b.homes } else { ptr::null() };
            status = sift_rs_f2a_mpost_note_granule(
                &mut b.mpost,
                b.cur_part_id,
                gidx,
                &h,
                None,
                homes.as_ref(),
                sift_pg_base::pg::context(b.caller),
            );
        }
        let mut nlive = 0u32;
        if status.is_ok() {
            status = live_rows(&sp, &h, &mut nlive);
        }
        if status.is_ok() {
            if h.nrows == 0 || (nlive == 0 && !dual) {
                b.stats_core[ST_SKIPPED] += 1;
            } else if nlive == 0 && dual {
                let mut owners = crate::f2::cube::empty_owners();
                let (mut first, mut found) = (0u32, false);
                if h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max {
                    status = first_owner(&*b.pm, h.member.min, &mut owners, &mut first, &mut found);
                }
                if status.is_ok() {
                    if found {
                        status = granule_whole(b, &sp, src, gidx, &h, owners, first, true);
                    } else {
                        let mut _t = false;
                        status = granule_cut(b, &sp, src, gidx, &h, u32::MAX, &mut _t);
                    }
                }
                if status.is_ok() {
                    b.stats_core[ST_SKIPPED] += 1;
                }
            } else if sp.row_filter || nlive < h.nrows || h.nabsorbed > 0 {
                let mut touched = false;
                status = granule_cut(b, &sp, src, gidx, &h, u32::MAX, &mut touched);
                if status.is_ok() {
                    b.stats_core[if touched { ST_IMPURE } else { ST_SKIPPED }] += 1;
                }
            } else if h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max {
                let mut owners = crate::f2::cube::empty_owners();
                let (mut first, mut found) = (0u32, false);
                status = first_owner(&*b.pm, h.member.min, &mut owners, &mut first, &mut found);
                if status.is_ok() {
                    if found {
                        b.stats_core[ST_PURE] += 1;
                        status = granule_whole(b, &sp, src, gidx, &h, owners, first, false);
                    } else {
                        if em_want(b, gidx) && sbld_em_in_shard(&sp, h.member.min) {
                            status = em_fold_granule(b, &sp, src, gidx, &h, None, 0);
                        }
                        if status.is_ok() {
                            b.stats_core[ST_SKIPPED] += 1;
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
                    status = spm_key_ordinal_res(&*b.pm, h.key.min, &mut ord);
                }
                if status.is_ok() && (sp.flags & SIFT_SMETA_CLUSTERED_11) != 0 {
                    status = sift_rs_f2a_homes_runs(&mut b.homes, src, gidx, &h, sift_pg_base::pg::context(b.caller));
                }
                let (mut fit, o) = (0u32, ord as u32);
                if status.is_ok() {
                    status = sift_rs_f2a_homes_fit(&b.homes, &*b.pm, o, &mut fit);
                }
                if status.is_ok() && ord >= 0 && (fit & SIFT_HOMES_LACK) == 0 {
                    b.stats_core[ST_PURE] += 1;
                    let empty_ow = crate::f2::cube::empty_owners();
                    status = granule_whole(b, &sp, src, gidx, &h, empty_ow, o, false);
                }
                if status.is_ok() {
                    if fit != 0 {
                        b.stats_core[ST_IMPURE] += 1;
                        let skip = if (fit & SIFT_HOMES_LACK) != 0 { u32::MAX } else { o };
                        let mut _t = false;
                        status = granule_cut(b, &sp, src, gidx, &h, skip, &mut _t);
                    } else {
                        if ord < 0 {
                            b.stats_core[ST_SKIPPED] += 1;
                        }
                        if em_want(b, gidx) {
                            status = em_fold_rows(b, &sp, src, gidx);
                        }
                    }
                }
            } else {
                let mut hits_range = true;
                if h.member.has_min_max {
                    status = sift_rs_f2a_spm_range_hits(&*b.pm, h.member.min, h.member.max, &mut hits_range);
                }
                if status.is_ok() && h.member.has_min_max && !hits_range {
                    if sbld_mpost_want(b, gidx) && (sp.flags & SIFT_SMETA_CLUSTERED_PP) == 0 {
                        status = sift_rs_f2a_mpost_note_granule(
                            &mut b.mpost,
                            b.cur_part_id,
                            gidx,
                            &h,
                            Some(src),
                            None,
                            sift_pg_base::pg::context(b.caller),
                        );
                    }
                    if status.is_ok() {
                        b.stats_core[ST_SKIPPED] += 1;
                        if em_want(b, gidx) {
                            status = em_fold_rows(b, &sp, src, gidx);
                        }
                    }
                } else if status.is_ok() {
                    b.stats_core[ST_IMPURE] += 1;
                    let mut _t = false;
                    status = granule_cut(b, &sp, src, gidx, &h, u32::MAX, &mut _t);
                }
            }
        }
        if status.is_ok() {
            b.run_granules += 1;
            b.in_granule = false;
            status = sift_rs_f2a_sbld_enforce_budget(&mut *b);
        } else {
            b.in_granule = false;
        }
        drop(_mcxt);
        status
    }
}
pub(crate) unsafe fn build_pass_common(
    b: &mut crate::cube::abi::RustScopeBuild,
    src: &crate::cube::abi::SiftScopeGranSourceC,
    gidx: Option<&[u32]>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let total_g = b.total_granules;
        let count = match gidx {
            Some(indices) => indices.len() as u32,
            None => total_g,
        };
        let gran_at = |idx: u32| -> u32 {
            match gidx {
                Some(indices) => indices[idx as usize],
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
            total += u64::from(src.head(gi)?.nrows);
        }
        sift_f2a_bld_progress_phase(c"scan".as_ptr(), total);
        let has_preagg = src.has_members();
        let mut i = 0u32;
        loop {
            if i >= count {
                break;
            }
            let gi = gran_at(i);
            if has_preagg {
                let (nparts, parts) = (b.nparts, b.parts);
                let lo = part_idx_in(sift_pg_base::guard::opt_slice(parts, nparts as usize), gi);
                if lo < nparts {
                    let p = &sift_pg_base::guard::opt_slice(parts, nparts as usize)[lo as usize];
                    let spans_part = p.base_granule_idx == gi
                        && p.ngranules > 0
                        && (gidx.is_none()
                            || (i + p.ngranules <= count && gran_at(i + p.ngranules - 1) == gi + p.ngranules - 1));
                    if spans_part {
                        if sift_rs_f2a_scope_build_try_preagg_part(&mut *b, src, gi, p.ngranules)? {
                            for j in 0..p.ngranules {
                                sift_f2a_bld_progress_rows(u64::from(src.head(gran_at(i + j))?.nrows));
                            }
                            i += p.ngranules;
                            continue;
                        }
                    }
                }
            }
            let h = src.head(gi)?;
            sift_rs_f2a_scope_build_on_granule(b, src, gi)?;
            sift_f2a_bld_progress_rows(u64::from(h.nrows));
            i += 1;
        }
        Ok(())
    }
}
