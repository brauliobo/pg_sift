use super::*;

/// C-ABI export for `sift_scope_fold_repair`.
///
/// # Safety
/// `repair`, `src`, `all`, `loss`, and `seen` must be valid.
pub unsafe fn sift_scope_fold_repair(
    repair: *mut SiftScopeCubeAccC,
    src: *mut SiftScopeCubeAccC,
    all: &mut SiftScopeCubeAccC,
    loss: *const SiftScopeSubLossC,
    seen: &mut SiftMeasMaskC,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (rr, sr, ar, lr, seen_r) = (&mut *repair, &mut *src, &mut *all, &*loss, &mut *seen);
        let nmeas = u32::from(ar.shape.nmeas);
        for m in 0..nmeas {
            let leaf = &mut *rr.leaf.add(m as usize);
            let sleaf = &*sr.leaf.add(m as usize);
            if mm_test(lr.leaves, m)
                && sr.row_count > sleaf.nnull
                && (sleaf.zflags & SIFT_SLA_SKIP) == 0
            {
                crate::f2::cube::extrema::ext_merge_leaf(
                    &ar.shape,
                    m,
                    mm_test(*seen_r, m),
                    leaf,
                    sleaf,
                );
                mm_set(seen_r, m);
            }
            if mm_test(lr.float_leaves, m) && (sleaf.zflags & SIFT_SLA_SKIP) == 0 {
                scube_leaf_add_f(leaf, sleaf.sum_f);
            }
        }
        if mm_any(mm_or(lr.groups, lr.float_groups)) {
            let total_d = u32::from(ar.shape.ndims) + u32::from(ar.shape.nrollups);
            for d in 0..total_d {
                if (*repair_dim(ar, d)).overflow {
                    continue;
                }
                let sd = &*repair_dim(sr, d);
                let dd = repair_dim(rr, d);
                let dd_nk = u32::from((*dd).nk);
                let sd_nk = u32::from(sd.nk);
                let ash = ar.shape;
                let ssh = sr.shape;
                let rsh = rr.shape;
                for j in 0..sd.ngroups {
                    let from = dim_rec(&ssh, sd, j);
                    let to = sift_sdim_group_for(&rsh, dd, from.cast::<i64>());
                    let sm = rec_m(from, sd_nk);
                    let se = rec_ext(&ssh, from, sd_nk);
                    let dm = rec_m(to, dd_nk);
                    let de = rec_ext(&rsh, to, dd_nk);
                    for m in 0..nmeas {
                        let mi = m as usize;
                        let (sm_m, dm_m) = (&*sm.add(mi), &mut *dm.add(mi));
                        if mm_test(lr.groups, m) && sm_m.nn > 0 {
                            let (se_m, de_m) = (&*se.add(mi), &mut *de.add(mi));
                            crate::f2::cube::extrema::ext_merge_group(
                                &ash,
                                m,
                                dm_m.nn > 0,
                                de_m,
                                se_m,
                            );
                            dm_m.nn = 1;
                        }
                        if mm_test(lr.float_groups, m) {
                            dm_m.val.sum_f += sm_m.val.sum_f;
                        }
                    }
                }
            }
        }
        for d in 0..u32::from(ar.shape.ndsets) {
            if ((lr.dsets >> d) & 1) != 0 && !sr.dset[d as usize].is_null() {
                let mut n = 0u32;
                let ids = sift_scube_dset_ids(sr, d, &mut n);
                if (*sr.dset[d as usize]).overflow {
                    sift_scube_dset_append(rr, d, ptr::null(), 1);
                } else {
                    sift_scube_dset_append(rr, d, ids, n);
                }
            }
        }
    }
}

