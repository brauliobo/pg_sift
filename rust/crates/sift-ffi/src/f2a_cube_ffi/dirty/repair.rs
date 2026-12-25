use super::*;

/// C-ABI export for `sift_scube_set_time`.
///
/// # Safety
/// `dst` must be valid.
pub unsafe extern "C" fn sift_scube_set_time(
    dst: *mut SiftScopeCubeAccC,
    time_min: i64,
    time_max: i64,
    time_nn: u64,
    time_min_cnt: u64,
    time_max_cnt: u64,
) {
    // SAFETY: `dst` is valid.
    let d = unsafe { &mut *dst };
    d.has_time = true;
    d.time_min = time_min;
    d.time_max = time_max;
    d.time_nn = time_nn;
    d.time_min_cnt = time_min_cnt;
    d.time_max_cnt = time_max_cnt;
}

unsafe fn apply_cube_meas_repair(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
    nmeas: u32,
    loss: &SiftScopeSubLossC,
    fix_time: bool,
) {
    // SAFETY: `dst` and `src` are valid.
    let (dr, sr) = unsafe { (&mut *dst, &*src) };
    // SAFETY: repairs lost leaf measures from `sr.leaf`.
    unsafe { repair_leaf_array(dr.leaf, sr.leaf, nmeas, sr.row_count, loss) };
    if fix_time && sr.has_time {
        // SAFETY: updates time bounds.
        unsafe {
            sift_scube_set_time(
                dst,
                sr.time_min,
                sr.time_max,
                sr.time_nn,
                sr.time_min_cnt,
                sr.time_max_cnt,
            );
        }
    }
}

unsafe fn repair_leaf_array(
    dl_base: *mut SiftScopeLeafAggC,
    sl_base: *const SiftScopeLeafAggC,
    nmeas: u32,
    src_rows: u64,
    loss: &SiftScopeSubLossC,
) {
    for m in 0..nmeas {
        // SAFETY: `m < nmeas`.
        let (dl, sl) = unsafe { (&mut *dl_base.add(m as usize), &*sl_base.add(m as usize)) };
        if mm_test(loss.float_leaves, m) {
            dl.sum_f = sl.sum_f;
        }
        if mm_test(loss.leaves, m) && src_rows > sl.nnull {
            dl.min = sl.min;
            dl.max = sl.max;
            dl.min_cnt = sl.min_cnt;
            dl.max_cnt = sl.max_cnt;
        }
    }
}

unsafe fn apply_month_table_repair(
    dst: *mut SiftScopeMonthTableC,
    src: *const SiftScopeMonthTableC,
    nmeas: u32,
    loss: &SiftScopeSubLossC,
    fix_time: bool,
) {
    // SAFETY: `dst` is valid.
    let dr = unsafe { &mut *dst };
    for i in 0..(dr.n as usize) {
        // SAFETY: `i < dr.n`.
        let de = unsafe { &mut *dr.e.add(i) };
        // SAFETY: finds matching month in `src`.
        let rm = unsafe { sift_smonth_find(src, de.month_id) };
        if !rm.is_null() {
            // SAFETY: repairs month cube.
            unsafe { apply_cube_meas_repair(&mut de.cube, rm, nmeas, loss, fix_time) };
        }
    }
}

unsafe fn apply_day_table_repair(
    dst: *mut SiftScopeDayTableC,
    src: *const SiftScopeDayTableC,
    l1_sh: SiftScopeShapeC,
    loss: &SiftScopeSubLossC,
    fix_time: bool,
) {
    // SAFETY: `dst` and `src` are valid.
    let (dr, sr) = unsafe { (&mut *dst, &*src) };
    let dn = u32::from(dr.shape.nmeas);
    let sn = usize::from(l1_sh.nmeas);
    for i in 0..(dr.n as usize) {
        // SAFETY: `i < dr.n`.
        let de = unsafe { &mut *dr.e.add(i) };
        for j in 0..(sr.n as usize) {
            // SAFETY: `j < sr.n`.
            let se = unsafe { &*sr.e.add(j) };
            if se.day_id == de.day_id {
                // SAFETY: slot offsets are within `meas`.
                let dl_base = unsafe { dr.meas.add((de.slot as usize) * (dn as usize)) };
                // SAFETY: slot offsets are within `sr.meas`.
                let rl_base = unsafe { sr.meas.add((se.slot as usize) * sn) };
                // SAFETY: repairs lost day leaf measures from `rl_base`.
                unsafe { repair_leaf_array(dl_base, rl_base, dn, se.row_count, loss) };
                if fix_time && se.has_time {
                    de.has_time = true;
                    de.time_min = se.time_min;
                    de.time_max = se.time_max;
                    de.time_nn = se.time_nn;
                    de.time_min_cnt = se.time_min_cnt;
                    de.time_max_cnt = se.time_max_cnt;
                }
                break;
            }
        }
    }
}

