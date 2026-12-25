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
    let mut lo = 0u32;
    let mut span = nparts;
    while span > 0 {
        let half = span >> 1;
        let mid = lo + half;
        // SAFETY: `mid < nparts`.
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
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let lo = unsafe { part_idx_in(parts, nparts, gidx) };
    if lo < nparts {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { (*parts.add(lo as usize)).part_gen }
    } else {
        0
    }
}

/// FFI entrypoint for `sift_scope_build_on_granule`.
///
/// # Safety
/// `b` and `src` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_build_on_granule(
    b: *mut c_void,
    src: *const c_void,
    gidx: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let (v, sp) = unsafe {
        let v = bld_view(b);
        let sp = bld_spec(&v);
        (v, sp)
    };
    let dual = (sp.flags & SIFT_SMETA_DUAL_EXCL) != 0;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old_cx = unsafe { sift_f2a_mcxt_switch(v.acc_cx) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *v.caller_ptr = old_cx };

    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let mut status = unsafe { sift_host_check_interrupts(err) };
    if !status.is_ok() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2a_mcxt_switch(old_cx) };
        return status;
    }

    let mut h = SiftScopeGranHeadC::default();
    let mut active_gen = 0u64;
    let mut active_part_id = 0u64;
    let mut has_source = false;
    let mut has_write_owners = false;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_f2a_mcxt_reset(v.gran_cx);
        *v.in_granule = true;
        sift_f2a_bld_source_active(
            b,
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
    }
    if !status.is_ok() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *v.in_granule = false;
            sift_f2a_mcxt_switch(old_cx);
        }
        return status;
    }

    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *v.stats_core.add(ST_GRANULES) += 1 };
    if h.nrows > 0 && (sp.flags & SIFT_SMETA_CLUSTERED_PP) != 0 {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        status = unsafe { sift_rs_f2a_homes_runs(v.homes, src, gidx, &h, *v.caller_ptr, err) };
        if status.is_ok() {
            let pgen = if has_source {
                active_gen
            } else {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { part_gen_in(*v.parts_ptr, *v.nparts, gidx) }
            };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            status = unsafe { sift_rs_f2a_homes_keep_part(v.homes, pgen, err) };
        }
    }
    if status.is_ok()
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        && unsafe { sbld_mpost_want(&v, gidx) }
        && ((sp.flags & SIFT_SMETA_CLUSTERED_PP) != 0
            || (h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max))
    {
        let homes = if (sp.flags & SIFT_SMETA_CLUSTERED_PP) != 0 {
            v.homes.cast_const()
        } else {
            ptr::null()
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        status = unsafe {
            sift_rs_f2a_mpost_note_granule(
                v.mpost,
                *v.cur_part_id,
                gidx,
                &h,
                ptr::null(),
                homes,
                *v.caller_ptr,
                err,
            )
        };
    }

    let mut nlive = 0u32;
    if status.is_ok() {
        status = live_rows(&sp, &h, &mut nlive, err);
    }
    if status.is_ok() {
        if h.nrows == 0 || (nlive == 0 && !dual) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *v.stats_core.add(ST_SKIPPED) += 1 };
        } else if nlive == 0 && dual {
            let mut owners = crate::f2a_cube_ffi::empty_owners();
            let mut first = 0u32;
            let mut found = false;
            if h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe {
                    first_owner(v.pm, h.member.min, &mut owners, &mut first, &mut found, err)
                };
            }
            if status.is_ok() {
                if found {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        granule_whole(b, &v, &sp, src, gidx, &h, owners, first, true, err)
                    };
                } else {
                    let mut _t = false;
                    status =
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { granule_cut(b, &v, &sp, src, gidx, &h, u32::MAX, &mut _t, err) };
                }
            }
            if status.is_ok() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *v.stats_core.add(ST_SKIPPED) += 1 };
            }
        } else if sp.row_filter || nlive < h.nrows || h.nabsorbed > 0 {
            let mut touched = false;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe { granule_cut(b, &v, &sp, src, gidx, &h, u32::MAX, &mut touched, err) };
            if status.is_ok() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *v.stats_core
                        .add(if touched { ST_IMPURE } else { ST_SKIPPED }) += 1;
                }
            }
        } else if h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max {
            let mut owners = crate::f2a_cube_ffi::empty_owners();
            let mut first = 0u32;
            let mut found = false;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe {
                first_owner(v.pm, h.member.min, &mut owners, &mut first, &mut found, err)
            };
            if status.is_ok() {
                if found {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *v.stats_core.add(ST_PURE) += 1 };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        granule_whole(b, &v, &sp, src, gidx, &h, owners, first, false, err)
                    };
                } else {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    if unsafe { em_want(&v, gidx) } && sbld_em_in_shard(&sp, h.member.min) {
                        status =
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { em_fold_granule(&v, &sp, src, gidx, &h, ptr::null(), 0, err) };
                    }
                    if status.is_ok() {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { *v.stats_core.add(ST_SKIPPED) += 1 };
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
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe { spm_key_ordinal_res(&*v.pm, h.key.min, &mut ord, err) };
            }
            if status.is_ok() && (sp.flags & SIFT_SMETA_CLUSTERED_11) != 0 {
                status =
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_rs_f2a_homes_runs(v.homes, src, gidx, &h, *v.caller_ptr, err) };
            }
            let mut fit = 0u32;
            let o = ord as u32;
            if status.is_ok() {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                status = unsafe { sift_rs_f2a_homes_fit(v.homes, v.pm, o, &mut fit, err) };
            }
            if status.is_ok() && ord >= 0 && (fit & SIFT_HOMES_LACK) == 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *v.stats_core.add(ST_PURE) += 1 };
                let empty_ow = crate::f2a_cube_ffi::empty_owners();
                status =
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { granule_whole(b, &v, &sp, src, gidx, &h, empty_ow, o, false, err) };
            }
            if status.is_ok() {
                if fit != 0 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *v.stats_core.add(ST_IMPURE) += 1 };
                    let skip = if (fit & SIFT_HOMES_LACK) != 0 {
                        u32::MAX
                    } else {
                        o
                    };
                    let mut _t = false;
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe { granule_cut(b, &v, &sp, src, gidx, &h, skip, &mut _t, err) };
                } else {
                    if ord < 0 {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { *v.stats_core.add(ST_SKIPPED) += 1 };
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    if unsafe { em_want(&v, gidx) } {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        status = unsafe { em_fold_rows(&v, &sp, src, gidx, err) };
                    }
                }
            }
        } else {
            let mut hits_range = true;
            if h.member.has_min_max {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe {
                    sift_rs_f2a_spm_range_hits(
                        v.pm,
                        h.member.min,
                        h.member.max,
                        &mut hits_range,
                        err,
                    )
                };
            }
            if status.is_ok() && h.member.has_min_max && !hits_range {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if unsafe { sbld_mpost_want(&v, gidx) } && (sp.flags & SIFT_SMETA_CLUSTERED_PP) == 0
                {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        sift_rs_f2a_mpost_note_granule(
                            v.mpost,
                            *v.cur_part_id,
                            gidx,
                            &h,
                            src,
                            ptr::null(),
                            *v.caller_ptr,
                            err,
                        )
                    };
                }
                if status.is_ok() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *v.stats_core.add(ST_SKIPPED) += 1 };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    if unsafe { em_want(&v, gidx) } {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        status = unsafe { em_fold_rows(&v, &sp, src, gidx, err) };
                    }
                }
            } else if status.is_ok() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *v.stats_core.add(ST_IMPURE) += 1 };
                let mut _t = false;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe { granule_cut(b, &v, &sp, src, gidx, &h, u32::MAX, &mut _t, err) };
            }
        }
    }

    if status.is_ok() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *v.run_granules += 1;
            *v.in_granule = false;
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        status = unsafe { sift_rs_f2a_sbld_enforce_budget(b, err) };
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *v.in_granule = false };
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2a_mcxt_switch(old_cx) };
    status
}