/// C-ABI export for `sift_scope_apply_repair`.
///
/// # Safety
/// `all`, `repair`, and `loss` must be valid.
pub unsafe fn sift_scope_apply_repair(
    all: &mut SiftScopeCubeAccC,
    repair: *mut SiftScopeCubeAccC,
    loss: *const SiftScopeSubLossC,
    seen: SiftMeasMaskC,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (ar, rr, lr) = (&mut *all, &mut *repair, &*loss);
        let nmeas = u32::from(ar.shape.nmeas);
        for m in 0..nmeas {
            let (al, rl) = (&mut *ar.leaf.add(m as usize), &*rr.leaf.add(m as usize));
            if mm_test(lr.float_leaves, m) {
                al.sum_f = rl.sum_f;
                al.zflags |= rl.zflags & SIFT_SLA_SKIP;
            }
            if mm_test(seen, m) {
                al.min = rl.min;
                al.max = rl.max;
                al.min_cnt = rl.min_cnt;
                al.max_cnt = rl.max_cnt;
            }
        }
        if mm_any(mm_or(lr.groups, lr.float_groups)) {
            let total_d = u32::from(ar.shape.ndims) + u32::from(ar.shape.nrollups);
            let ash = ar.shape;
            let rsh = rr.shape;
            for d in 0..total_d {
                let sd = repair_dim(rr, d);
                let dd = repair_dim(ar, d);
                if (*dd).overflow {
                    continue;
                }
                sift_sdim_sort(&rsh, sd);
                let (dd_ng, dd_nk, sd_nk) =
                    ((*dd).ngroups, u32::from((*dd).nk), u32::from((*sd).nk));
                for j in 0..dd_ng {
                    let to = dim_rec(&ash, &*dd, j);
                    let key = sift_pg_base::guard::opt_slice(to.cast::<i64>(), sd_nk as usize);
                    if let Ok(idx) = sift_sdim_search(&rsh, &*sd, key) {
                        let from = dim_rec(&rsh, &*sd, idx);
                        let se = rec_ext(&rsh, from, sd_nk);
                        let de = rec_ext(&ash, to, dd_nk);
                        let sm = rec_m(from, sd_nk);
                        let dm = rec_m(to, dd_nk);
                        for m in 0..nmeas {
                            let mi = m as usize;
                            if mm_test(lr.groups, m) {
                                *de.add(mi) = *se.add(mi);
                            }
                            if mm_test(lr.float_groups, m) {
                                (*dm.add(mi)).val.sum_f = (*sm.add(mi)).val.sum_f;
                            }
                        }
                    }
                }
            }
        }
        for d in 0..u32::from(ar.shape.ndsets) {
            if ((lr.dsets >> d) & 1) != 0 {
                let di = d as usize;
                core::mem::swap(&mut ar.dset[di], &mut rr.dset[di]);
            }
        }
    }
}

/// FFI entrypoint for `sift_scope_sub_state_init`.
///
/// # Safety
/// `st` must be valid.
pub unsafe fn sift_rs_f2a_scope_sub_state_init(
    st: *mut SiftKeySubStateC,
    shape: SiftScopeShapeC,
    has_time: bool,
    dual_excl: bool,
    null_filt: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = {
            ptr::write_bytes(st, 0, 1);
            &mut *st
        };
        s.shape = shape;
        s.l1_sh = meas_only_shape(shape);
        s.has_time = has_time;
        s.dual_excl = dual_excl;
        s.null_filt = null_filt;
        crate::try_status!(scube_init_inner(&mut s.all, shape, err));

        sift_smonth_init(&mut s.months);
        sift_sday_init(&mut s.days);

        SiftStatus::Ok
    }
}

/// C-ABI export for `sift_scope_sub_state_free`.
///
/// # Safety
/// `st` must be valid.
pub unsafe fn sift_scope_sub_state_free(st: *mut SiftKeySubStateC) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &mut *st;

        sift_scube_free(&mut s.all);
        sift_smonth_free(&mut s.months);
        sift_sday_free(&mut s.days);
        key_excl_free(&mut s.excl);
    }
}

/// FFI entrypoint for `sift_scope_sub_state_ensure_excl`.
///
/// # Safety
/// `st` must be valid.
pub unsafe fn sift_rs_f2a_scope_sub_state_ensure_excl(
    st: *mut SiftKeySubStateC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &mut *st;
        if s.excl.is_null() {
            let ex = palloc(size_of::<SiftKeyExclC>(), true).cast::<SiftKeyExclC>();
            s.excl = ex;
            crate::try_status!(scube_init_inner(&mut (*ex).all, s.shape, err));

            sift_smonth_init(&mut (*ex).months);
            sift_sday_init(&mut (*ex).days);
        }
        SiftStatus::Ok
    }
}

pub(super) unsafe fn project_cube_to_shape(
    c: *mut SiftScopeCubeAccC,
    want: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if shape_equal_ref(&(*c).shape, &want) {
            return SiftStatus::Ok;
        }
        let mut proj = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        crate::try_status!(scube_init_inner(proj.as_mut_ptr(), want, err));
        let st = sift_rs_f2a_scube_merge_leaves(proj.as_mut_ptr(), c, err);
        if !st.is_ok() {
            sift_scube_free(proj.as_mut_ptr());
            return st;
        }

        sift_scube_free(c);
        *c = proj.assume_init();

        SiftStatus::Ok
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn load_node_months(
    blk: *const c_char,
    cbase: u32,
    dir_off: u32,
    nmonths: u32,
    l1_sh: SiftScopeShapeC,
    months: *mut SiftScopeMonthTableC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let dir = blk.add(dir_off as usize);
        let mut ok = true;
        for j in 0..nmonths {
            if !ok {
                break;
            }
            let mut cell = SiftScopeMonthCellC::default();

            ptr::copy_nonoverlapping(
                dir.add((j as usize) * size_of::<SiftScopeMonthCellC>())
                    .cast::<u8>(),
                ptr::from_mut(&mut cell).cast::<u8>(),
                size_of::<SiftScopeMonthCellC>(),
            );

            let mut mc = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            crate::check_status(sift_rs_f2a_scube_read_bytes(
                blk.add((cell.cube_off - cbase) as usize),
                cell.cube_len,
                mc.as_mut_ptr(),
                true,
                true,
                &mut ok,
                err,
            ))?;
            if ok {
                let st = project_cube_to_shape(mc.as_mut_ptr(), l1_sh, err);
                if !st.is_ok() {
                    sift_scube_free(mc.as_mut_ptr());
                    return Err(st);
                }
                let st = sift_rs_f2a_smonth_merge_cube(
                    months,
                    l1_sh,
                    cell.month_id,
                    mc.as_ptr(),
                    ptr::null(),
                    err,
                );
                sift_scube_free(mc.as_mut_ptr());
                if !st.is_ok() {
                    return Err(st);
                }
            }
        }
        Ok(ok)
    }
}