/// FFI entrypoint for `sift_scope_repair_l2_from_l1`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_repair_l2_from_l1(
    old: *const SiftScopeMetaC,
    p: *const SiftKeyPlanC,
    patched: *const SiftKeyNodeRecC,
    l2: *mut SiftKeySubStateC,
    loss_all: *const SiftScopeSubLossC,
    time_all: bool,
    loss_mo: *const SiftScopeSubLossC,
    time_mo: bool,
    loss_day: *const SiftScopeSubLossC,
    time_day: bool,
    loss_ex: *const SiftScopeSubLossC,
    time_ex: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: all input pointers are valid.
    let (pr, l2r, la, lm, ld, le) =
        unsafe { (&*p, &mut *l2, &*loss_all, &*loss_mo, &*loss_day, &*loss_ex) };
    let leaf_loss = SiftScopeSubLossC {
        leaves: la.leaves,
        float_leaves: la.float_leaves,
        ..Default::default()
    };
    let need_all = sub_loss_any_leaf(&leaf_loss) || time_all;
    let need_mo = sub_loss_any_leaf(lm) || time_mo;
    let need_day = sub_loss_any_leaf(ld) || time_day;
    let need_ex = !l2r.excl.is_null() && (sub_loss_any_leaf(le) || time_ex);
    if !need_all && !need_mo && !need_day && !need_ex {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }

    let mut r_all = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut r_mo = MaybeUninit::<SiftScopeMonthTableC>::zeroed();
    let mut r_day = MaybeUninit::<SiftScopeDayTableC>::zeroed();
    let mut r_ex = MaybeUninit::<SiftKeySubStateC>::zeroed();
    // SAFETY: initializes repair accumulators.
    crate::try_status!(unsafe { scube_init_inner(r_all.as_mut_ptr(), l2r.l1_sh, err) });
    // SAFETY: initializes month/day/excl repair tables.
    unsafe {
        sift_smonth_init(r_mo.as_mut_ptr());
        sift_sday_init(r_day.as_mut_ptr());
    }
    // SAFETY: initializes `r_ex`.
    let st = unsafe {
        sift_rs_f2a_scope_sub_state_init(
            r_ex.as_mut_ptr(),
            l2r.l1_sh,
            l2r.has_time,
            l2r.dual_excl,
            l2r.null_filt,
            err,
        )
    };
    if !st.is_ok() {
        // SAFETY: frees partial repair tables.
        unsafe {
            sift_scube_free(r_all.as_mut_ptr());
            sift_smonth_free(r_mo.as_mut_ptr());
            sift_sday_free(r_day.as_mut_ptr());
        }
        return st;
    }
    // SAFETY: `r_all`, `r_mo`, `r_day`, `r_ex` are initialized.
    let (r_all, r_mo, r_day, r_ex) = unsafe {
        (
            r_all.assume_init_mut(),
            r_mo.assume_init_mut(),
            r_day.assume_init_mut(),
            r_ex.assume_init_mut(),
        )
    };

    let mut seen_all = mm_zero();
    let mut ok = true;
    let mut status = SiftStatus::Ok;
    // SAFETY: `pr.old` is non-null.
    let (l1_first, l1_count) = unsafe { ((*pr.old).l1_first, (*pr.old).l1_count) };

    for i in 0..l1_count {
        if !ok || !status.is_ok() {
            break;
        }
        // SAFETY: `i < l1_count`.
        if !pr.dirty_node.is_null() && unsafe { *pr.dirty_node.add(i as usize) } {
            continue;
        }
        let mut n_all = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        let mut n_mo = MaybeUninit::<SiftScopeMonthTableC>::zeroed();
        let mut n_day = MaybeUninit::<SiftScopeDayTableC>::zeroed();
        let mut n_ex = MaybeUninit::<SiftKeySubStateC>::zeroed();
        // SAFETY: initializes `n_mo`, `n_day`, `n_ex`.
        unsafe {
            sift_smonth_init(n_mo.as_mut_ptr());
            sift_sday_init(n_day.as_mut_ptr());
        }
        // SAFETY: initializes `n_ex`.
        status = unsafe {
            sift_rs_f2a_scope_sub_state_init(
                n_ex.as_mut_ptr(),
                l2r.l1_sh,
                l2r.has_time,
                l2r.dual_excl,
                l2r.null_filt,
                err,
            )
        };
        if !status.is_ok() {
            break;
        }
        let has_patched = !patched.is_null() && {
            // SAFETY: `i < l1_count`.
            unsafe { !(*patched.add(i as usize)).block.is_null() }
        };
        if has_patched {
            // SAFETY: `i < l1_count`.
            let pr_rec = unsafe { &*patched.add(i as usize) };
            let nd = &pr_rec.node;
            let blk = pr_rec.block;
            // SAFETY: decodes patched node `all` cube.
            status = unsafe {
                sift_rs_f2a_scube_read_bytes(
                    blk.add(nd.all_cube_off as usize),
                    nd.all_cube_len,
                    n_all.as_mut_ptr(),
                    true,
                    true,
                    &mut ok,
                    err,
                )
            };
            if status.is_ok() && ok {
                // SAFETY: projects `n_all` to `l1_sh`.
                status = unsafe { project_cube_to_shape(n_all.as_mut_ptr(), l2r.l1_sh, err) };
            }
            if status.is_ok() && ok && nd.nmonths > 0 {
                // SAFETY: loads patched node months.
                match unsafe {
                    load_node_months(
                        blk,
                        0,
                        nd.month_dir_off,
                        u32::from(nd.nmonths),
                        l2r.l1_sh,
                        n_mo.as_mut_ptr(),
                        err,
                    )
                } {
                    Ok(v) => ok = v,
                    Err(st) => status = st,
                }
            }
            if status.is_ok() && ok && nd.day_len > 0 {
                // SAFETY: decodes patched node days.
                status = unsafe {
                    sift_rs_f2a_l1_days_read(
                        blk.add(nd.day_off as usize),
                        nd.day_len,
                        n_day.as_mut_ptr(),
                        &mut ok,
                        err,
                    )
                };
            }
            if status.is_ok() && ok && (nd.flags & SIFT_L1_MONTHS_FROM_DAYS) != 0 {
                // SAFETY: `n_day` is initialized.
                if unsafe { (*n_day.as_ptr()).n } > 0 {
                    // SAFETY: rolls days into months.
                    status = unsafe {
                        sift_rs_f2a_smonth_from_days(
                            n_mo.as_mut_ptr(),
                            l2r.l1_sh,
                            n_day.as_ptr(),
                            err,
                        )
                    };
                }
            }
            if status.is_ok() && ok && l2r.dual_excl && nd.excl_len > 0 {
                // SAFETY: ensures `n_ex.excl`.
                status = unsafe { sift_rs_f2a_scope_sub_state_ensure_excl(n_ex.as_mut_ptr(), err) };
                if status.is_ok() {
                    // SAFETY: `n_ex.excl` is non-null.
                    let ex = unsafe { &mut *(*n_ex.as_mut_ptr()).excl };
                    // SAFETY: decodes patched node excl.
                    status = unsafe {
                        sift_rs_f2a_l1_excl_read(
                            blk.add(nd.excl_off as usize),
                            nd.excl_len,
                            &mut ex.all,
                            &mut ex.months,
                            &mut ex.days,
                            &mut ok,
                            err,
                        )
                    };
                    if status.is_ok() && ok && !shape_equal_ref(&ex.all.shape, &l2r.l1_sh) {
                        // SAFETY: projects excl cubes.
                        status = unsafe { project_cube_to_shape(&mut ex.all, l2r.l1_sh, err) };
                        for j in 0..(ex.months.n as usize) {
                            if !status.is_ok() {
                                break;
                            }
                            // SAFETY: `j < ex.months.n`.
                            status = unsafe {
                                project_cube_to_shape(
                                    &mut (*ex.months.e.add(j)).cube,
                                    l2r.l1_sh,
                                    err,
                                )
                            };
                        }
                    }
                }
            }
        } else {
            let mut nd = SiftScopeL1NodeC::default();
            // SAFETY: reads L1 node.
            status =
                unsafe { sift_f2a_scope_node_at(old.cast::<c_void>(), l1_first + i, &mut nd, err) };
            if status.is_ok() {
                // SAFETY: loads L1 node state.
                status = unsafe {
                    sift_rs_f2a_scope_load_l1_node_state(
                        old,
                        &nd,
                        l2r.l1_sh,
                        l2r.dual_excl,
                        n_all.as_mut_ptr(),
                        n_mo.as_mut_ptr(),
                        n_day.as_mut_ptr(),
                        n_ex.as_mut_ptr(),
                        &mut ok,
                        err,
                    )
                };
            }
        }
        if status.is_ok() && ok {
            // SAFETY: `n_all` is initialized.
            let na = unsafe { n_all.assume_init_mut() };
            if need_all {
                // SAFETY: folds leaf repair bounds.
                unsafe {
                    sift_scope_fold_repair(r_all, na, &mut l2r.all, &leaf_loss, &mut seen_all)
                };
                if time_all {
                    crate::f2a_cube_ffi::cube::ops::scube_merge_time(r_all, na);
                }
            }
            if need_mo {
                // SAFETY: merges month repair table.
                status = unsafe {
                    sift_rs_f2a_smonth_merge(r_mo, l2r.l1_sh, n_mo.as_ptr(), ptr::null(), err)
                };
            }
            if status.is_ok() && need_day {
                // SAFETY: merges day repair table.
                status = unsafe {
                    sift_rs_f2a_sday_merge(r_day, l2r.l1_sh, n_day.as_ptr(), ptr::null(), err)
                };
            }
            if status.is_ok() && need_ex {
                // SAFETY: `n_ex` is valid.
                let nex_ptr = unsafe { (*n_ex.as_ptr()).excl };
                if !nex_ptr.is_null() {
                    // SAFETY: ensures `r_ex.excl`.
                    status = unsafe { sift_rs_f2a_scope_sub_state_ensure_excl(r_ex, err) };
                    if status.is_ok() {
                        // SAFETY: merges excl cubes/tables.
                        let (rex, nex) = unsafe { (&mut *r_ex.excl, &*nex_ptr) };
                        // SAFETY: merges `all`.
                        status =
                            unsafe { scube_merge_inner(&mut rex.all, &nex.all, ptr::null(), err) };
                        if status.is_ok() {
                            // SAFETY: merges `months`.
                            status = unsafe {
                                sift_rs_f2a_smonth_merge(
                                    &mut rex.months,
                                    l2r.l1_sh,
                                    &nex.months,
                                    ptr::null(),
                                    err,
                                )
                            };
                        }
                        if status.is_ok() {
                            // SAFETY: merges `days`.
                            status = unsafe {
                                sift_rs_f2a_sday_merge(
                                    &mut rex.days,
                                    l2r.l1_sh,
                                    &nex.days,
                                    ptr::null(),
                                    err,
                                )
                            };
                        }
                    }
                }
            }
            // SAFETY: frees `n_all`.
            unsafe { sift_scube_free(na) };
        }
        // SAFETY: frees `n_mo`, `n_day`, `n_ex`.
        unsafe {
            sift_smonth_free(n_mo.as_mut_ptr());
            sift_sday_free(n_day.as_mut_ptr());
            sift_scope_sub_state_free(n_ex.as_mut_ptr());
        }
    }

    if status.is_ok() && ok {
        if need_all {
            // SAFETY: applies all-time leaf repair.
            unsafe { sift_scope_apply_repair(&mut l2r.all, r_all, &leaf_loss, seen_all) };
            if time_all {
                l2r.all.has_time = r_all.has_time;
                l2r.all.time_min = r_all.time_min;
                l2r.all.time_max = r_all.time_max;
                l2r.all.time_nn = r_all.time_nn;
                l2r.all.time_min_cnt = r_all.time_min_cnt;
                l2r.all.time_max_cnt = r_all.time_max_cnt;
            }
        }
        if need_mo {
            // SAFETY: applies month repair.
            unsafe {
                apply_month_table_repair(
                    &mut l2r.months,
                    r_mo,
                    u32::from(l2r.shape.nmeas),
                    lm,
                    time_mo,
                );
            }
        }
        if need_day {
            // SAFETY: applies day repair.
            unsafe { apply_day_table_repair(&mut l2r.days, r_day, l2r.l1_sh, ld, time_day) };
        }
        if need_ex && !r_ex.excl.is_null() {
            // SAFETY: `l2r.excl` and `r_ex.excl` are non-null.
            let (lex, rex) = unsafe { (&mut *l2r.excl, &*r_ex.excl) };
            let nm = u32::from(l2r.shape.nmeas);
            // SAFETY: applies excl repairs.
            unsafe {
                apply_cube_meas_repair(&mut lex.all, &rex.all, nm, le, time_ex);
                apply_month_table_repair(&mut lex.months, &rex.months, nm, le, time_ex);
                apply_day_table_repair(&mut lex.days, &rex.days, l2r.l1_sh, le, time_ex);
            }
        }
    }

    // SAFETY: frees repair tables.
    unsafe {
        sift_scube_free(r_all);
        sift_smonth_free(r_mo);
        sift_sday_free(r_day);
        sift_scope_sub_state_free(r_ex);
    }
    crate::try_status!(status);
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

