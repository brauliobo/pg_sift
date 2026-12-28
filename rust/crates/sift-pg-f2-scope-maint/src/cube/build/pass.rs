use super::*;
fn live_rows(
    sp: &SiftBuildSpecSnapC,
    h: &SiftScopeGranHeadC,
    out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if (sp.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) == 0 {
        *out = h.nrows - h.nabsorbed;
        return SiftStatus::Ok;
    }
    if !h.has_filter_zone {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope build: a granule of a null filtered scope has the zone of its filter leaf",
        );
    }
    *out = h.filter.nnull;
    SiftStatus::Ok
}
unsafe fn part_idx_in(parts: *const SiftScopePartMapEntryC, nparts: u32, gidx: u32) -> u32 {
    let (mut lo, mut span) = (0u32, nparts);
    while span > 0 {
        let half = span >> 1;
        let mid = lo + half;
        let p = unsafe { &*parts.add(mid as usize) };
        if p.base_granule_idx + p.ngranules <= gidx {
            lo = mid + 1;
            span -= half + 1;
        } else {
            span = half;
        }
    }
    lo
}
unsafe fn part_gen_in(parts: *const SiftScopePartMapEntryC, nparts: u32, gidx: u32) -> u64 {
    unsafe {
        let lo = part_idx_in(parts, nparts, gidx);
        if lo < nparts {
            (*parts.add(lo as usize)).part_gen
        } else {
            0
        }
    }
}
pub unsafe fn sift_rs_f2a_scope_build_on_granule(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (v, sp) = {
            let v = bld_view(&mut *b);
            let sp = bld_spec(&v);
            (v, sp)
        };
        let dual = (sp.flags & SIFT_SMETA_DUAL_EXCL) != 0;
        let old_cx = sift_f2a_mcxt_switch(v.acc_cx);
        *v.caller_ptr = old_cx;
        let mut status = sift_host_check_interrupts(err);
        if !status.is_ok() {
            sift_f2a_mcxt_switch(old_cx);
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
        let prev = sift_f2a_mcxt_switch(*v.caller_ptr);
        status = sift_f2a_gran_source_head(src, gidx, &mut h, err);
        sift_f2a_mcxt_switch(prev);
        if !status.is_ok() {
            *v.in_granule = false;
            sift_f2a_mcxt_switch(old_cx);
            return status;
        }
        *v.stats_core.add(CUBE_GRANULES) += 1;
        if h.nrows > 0 && (sp.flags & SIFT_SMETA_CLUSTERED_PP) != 0 {
            status = sift_rs_f2a_homes_runs(&mut *v.homes, src, gidx, &h, *v.caller_ptr, err);
            if status.is_ok() {
                let pgen = if has_source {
                    active_gen
                } else {
                    part_gen_in(*v.parts_ptr, *v.nparts, gidx)
                };
                status = sift_rs_f2a_homes_keep_part(&mut *v.homes, pgen, err);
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
            status = sift_rs_f2a_mpost_note_granule(SiftRsF2aMpostNoteGranuleArgs {
                a: v.mpost,
                part_id: *v.cur_part_id,
                gidx,
                hr: &h,
                src: ptr::null(),
                homes,
                caller: *v.caller_ptr,
                err,
            });
        }
        let mut nlive = 0u32;
        if status.is_ok() {
            status = live_rows(&sp, &h, &mut nlive, err);
        }
        if status.is_ok() {
            if h.nrows == 0 || (nlive == 0 && !dual) {
                *v.stats_core.add(ST_SKIPPED) += 1;
            } else if nlive == 0 && dual {
                let mut owners = crate::f2::cube::empty_owners();
                let (mut first, mut found) = (0u32, false);
                if h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max {
                    status =
                        first_owner(v.pm, h.member.min, &mut owners, &mut first, &mut found, err);
                }
                if status.is_ok() {
                    if found {
                        status = granule_whole(GranuleWholeArgs {
                            b,
                            v: &v,
                            sp: &sp,
                            src,
                            gidx,
                            h: &h,
                            owners,
                            ord: first,
                            all_excl: true,
                            err,
                        });
                    } else {
                        let mut _t = false;
                        status = granule_cut(GranuleCutArgs {
                            b,
                            v: &v,
                            sp: &sp,
                            src,
                            gidx,
                            h: &h,
                            skip_ord: u32::MAX,
                            touched_out: &mut _t,
                            err,
                        });
                    }
                }
                if status.is_ok() {
                    *v.stats_core.add(ST_SKIPPED) += 1;
                }
            } else if sp.row_filter || nlive < h.nrows || h.nabsorbed > 0 {
                let mut touched = false;
                status = granule_cut(GranuleCutArgs {
                    b,
                    v: &v,
                    sp: &sp,
                    src,
                    gidx,
                    h: &h,
                    skip_ord: u32::MAX,
                    touched_out: &mut touched,
                    err,
                });
                if status.is_ok() {
                    *v.stats_core
                        .add(if touched { ST_IMPURE } else { ST_SKIPPED }) += 1;
                }
            } else if h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max {
                let mut owners = crate::f2::cube::empty_owners();
                let (mut first, mut found) = (0u32, false);
                status = first_owner(v.pm, h.member.min, &mut owners, &mut first, &mut found, err);
                if status.is_ok() {
                    if found {
                        *v.stats_core.add(ST_PURE) += 1;
                        status = granule_whole(GranuleWholeArgs {
                            b,
                            v: &v,
                            sp: &sp,
                            src,
                            gidx,
                            h: &h,
                            owners,
                            ord: first,
                            all_excl: false,
                            err,
                        });
                    } else {
                        if em_want(&v, gidx) && sbld_em_in_shard(&sp, h.member.min) {
                            status = em_fold_granule(EmFoldGranuleArgs {
                                v: &v,
                                sp: &sp,
                                src,
                                gidx,
                                h: &h,
                                gc: ptr::null(),
                                is_excl: 0,
                                err,
                            });
                        }
                        if status.is_ok() {
                            *v.stats_core.add(ST_SKIPPED) += 1;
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
                    status = spm_key_ordinal_res(&*v.pm, h.key.min, &mut ord, err);
                }
                if status.is_ok() && (sp.flags & SIFT_SMETA_CLUSTERED_11) != 0 {
                    status =
                        sift_rs_f2a_homes_runs(&mut *v.homes, src, gidx, &h, *v.caller_ptr, err);
                }
                let (mut fit, o) = (0u32, ord as u32);
                if status.is_ok() {
                    status = sift_rs_f2a_homes_fit(&*v.homes, v.pm, o, &mut fit, err);
                }
                if status.is_ok() && ord >= 0 && (fit & SIFT_HOMES_LACK) == 0 {
                    *v.stats_core.add(ST_PURE) += 1;
                    let empty_ow = crate::f2::cube::empty_owners();
                    status = granule_whole(GranuleWholeArgs {
                        b,
                        v: &v,
                        sp: &sp,
                        src,
                        gidx,
                        h: &h,
                        owners: empty_ow,
                        ord: o,
                        all_excl: false,
                        err,
                    });
                }
                if status.is_ok() {
                    if fit != 0 {
                        *v.stats_core.add(ST_IMPURE) += 1;
                        let skip = if (fit & SIFT_HOMES_LACK) != 0 {
                            u32::MAX
                        } else {
                            o
                        };
                        let mut _t = false;
                        status = granule_cut(GranuleCutArgs {
                            b,
                            v: &v,
                            sp: &sp,
                            src,
                            gidx,
                            h: &h,
                            skip_ord: skip,
                            touched_out: &mut _t,
                            err,
                        });
                    } else {
                        if ord < 0 {
                            *v.stats_core.add(ST_SKIPPED) += 1;
                        }
                        if em_want(&v, gidx) {
                            status = em_fold_rows(&v, &sp, src, gidx, err);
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
                        err,
                    );
                }
                if status.is_ok() && h.member.has_min_max && !hits_range {
                    if sbld_mpost_want(&v, gidx) && (sp.flags & SIFT_SMETA_CLUSTERED_PP) == 0 {
                        status = sift_rs_f2a_mpost_note_granule(SiftRsF2aMpostNoteGranuleArgs {
                            a: v.mpost,
                            part_id: *v.cur_part_id,
                            gidx,
                            hr: &h,
                            src,
                            homes: ptr::null(),
                            caller: *v.caller_ptr,
                            err,
                        });
                    }
                    if status.is_ok() {
                        *v.stats_core.add(ST_SKIPPED) += 1;
                        if em_want(&v, gidx) {
                            status = em_fold_rows(&v, &sp, src, gidx, err);
                        }
                    }
                } else if status.is_ok() {
                    *v.stats_core.add(ST_IMPURE) += 1;
                    let mut _t = false;
                    status = granule_cut(GranuleCutArgs {
                        b,
                        v: &v,
                        sp: &sp,
                        src,
                        gidx,
                        h: &h,
                        skip_ord: u32::MAX,
                        touched_out: &mut _t,
                        err,
                    });
                }
            }
        }
        if status.is_ok() {
            *v.run_granules += 1;
            *v.in_granule = false;
            status = sift_rs_f2a_sbld_enforce_budget(b, err);
        } else {
            *v.in_granule = false;
        }
        sift_f2a_mcxt_switch(old_cx);
        status
    }
}
pub unsafe fn sift_rs_f2a_scope_build_pass2(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { build_pass_common(b, src, None, err) }
}
unsafe fn build_pass_common(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: Option<(*const u32, u32)>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let v = bld_view(&mut *b);
        let total_g = *v.total_granules;
        let count = match gidx {
            Some((_, n)) => n,
            None => total_g,
        };
        let gran_at = |idx: u32| -> u32 {
            match gidx {
                Some((ptr, _)) => *ptr.add(idx as usize),
                None => idx,
            }
        };
        let mut total = 0u64;
        for i in 0..count {
            crate::try_status!(sift_host_check_interrupts(err));
            let gi = gran_at(i);
            if gidx.is_some() && (gi >= total_g || (i > 0 && gran_at(i - 1) >= gi)) {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope build: a granule list that is not ascending or out of the parts",
                );
            }
            let mut h = SiftScopeGranHeadC::default();
            crate::try_status!(sift_f2a_gran_source_head(src, gi, &mut h, err));
            total += u64::from(h.nrows);
        }
        sift_f2a_bld_progress_phase(c"scan".as_ptr(), total);
        let has_preagg = sift_f2a_bld_src_has_preagg(&*src);
        let mut i = 0u32;
        while i < count {
            let gi = gran_at(i);
            if has_preagg {
                let (nparts, parts) = (*v.nparts, *v.parts_ptr);
                let lo = part_idx_in(parts, nparts, gi);
                if lo < nparts {
                    let p = &*parts.add(lo as usize);
                    let spans_part = p.base_granule_idx == gi
                        && p.ngranules > 0
                        && (gidx.is_none()
                            || (i + p.ngranules <= count
                                && gran_at(i + p.ngranules - 1) == gi + p.ngranules - 1));
                    if spans_part {
                        let mut ok = false;
                        crate::try_status!(sift_rs_f2a_scope_build_try_preagg_part(
                            b,
                            src,
                            gi,
                            p.ngranules,
                            &mut ok,
                            err,
                        ));
                        if ok {
                            for j in 0..p.ngranules {
                                let mut h = SiftScopeGranHeadC::default();
                                crate::try_status!(sift_f2a_gran_source_head(
                                    src,
                                    gran_at(i + j),
                                    &mut h,
                                    err
                                ));
                                sift_f2a_bld_progress_rows(u64::from(h.nrows));
                            }
                            i += p.ngranules;
                            continue;
                        }
                    }
                }
            }
            let mut h = SiftScopeGranHeadC::default();
            crate::try_status!(sift_f2a_gran_source_head(src, gi, &mut h, err));
            crate::try_status!(sift_rs_f2a_scope_build_on_granule(b, src, gi, err));
            sift_f2a_bld_progress_rows(u64::from(h.nrows));
            i += 1;
        }
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_f2a_scope_build_pass_list(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: *const u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { build_pass_common(b, src, Some((gidx, n)), err) }
}
