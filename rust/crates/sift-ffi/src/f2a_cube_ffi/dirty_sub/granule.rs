use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn collect_granule_contrib(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    nd: &SiftScopeL1NodeC,
    d: *const SiftScopeDirtyC,
    pm: *const SiftScopePairMapC,
    mut src: *const c_void,
    retired: &[SiftScopeGranRangeC],
    gref: SiftScopeGranRefC,
    key: i64,
    out: *mut SiftKeySubStateC,
    sub_granules: *mut u64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `old` is valid.
    let oldr = unsafe { &*old };
    let is_ret = !retired.is_empty() && gran_in_ranges(retired, gref.global_granule_idx);
    let sliced = gref.slice_id < SIFT_SCOPE_INLINE_SCAN;
    let mut have_live = false;

    let mut spec_shape = SiftScopeShapeC::default();
    let mut old_src: *const c_void = ptr::null();
    let mut bin_cut: *const [f64; 2] = ptr::null();
    let mut retired_lossless = false;
    let mut has_spec = false;
    if !spec.is_null() {
        has_spec = true;
        // SAFETY: reads spec fields.
        unsafe {
            sift_f2a_spec_sub_info(
                spec,
                &mut spec_shape,
                &mut old_src,
                &mut bin_cut,
                &mut retired_lossless,
            );
        }
        if !old_src.is_null() {
            src = old_src;
        }
    }
    // SAFETY: `out` is valid.
    let shape = if has_spec {
        spec_shape
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { (*out).shape }
    };
    let has_time = oldr.hdr.time_leaf >= 0;
    let dual_excl = (oldr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;
    let null_filt = (oldr.hdr.flags & SIFT_SMETA_NULL_FILTERED) != 0;
    // SAFETY: initializes `out`.
    let st = unsafe {
        sift_rs_f2a_scope_sub_state_init(out, shape, has_time, dual_excl, null_filt, err)
    };
    if !st.is_ok() {
        return Err(st);
    }
    // SAFETY: `out` is valid.
    let outr = unsafe { &mut *out };

    if !outr.dual_excl && sliced {
        let mut sl_ok = false;
        let mut sl_cube = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        // SAFETY: reads L0 slice cube into `sl_cube`.
        let st = unsafe {
            sift_f2a_scope_slice_cube_needs(
                old,
                gref.slice_id,
                true,
                true,
                sl_cube.as_mut_ptr(),
                &mut sl_ok,
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        if sl_ok {
            // SAFETY: replaces `outr.all` with `sl_cube`.
            unsafe {
                sift_scube_free(&mut outr.all);
                outr.all = sl_cube.assume_init();
            }
            if !outr.has_time || !outr.all.has_time {
                return Ok(true);
            }
            if scope_month_of(outr.all.time_min) == scope_month_of(outr.all.time_max)
                && sift_scope_day_of(outr.all.time_min) == sift_scope_day_of(outr.all.time_max)
            {
                let mo = scope_month_of(outr.all.time_min);
                let dy = sift_scope_day_of(outr.all.time_min);
                // SAFETY: populates single-day month/day tables.
                let st = unsafe {
                    sift_rs_f2a_smonth_merge_cube(
                        &mut outr.months,
                        outr.shape,
                        mo,
                        &outr.all,
                        ptr::null(),
                        err,
                    )
                };
                if !st.is_ok() {
                    return Err(st);
                }
                // SAFETY: populates day table.
                let st = unsafe {
                    sift_rs_f2a_sday_merge_cube(
                        &mut outr.days,
                        outr.l1_sh,
                        dy,
                        &outr.all,
                        ptr::null(),
                        err,
                    )
                };
                if !st.is_ok() {
                    return Err(st);
                }
                return Ok(true);
            }
            have_live = true;
        }
    }
    if is_ret || src.is_null() {
        return Ok(false);
    }

    let mut has_rows_cb = false;
    let mut has_cube_cb = false;
    // SAFETY: checks source callbacks.
    unsafe {
        crate::f2a_cube_ffi::abi::sift_f2a_gran_source_caps(
            src,
            &mut has_rows_cb,
            &mut has_cube_cb,
        );
    }

    if gref.slice_id == SIFT_SCOPE_PURE_GRANULE
        && !outr.dual_excl
        && !outr.null_filt
        && (!outr.has_time || !has_rows_cb)
        && has_cube_cb
    {
        // SAFETY: creates temporary granule context.
        let gran_cx = unsafe {
            crate::f2a_cube_ffi::create_temp_mcxt(c"scope subtract granule".as_ptr(), err)?
        };
        let mut gc = SiftScopeGranCubeC::default();
        // SAFETY: calls `src->cube` inside `gran_cx`.
        let st = unsafe {
            sift_f2a_gran_source_cube(src, gref.global_granule_idx, gran_cx, &mut gc, err)
        };
        if !st.is_ok() {
            // SAFETY: deletes temporary context.
            unsafe { sift_f2a_mcxt_delete(gran_cx) };
            return Err(st);
        }
        if !sub_granules.is_null() {
            // SAFETY: `sub_granules` is valid.
            unsafe { *sub_granules += 1 };
        }
        let mut mst = SiftStatus::Ok;
        if !gc.all.is_null() {
            // SAFETY: merges `gc.all`.
            mst = unsafe { scube_merge_inner(&mut outr.all, gc.all, gc.map, err) };
        }
        if mst.is_ok() && outr.has_time && !gc.days.is_null() {
            // SAFETY: merges `gc.days`.
            mst =
                unsafe { sift_rs_f2a_sday_merge(&mut outr.days, outr.l1_sh, gc.days, gc.map, err) };
        }
        if mst.is_ok() && outr.has_time && !gc.months.is_null() {
            // SAFETY: merges `gc.months`.
            mst = unsafe {
                sift_rs_f2a_smonth_merge(&mut outr.months, outr.shape, gc.months, gc.map, err)
            };
        } else if mst.is_ok() && outr.has_time && !gc.days.is_null() {
            // SAFETY: rolls `gc.days` into months.
            mst =
                unsafe { sift_rs_f2a_smonth_from_days(&mut outr.months, outr.shape, gc.days, err) };
        }
        // SAFETY: deletes temporary context.
        unsafe { sift_f2a_mcxt_delete(gran_cx) };
        if !mst.is_ok() {
            return Err(mst);
        }
        return Ok(true);
    }

    if !has_rows_cb {
        return Ok(false);
    }

    // SAFETY: creates temporary granule context.
    let gran_cx =
        unsafe { crate::f2a_cube_ffi::create_temp_mcxt(c"scope subtract granule".as_ptr(), err)? };
    let mut rows = MaybeUninit::<SiftScopeRowsFullC>::zeroed();
    // SAFETY: initializes `rows`.
    let rows = unsafe {
        let p = rows.as_mut_ptr();
        (*p).want_filter = outr.dual_excl || outr.null_filt;
        rows.assume_init_mut()
    };
    let mut map: *const SiftScopeDictMapC = ptr::null();
    // SAFETY: calls `src->rows` inside `gran_cx`.
    let st = unsafe {
        sift_f2a_gran_source_rows(src, gref.global_granule_idx, gran_cx, rows, &mut map, err)
    };
    if !st.is_ok() {
        // SAFETY: deletes temporary context.
        unsafe { sift_f2a_mcxt_delete(gran_cx) };
        return Err(st);
    }
    if !sub_granules.is_null() {
        // SAFETY: `sub_granules` is valid.
        unsafe { *sub_granules += 1 };
    }
    let pure = gref.slice_id == SIFT_SCOPE_PURE_GRANULE;
    let mut ok = true;
    let mut status = SiftStatus::Ok;
    let rb = rows.as_rows();
    for r in 0..rb.n {
        let ri = r as usize;
        let excl = !rb.excluded.is_null() && {
            // SAFETY: `ri < rb.n`.
            unsafe { *rb.excluded.add(ri) != 0 }
        };
        if !rb.member_null.is_null() {
            // SAFETY: `ri < rb.n`.
            if unsafe { *rb.member_null.add(ri) != 0 } {
                continue;
            }
        }
        if !pure {
            let mut certain = true;
            // SAFETY: `ri < rb.n`.
            let mem = unsafe { *rb.member.add(ri) };
            // SAFETY: checks prior ownership.
            match unsafe { old_member_owned(old, nd, d, pm, key, mem, &mut certain, err) } {
                Ok(true) => {}
                Ok(false) => {
                    if !certain {
                        ok = false;
                        break;
                    }
                    continue;
                }
                Err(st) => {
                    status = st;
                    break;
                }
            }
        }
        if excl {
            if outr.dual_excl && !outr.null_filt {
                // SAFETY: folds excluded row.
                status = unsafe { sift_rs_f2a_scope_fold_row(out, rb, r, map, bin_cut, true, err) };
                if !status.is_ok() {
                    break;
                }
            }
            continue;
        }
        if !have_live {
            // SAFETY: folds live row into `out->all`.
            status = unsafe { scube_add_row_inner(&mut outr.all, rb, r, map, bin_cut, err) };
            if !status.is_ok() {
                break;
            }
        }
        let has_t = outr.has_time
            && !rb.time.is_null()
            && (rb.time_null.is_null() || {
                // SAFETY: `ri < rb.n`.
                unsafe { *rb.time_null.add(ri) == 0 }
            });
        if has_t {
            // SAFETY: adds row to months.
            status = unsafe {
                sift_rs_f2a_smonth_add_rows(
                    &mut outr.months,
                    outr.shape,
                    rb,
                    &r,
                    1,
                    map,
                    bin_cut,
                    err,
                )
            };
            if !status.is_ok() {
                break;
            }
            // SAFETY: adds row to days.
            status = unsafe {
                sift_rs_f2a_sday_add_rows(&mut outr.days, outr.l1_sh, rb, &r, 1, map, bin_cut, err)
            };
            if !status.is_ok() {
                break;
            }
        }
    }
    // SAFETY: deletes temporary granule context.
    unsafe { sift_f2a_mcxt_delete(gran_cx) };
    if !status.is_ok() {
        return Err(status);
    }
    Ok(ok)
}

/// FFI entrypoint for `sift_scope_sub_gran_into`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_sub_gran_into(
    l2: *mut SiftKeySubStateC,
    g: *const SiftKeySubStateC,
    loss_all: *mut SiftScopeSubLossC,
    time_all: *mut bool,
    loss_mo: *mut SiftScopeSubLossC,
    time_mo: *mut bool,
    loss_day: *mut SiftScopeSubLossC,
    time_day: *mut bool,
    loss_ex: *mut SiftScopeSubLossC,
    time_ex: *mut bool,
    sub_days: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: all pointers are valid.
    let (l2r, gr, la, ta, lm, tm, ld, td, le, te) = unsafe {
        *ok_out = false;
        (
            &mut *l2,
            &*g,
            &mut *loss_all,
            &mut *time_all,
            &mut *loss_mo,
            &mut *time_mo,
            &mut *loss_day,
            &mut *time_day,
            &mut *loss_ex,
            &mut *time_ex,
        )
    };
    // SAFETY: subtracts `g`'s all/month/day tables from `l2`.
    match unsafe {
        sub_cube_time_tables(
            &mut l2r.all,
            &mut l2r.months,
            &mut l2r.days,
            &gr.all,
            &gr.months,
            &gr.days,
            l2r.has_time,
            sub_days,
            la,
            ta,
            lm,
            tm,
            ld,
            td,
            err,
        )
    } {
        Ok(true) => {}
        Ok(false) => return SiftStatus::Ok,
        Err(st) => return st,
    }
    if l2r.dual_excl && !gr.excl.is_null() {
        // SAFETY: `gr.excl` is non-null.
        let gex = unsafe { &*gr.excl };
        if gex.all.row_count > 0 {
            if l2r.excl.is_null() {
                return SiftStatus::Ok;
            }
            // SAFETY: `l2r.excl` is non-null.
            let lex = unsafe { &mut *l2r.excl };
            let mut le_mo = *le;
            let mut le_day = *le;
            let mut te_mo = *te;
            let mut te_day = *te;
            // SAFETY: subtracts excluded all/month/day tables.
            let res = unsafe {
                sub_cube_time_tables(
                    &mut lex.all,
                    &mut lex.months,
                    &mut lex.days,
                    &gex.all,
                    &gex.months,
                    &gex.days,
                    l2r.has_time,
                    sub_days,
                    le,
                    te,
                    &mut le_mo,
                    &mut te_mo,
                    &mut le_day,
                    &mut te_day,
                    err,
                )
            };
            le.leaves = mm_or(le.leaves, mm_or(le_mo.leaves, le_day.leaves));
            le.float_leaves = mm_or(
                le.float_leaves,
                mm_or(le_mo.float_leaves, le_day.float_leaves),
            );
            le.groups = mm_or(le.groups, mm_or(le_mo.groups, le_day.groups));
            le.float_groups = mm_or(
                le.float_groups,
                mm_or(le_mo.float_groups, le_day.float_groups),
            );
            le.time_lost |= le_mo.time_lost || le_day.time_lost;
            *te |= te_mo || te_day;
            match res {
                Ok(true) => {}
                Ok(false) => return SiftStatus::Ok,
                Err(st) => return st,
            }
        }
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn sub_cube_time_tables(
    dst_all: &mut SiftScopeCubeAccC,
    dst_mo: &mut SiftScopeMonthTableC,
    dst_day: &mut SiftScopeDayTableC,
    src_all: &SiftScopeCubeAccC,
    src_mo: &SiftScopeMonthTableC,
    src_day: &SiftScopeDayTableC,
    has_time: bool,
    sub_days: bool,
    la: &mut SiftScopeSubLossC,
    ta: &mut bool,
    lm: &mut SiftScopeSubLossC,
    tm: &mut bool,
    ld: &mut SiftScopeSubLossC,
    td: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if dst_all.row_count < src_all.row_count {
        return Ok(false);
    }
    // SAFETY: subtracts `src_all` from `dst_all`.
    unsafe { sub_cube_proj(dst_all, src_all, la, false, err)? };
    if la.time_lost {
        *ta = true;
    }
    if has_time {
        // SAFETY: subtracts months.
        if !unsafe { sub_month_table(dst_mo, src_mo, lm, Some(tm), false, err)? } {
            return Ok(false);
        }
        if sub_days {
            // SAFETY: subtracts days.
            if !unsafe { sub_day_table(dst_day, src_day, ld, Some(td), false) } {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