unsafe fn cold_ensure_kept(
    shape: SiftScopeShapeC,
    has_time: bool,
    all: *mut *mut SiftScopeCubeAccC,
    months: *mut *mut SiftScopeMonthTableC,
    days: *mut *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `all` is valid.
    if !unsafe { (*all).is_null() } {
        return SiftStatus::Ok;
    }
    // SAFETY: allocates cube.
    let a = unsafe { palloc(size_of::<SiftScopeCubeAccC>(), false) }.cast::<SiftScopeCubeAccC>();
    // SAFETY: initializes cube.
    let st = unsafe { scube_init_inner(a, shape, err) };
    if !st.is_ok() {
        // SAFETY: frees `a`.
        unsafe { pfree(a.cast::<c_void>()) };
        return st;
    }
    // SAFETY: stores `*all`.
    unsafe { *all = a };
    if has_time {
        // SAFETY: allocates month and day tables.
        let m = unsafe { palloc(size_of::<SiftScopeMonthTableC>(), false) }
            .cast::<SiftScopeMonthTableC>();
        // SAFETY: allocates day table.
        let d =
            unsafe { palloc(size_of::<SiftScopeDayTableC>(), false) }.cast::<SiftScopeDayTableC>();
        // SAFETY: initializes and stores tables.
        unsafe {
            sift_smonth_init(m);
            sift_sday_init(d);
            *months = m;
            *days = d;
        }
    }
    SiftStatus::Ok
}