/// FFI entrypoint for `sift_scope_build_pass2`.
///
/// # Safety
/// `b` and `src` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_build_pass2(
    b: *mut c_void,
    src: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `b`, `src`, and `err` are valid.
    unsafe { build_pass_common(b, src, None, err) }
}

unsafe fn build_pass_common(
    b: *mut c_void,
    src: *const c_void,
    gidx: Option<(*const u32, u32)>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let v = unsafe { bld_view(b) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let total_g = unsafe { *v.total_granules };
    let count = match gidx {
        Some((_, n)) => n,
        None => total_g,
    };
    let gran_at = |idx: u32| -> u32 {
        match gidx {
            // SAFETY: caller guarantees `idx < n` within `gidx`.
            Some((ptr, _)) => unsafe { *ptr.add(idx as usize) },
            None => idx,
        }
    };
    let mut total = 0u64;
    for i in 0..count {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        let gi = gran_at(i);
        if gidx.is_some() && (gi >= total_g || (i > 0 && gran_at(i - 1) >= gi)) {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope build: a granule list that is not ascending or out of the parts",
            );
        }
        let mut h = SiftScopeGranHeadC::default();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        crate::try_status!(unsafe { sift_f2a_gran_source_head(src, gi, &mut h, err) });
        total += u64::from(h.nrows);
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2a_bld_progress_phase(c"scan".as_ptr(), total) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let has_preagg = unsafe { sift_f2a_bld_src_has_preagg(src) };
    let mut i = 0u32;
    while i < count {
        let gi = gran_at(i);
        if has_preagg {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let (nparts, parts) = unsafe { (*v.nparts, *v.parts_ptr) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let lo = unsafe { part_idx_in(parts, nparts, gi) };
            if lo < nparts {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let p = unsafe { &*parts.add(lo as usize) };
                let spans_part = p.base_granule_idx == gi
                    && p.ngranules > 0
                    && (gidx.is_none()
                        || (i + p.ngranules <= count
                            && gran_at(i + p.ngranules - 1) == gi + p.ngranules - 1));
                if spans_part {
                    let mut ok = false;
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    crate::try_status!(unsafe {
                        sift_rs_f2a_scope_build_try_preagg_part(
                            b,
                            src,
                            gi,
                            p.ngranules,
                            &mut ok,
                            err,
                        )
                    });
                    if ok {
                        for j in 0..p.ngranules {
                            let mut h = SiftScopeGranHeadC::default();
                            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                            crate::try_status!(unsafe {
                                sift_f2a_gran_source_head(src, gran_at(i + j), &mut h, err)
                            });
                            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                            unsafe { sift_f2a_bld_progress_rows(u64::from(h.nrows)) };
                        }
                        i += p.ngranules;
                        continue;
                    }
                }
            }
        }
        let mut h = SiftScopeGranHeadC::default();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        crate::try_status!(unsafe { sift_f2a_gran_source_head(src, gi, &mut h, err) });
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        crate::try_status!(unsafe { sift_rs_f2a_scope_build_on_granule(b, src, gi, err) });
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2a_bld_progress_rows(u64::from(h.nrows)) };
        i += 1;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_build_pass_list`.
///
/// # Safety
/// `b`, `src`, and `gidx` (for `n > 0`) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_build_pass_list(
    b: *mut c_void,
    src: *const c_void,
    gidx: *const u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `b`, `src`, `gidx` (for `n > 0`), and `err` are valid.
    unsafe { build_pass_common(b, src, Some((gidx, n)), err) }
}