/// FFI entrypoint for `sift_scope_load_l1_node_state`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2a_scope_load_l1_node_state(
    old: *const SiftScopeMetaC,
    nd: *const SiftScopeL1NodeC,
    l1_sh: SiftScopeShapeC,
    dual_excl: bool,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    excl: *mut SiftKeySubStateC,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (oldr, ndr) = (&*old, &*nd);
        let base = if (ndr.flags & SIFT_L1_REL_OFF) != 0 {
            0
        } else {
            ndr.ref_off
        };
        let cbase = if (ndr.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0 {
            0
        } else {
            base
        };
        let mut blk_off = 0u64;
        crate::try_status!(sift_rs_f2a_scope_l1_base(old, nd, &mut blk_off, err));
        let blen = (block_end(ndr) - u64::from(base)) as u32;
        let (owned, blk) = match crate::f2::cube::bytes_view(
            ptr::from_ref(&oldr.l1),
            blk_off,
            u64::from(blen),
            err,
        ) {
            Ok(v) => v,
            Err(st) => return st,
        };

        sift_smonth_init(months);
        sift_sday_init(days);

        let mut ok = false;
        let mut status = sift_rs_f2a_scube_read_bytes(
            blk.add((ndr.all_cube_off - base) as usize),
            ndr.all_cube_len,
            all,
            true,
            true,
            &mut ok,
            err,
        );
        if status.is_ok() && ok {
            status = project_cube_to_shape(all, l1_sh, err);
        }
        if status.is_ok() && ok && ndr.nmonths > 0 {
            match load_node_months(
                blk,
                cbase,
                ndr.month_dir_off - base,
                u32::from(ndr.nmonths),
                l1_sh,
                months,
                err,
            ) {
                Ok(v) => ok = v,
                Err(st) => status = st,
            }
        }
        if status.is_ok() && ok && ndr.day_len > 0 {
            status = sift_rs_f2a_l1_days_read(
                blk.add((ndr.day_off - base) as usize),
                ndr.day_len,
                days,
                &mut ok,
                err,
            );
        }
        if status.is_ok() && ok && (ndr.flags & SIFT_L1_MONTHS_FROM_DAYS) != 0 {
            if (*days).n > 0 {
                status = sift_rs_f2a_smonth_from_days(months, l1_sh, days, err);
            }
        }
        if status.is_ok() && ok && dual_excl && ndr.excl_len > 0 {
            status = sift_rs_f2a_scope_sub_state_ensure_excl(excl, err);
            if status.is_ok() {
                let ex = &mut *(*excl).excl;
                status = sift_rs_f2a_l1_excl_read(
                    blk.add((ndr.excl_off - base) as usize),
                    ndr.excl_len,
                    &mut ex.all,
                    &mut ex.months,
                    &mut ex.days,
                    &mut ok,
                    err,
                );
                if status.is_ok() && ok && !shape_equal_ref(&ex.all.shape, &l1_sh) {
                    status = project_cube_to_shape(&mut ex.all, l1_sh, err);
                    for j in 0..(ex.months.n as usize) {
                        if !status.is_ok() {
                            break;
                        }
                        status = project_cube_to_shape(&mut (*ex.months.e.add(j)).cube, l1_sh, err);
                    }
                }
            }
        }
        pfree(owned);
        crate::try_status!(status);
        *ok_out = ok;
        SiftStatus::Ok
    }
}