unsafe fn cold_ensure_excl(
    ex: *mut *mut SiftKeyExclC,
    shape: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates and initializes `*ex` if absent.
    unsafe { crate::f2a_cube_ffi::ensure_key_excl(ex, shape, err) }
}

/// FFI entrypoint for `sift_scope_fold_node_days`.
///
/// # Safety
/// `m`, `nd`, `days`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_fold_node_days(
    m: *const SiftScopeMetaC,
    nd: *const SiftScopeL1NodeC,
    excl: bool,
    days: *mut SiftScopeDayTableC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` and `nd` are valid.
    let (_mr, ndr) = unsafe { (&*m, &*nd) };
    let len = if excl { ndr.excl_len } else { ndr.day_len };
    if len == 0 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    let off = if excl { ndr.excl_off } else { ndr.day_off };
    let base = if (ndr.flags & SIFT_L1_REL_OFF) != 0 {
        0
    } else {
        ndr.ref_off
    };
    // SAFETY: resolves L1 base and views day/excl bytes.
    let (owned, bytes) =
        match unsafe { crate::f2a_cube_ffi::dirty::view_l1_node_span(m, nd, off - base, len, err) }
        {
            Ok(v) => v,
            Err(st) => return st,
        };
    let st = if excl {
        // SAFETY: folds excl day block.
        unsafe {
            sift_rs_f2a_l1_excl_fold(
                bytes,
                len,
                ptr::null_mut(),
                ptr::null_mut(),
                days,
                ok_out,
                err,
            )
        }
    } else {
        // SAFETY: reads day block.
        unsafe { sift_rs_f2a_l1_days_read(bytes, len, days, ok_out, err) }
    };
    // SAFETY: frees view copy if allocated.
    unsafe { pfree(owned.cast::<c_void>()) };
    st
}

/// FFI entrypoint for `sift_pcontrib_fold_cold_l1`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_pcontrib_fold_cold_l1(
    old: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    dirty_parts: *const u64,
    ndirty_parts: u32,
    shape: SiftScopeShapeC,
    fold_cubes: bool,
    fold_days: bool,
    dual: bool,
    kept_all: *mut *mut SiftScopeCubeAccC,
    kept_months: *mut *mut SiftScopeMonthTableC,
    kept_days: *mut *mut SiftScopeDayTableC,
    kept_excl: *mut *mut SiftKeyExclC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `old`, `r`, `ok_out` are valid.
    let (oldr, rr) = unsafe {
        *ok_out = false;
        (&*old, &*r)
    };
    let has_time = oldr.hdr.time_leaf >= 0;
    let dparts = if ndirty_parts > 0 && !dirty_parts.is_null() {
        // SAFETY: `dirty_parts` has `ndirty_parts` entries.
        unsafe { core::slice::from_raw_parts(dirty_parts, ndirty_parts as usize) }
    } else {
        &[]
    };
    for i in 0..rr.l1_count {
        let mut nd = SiftScopeL1NodeC::default();
        // SAFETY: reads L1 node.
        crate::try_status!(unsafe {
            sift_f2a_scope_node_at(old.cast::<c_void>(), rr.l1_first + i, &mut nd, err)
        });
        let mut pid = 0u64;
        // SAFETY: gets partition id of node.
        crate::try_status!(unsafe {
            sift_f2a_scope_node_part_id(old.cast::<c_void>(), &nd, &mut pid, err)
        });
        if pid == 0 || dparts.binary_search(&pid).is_ok() {
            continue;
        }
        // SAFETY: ensures kept accumulators exist.
        crate::try_status!(unsafe {
            cold_ensure_kept(shape, has_time, kept_all, kept_months, kept_days, err)
        });
        if fold_cubes {
            let mut na = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            let mut nm = MaybeUninit::<SiftScopeMonthTableC>::zeroed();
            let mut ndays = MaybeUninit::<SiftScopeDayTableC>::zeroed();
            let mut nex = MaybeUninit::<SiftKeySubStateC>::zeroed();
            // SAFETY: zeroes `nex` and sets `shape`.
            unsafe {
                ptr::write_bytes(nex.as_mut_ptr(), 0, 1);
                (*nex.as_mut_ptr()).shape = shape;
            }
            let mut lok = false;
            // SAFETY: loads L1 node state.
            let st = unsafe {
                sift_rs_f2a_scope_load_l1_node_state(
                    old,
                    &nd,
                    shape,
                    dual,
                    na.as_mut_ptr(),
                    nm.as_mut_ptr(),
                    ndays.as_mut_ptr(),
                    nex.as_mut_ptr(),
                    &mut lok,
                    err,
                )
            };
            if !st.is_ok() || !lok {
                return st;
            }
            // SAFETY: merges `na` into `*kept_all`.
            let st = unsafe { scube_merge_inner(*kept_all, na.as_ptr(), ptr::null(), err) };
            // SAFETY: frees `na`.
            unsafe { sift_scube_free(na.as_mut_ptr()) };
            if !st.is_ok() {
                // SAFETY: frees remaining temporaries.
                unsafe {
                    sift_smonth_free(nm.as_mut_ptr());
                    sift_sday_free(ndays.as_mut_ptr());
                    sift_scope_sub_state_free(nex.as_mut_ptr());
                }
                return st;
            }
            // SAFETY: checks `*kept_months`.
            let km = unsafe { *kept_months };
            let mut mst = SiftStatus::Ok;
            if !km.is_null() {
                // SAFETY: merges `nm`.
                mst = unsafe { sift_rs_f2a_smonth_merge(km, shape, nm.as_ptr(), ptr::null(), err) };
            }
            // SAFETY: frees `nm`.
            unsafe { sift_smonth_free(nm.as_mut_ptr()) };
            if !mst.is_ok() {
                // SAFETY: frees remaining temporaries.
                unsafe {
                    sift_sday_free(ndays.as_mut_ptr());
                    sift_scope_sub_state_free(nex.as_mut_ptr());
                }
                return mst;
            }
            // SAFETY: checks `*kept_days`.
            let kd = unsafe { *kept_days };
            if !kd.is_null() {
                // SAFETY: merges `ndays`.
                mst =
                    unsafe { sift_rs_f2a_sday_merge(kd, shape, ndays.as_ptr(), ptr::null(), err) };
            }
            // SAFETY: frees `ndays`.
            unsafe { sift_sday_free(ndays.as_mut_ptr()) };
            if !mst.is_ok() {
                // SAFETY: frees `nex`.
                unsafe { sift_scope_sub_state_free(nex.as_mut_ptr()) };
                return mst;
            }
            // SAFETY: `nex` is valid.
            let nex_ex = unsafe { (*nex.as_ptr()).excl };
            if dual && !nex_ex.is_null() {
                // SAFETY: ensures `*kept_excl`.
                let st = unsafe { cold_ensure_excl(kept_excl, shape, err) };
                if !st.is_ok() {
                    // SAFETY: frees `nex`.
                    unsafe { sift_scope_sub_state_free(nex.as_mut_ptr()) };
                    return st;
                }
                // SAFETY: merges excl cubes/tables.
                let (kex, ne) = unsafe { (&mut **kept_excl, &*nex_ex) };
                // SAFETY: merges `all`.
                mst = unsafe { scube_merge_inner(&mut kex.all, &ne.all, ptr::null(), err) };
                if mst.is_ok() {
                    // SAFETY: merges `months`.
                    mst = unsafe {
                        sift_rs_f2a_smonth_merge(
                            &mut kex.months,
                            shape,
                            &ne.months,
                            ptr::null(),
                            err,
                        )
                    };
                }
                if mst.is_ok() {
                    // SAFETY: merges `days`.
                    mst = unsafe {
                        sift_rs_f2a_sday_merge(&mut kex.days, shape, &ne.days, ptr::null(), err)
                    };
                }
                // SAFETY: frees `nex`.
                unsafe { sift_scope_sub_state_free(nex.as_mut_ptr()) };
                crate::try_status!(mst);
            }
        } else if fold_days {
            // SAFETY: checks `*kept_days`.
            let kd = unsafe { *kept_days };
            if !kd.is_null() {
                let mut dok = false;
                // SAFETY: folds primary node days.
                let st =
                    unsafe { sift_rs_f2a_scope_fold_node_days(old, &nd, false, kd, &mut dok, err) };
                if !st.is_ok() || !dok {
                    return st;
                }
            }
            if dual && nd.excl_len > 0 && !kept_excl.is_null() {
                // SAFETY: ensures `*kept_excl`.
                crate::try_status!(unsafe { cold_ensure_excl(kept_excl, shape, err) });
                let mut dok = false;
                // SAFETY: folds excl node days.
                let st = unsafe {
                    sift_rs_f2a_scope_fold_node_days(
                        old,
                        &nd,
                        true,
                        &mut (**kept_excl).days,
                        &mut dok,
                        err,
                    )
                };
                if !st.is_ok() || !dok {
                    return st;
                }
            }
        }
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}