/// FFI entrypoint for `sift_scope_load_l2_state`.
///
/// # Safety
/// `old`, `r`, `l2`, and `ok_out` must be valid.
pub unsafe fn sift_rs_f2a_scope_load_l2_state(
    old: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    ord: u32,
    l2: *mut SiftKeySubStateC,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (oldr, rr) = {
            *ok_out = false;
            (&*old, &*r)
        };
        let mut all = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        let mut have = false;
        let st = sift_f2a_scope_key_cube(
            old,
            r,
            SIFT_SCOPE_NO_MONTH,
            all.as_mut_ptr(),
            &mut have,
            err,
        );
        if !st.is_ok() || !have {
            return st;
        }
        let all = all.assume_init();
        let has_time = oldr.hdr.time_leaf >= 0;
        let dual_excl = (oldr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;
        let null_filt = (oldr.hdr.flags & SIFT_SMETA_NULL_FILTERED) != 0;

        if (rr.flags & SIFT_L2_PART_LOCAL) != 0 {
            let mut ka = ptr::null_mut();
            let mut km = ptr::null_mut();
            let mut kd = ptr::null_mut();
            let mut ke = ptr::null_mut();
            let mut vok = false;
            let shape = all.shape;
            let st = sift_rs_f2a_v3_load_cold(
                old,
                r,
                ord,
                ptr::null(),
                0,
                shape,
                &mut ka,
                &mut km,
                &mut kd,
                &mut ke,
                &mut vok,
                err,
            );
            let mut all_drop = all;
            sift_scube_free(&mut all_drop);
            if !st.is_ok() || !vok || ka.is_null() {
                return st;
            }
            crate::try_status!(sift_rs_f2a_scope_sub_state_init(
                l2, shape, has_time, dual_excl, null_filt, err
            ));
            let l2r = &mut *l2;
            let st = scube_merge_inner(&mut l2r.all, ka, ptr::null(), err);
            crate::f2::cube::kept::free_pg_table(ka, sift_scube_free);
            crate::try_status!(st);
            if !km.is_null() {
                let st = sift_rs_f2a_smonth_merge(&mut l2r.months, l2r.shape, km, ptr::null(), err);
                crate::f2::cube::kept::free_pg_table(km, sift_smonth_free);
                crate::try_status!(st);
            }
            if !kd.is_null() {
                let st = sift_rs_f2a_sday_merge(&mut l2r.days, l2r.shape, kd, ptr::null(), err);
                crate::f2::cube::kept::free_pg_table(kd, sift_sday_free);
                crate::try_status!(st);
            }
            l2r.excl = ke;
            *ok_out = true;
            return SiftStatus::Ok;
        }

        let st =
            sift_rs_f2a_scope_sub_state_init(l2, all.shape, has_time, dual_excl, null_filt, err);
        if !st.is_ok() {
            let mut all_drop = all;
            sift_scube_free(&mut all_drop);
            return st;
        }
        let l2r = {
            let lr = &mut *l2;
            sift_scube_free(&mut lr.all);
            lr.all = all;
            lr
        };
        if l2r.has_time && rr.nmonths > 0 {
            let cbase = if (rr.flags & (SIFT_L2_REL_OFF | SIFT_L2_CELL_REL)) != 0 {
                ((rr.reserved1[1] >> 32) << 32) | u64::from(rr.all_cube_off)
            } else {
                0
            };
            let nm = rr.nmonths as usize;
            let mut cells = vec![SiftScopeMonthCellC::default(); nm];
            let mdoff = sift_f2a_l2_month_dir_off(r);
            crate::try_status!(sift_f2a_bytes_read(
                ptr::from_ref(&oldr.l2),
                mdoff,
                (nm * size_of::<SiftScopeMonthCellC>()) as u64,
                cells.as_mut_ptr().cast::<c_void>(),
                err,
            ));
            for cell in &cells {
                let off = cbase + u64::from(cell.cube_off);
                let len = u64::from(cell.cube_len);
                if off > oldr.l2.len || len > oldr.l2.len - off {
                    return SiftStatus::Ok;
                }
                let mut mc = match crate::f2::cube::cube::ops::read_cube_opt(
                    old,
                    ptr::from_ref(&oldr.l2),
                    off,
                    cell.cube_len,
                    need_all_mask(),
                    err,
                ) {
                    Ok(Some(v)) => v,
                    Ok(None) => return SiftStatus::Ok,
                    Err(st) => return st,
                };
                let st = sift_rs_f2a_smonth_merge_cube(
                    &mut l2r.months,
                    l2r.shape,
                    cell.month_id,
                    &mc,
                    ptr::null(),
                    err,
                );
                sift_scube_free(&mut mc);
                crate::try_status!(st);
            }
        }
        if l2r.has_time && oldr.dayblocks.len > 0 {
            crate::try_status!(sift_f2a_dayblocks_unpack_key(old, ord, &mut l2r.days, err));
        }
        if l2r.dual_excl && oldr.excl.len > 0 {
            crate::try_status!(sift_f2a_scope_excl_merge_key(
                old,
                ord,
                l2r.shape,
                &mut l2r.excl,
                err
            ));
        }
        *ok_out = true;
        SiftStatus::Ok
    }
}
