use super::*;
use sift_pg_base::zero::FromZeros;
pub unsafe fn sift_scope_fold_repair(
    repair: &mut SiftScopeCubeAccC,
    src: *mut SiftScopeCubeAccC,
    all: &mut SiftScopeCubeAccC,
    loss: &SiftScopeSubLossC,
    seen: &mut SiftMeasMaskC,
) {
    unsafe {
        let (rr, sr, ar, lr, seen_r) = (repair, &mut *src, &mut *all, loss, &mut *seen);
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
                let (sd_nk, ash, ssh, rsh) = (u32::from(sd.nk), ar.shape, sr.shape, rr.shape);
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
pub unsafe fn sift_scope_apply_repair(
    all: &mut SiftScopeCubeAccC,
    repair: &mut SiftScopeCubeAccC,
    loss: &SiftScopeSubLossC,
    seen: SiftMeasMaskC,
) {
    unsafe {
        let (ar, rr, lr) = (&mut *all, repair, loss);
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
            let (ash, rsh) = (ar.shape, rr.shape);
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
pub unsafe fn sift_rs_f2a_scope_sub_state_init(
    st: *mut SiftKeySubStateC,
    shape: SiftScopeShapeC,
    has_time: bool,
    dual_excl: bool,
    null_filt: bool,
) -> Result<(), sift_host::SiftError> {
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
        scube_init_inner(&mut s.all, shape)?;
        sift_smonth_init(&mut s.months);
        sift_sday_init(&mut s.days);
        Ok(())
    }
}
pub unsafe fn sift_scope_sub_state_free(st: *mut SiftKeySubStateC) {
    unsafe {
        let s = &mut *st;
        sift_scube_free(&mut s.all);
        sift_smonth_free(&mut s.months);
        sift_sday_free(&mut s.days);
        key_excl_free(&mut s.excl);
    }
}
pub unsafe fn sift_rs_f2a_scope_sub_state_ensure_excl(
    st: *mut SiftKeySubStateC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let s = &mut *st;
        if s.excl.is_null() {
            let ex = palloc(size_of::<SiftKeyExclC>(), true).cast::<SiftKeyExclC>();
            s.excl = ex;
            crate::try_status!(crate::status_of(
                err,
                scube_init_inner(&mut (*ex).all, s.shape)
            ));
            sift_smonth_init(&mut (*ex).months);
            sift_sday_init(&mut (*ex).days);
        }
        SiftStatus::Ok
    })
}
pub(super) unsafe fn project_cube_to_shape(
    c: *mut SiftScopeCubeAccC,
    want: SiftScopeShapeC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        if shape_equal_ref(&(*c).shape, &want) {
            return SiftStatus::Ok;
        }
        let mut proj = SiftScopeCubeAccC::default();
        crate::try_status!(crate::status_of(err, scube_init_inner(&raw mut proj, want)));
        let st = crate::status_of(err, sift_rs_f2a_scube_merge_leaves(&raw mut proj, c));
        if !st.is_ok() {
            sift_scube_free(&raw mut proj);
            return st;
        }
        sift_scube_free(c);
        *c = proj;
        SiftStatus::Ok
    })
}
pub(super) unsafe fn load_node_months(
    blk: *const c_char,
    cbase: u32,
    dir_off: u32,
    nmonths: u32,
    l1_sh: SiftScopeShapeC,
    months: *mut SiftScopeMonthTableC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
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
            let mut mc = SiftScopeCubeAccC::default();
            crate::check_status(crate::status_of(
                err,
                sift_rs_f2a_scube_read_bytes(
                    blk.add((cell.cube_off - cbase) as usize),
                    cell.cube_len,
                    &raw mut mc,
                    true,
                    true,
                    &mut ok,
                ),
            ))?;
            if ok {
                let st = crate::status_of(err, project_cube_to_shape(&raw mut mc, l1_sh));
                if !st.is_ok() {
                    sift_scube_free(&raw mut mc);
                    return Err(st);
                }
                let st = crate::status_of(
                    err,
                    sift_rs_f2a_smonth_merge_cube(
                        months,
                        l1_sh,
                        cell.month_id,
                        &raw const mc,
                        ptr::null(),
                    ),
                );
                sift_scube_free(&raw mut mc);
                st.into_result()?;
            }
        }
        Ok(ok)
    }
}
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
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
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
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_scope_l1_base(old, nd, &mut blk_off)
        ));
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
        let mut status = crate::status_of(
            err,
            sift_rs_f2a_scube_read_bytes(
                blk.add((ndr.all_cube_off - base) as usize),
                ndr.all_cube_len,
                all,
                true,
                true,
                &mut ok,
            ),
        );
        if status.is_ok() && ok {
            status = crate::status_of(err, project_cube_to_shape(all, l1_sh));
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
            status = crate::status_of(
                err,
                sift_rs_f2a_l1_days_read(
                    blk.add((ndr.day_off - base) as usize),
                    ndr.day_len,
                    days,
                    &mut ok,
                ),
            );
        }
        if status.is_ok() && ok && (ndr.flags & SIFT_L1_MONTHS_FROM_DAYS) != 0 {
            if (*days).n > 0 {
                status = crate::status_of(err, sift_rs_f2a_smonth_from_days(months, l1_sh, days));
            }
        }
        if status.is_ok() && ok && dual_excl && ndr.excl_len > 0 {
            status = crate::status_of(err, sift_rs_f2a_scope_sub_state_ensure_excl(excl));
            if status.is_ok() {
                let ex = &mut *(*excl).excl;
                status = crate::status_of(
                    err,
                    sift_rs_f2a_l1_excl_read(
                        blk.add((ndr.excl_off - base) as usize),
                        ndr.excl_len,
                        &mut ex.all,
                        &mut ex.months,
                        &mut ex.days,
                        &mut ok,
                    ),
                );
                if status.is_ok() && ok && !shape_equal_ref(&ex.all.shape, &l1_sh) {
                    status = crate::status_of(err, project_cube_to_shape(&mut ex.all, l1_sh));
                    for j in 0..(ex.months.n as usize) {
                        if !status.is_ok() {
                            break;
                        }
                        status = crate::status_of(
                            err,
                            project_cube_to_shape(&mut (*ex.months.e.add(j)).cube, l1_sh),
                        );
                    }
                }
            }
        }
        pfree(owned);
        crate::try_status!(status);
        *ok_out = ok;
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_scope_load_l2_state(
    old: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    ord: u32,
    l2: *mut SiftKeySubStateC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (oldr, rr) = {
            *ok_out = false;
            (&*old, &*r)
        };
        let mut all: SiftScopeCubeAccC = FromZeros::new_zeroed();
        let mut have = false;
        let st = crate::status_of(
            err,
            sift_f2a_scope_key_cube(old, r, SIFT_SCOPE_NO_MONTH, &raw mut all, &mut have),
        );
        if !st.is_ok() || !have {
            return st;
        }
        let has_time = oldr.hdr.time_leaf >= 0;
        let dual_excl = (oldr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;
        let null_filt = (oldr.hdr.flags & SIFT_SMETA_NULL_FILTERED) != 0;
        if (rr.flags & SIFT_L2_PART_LOCAL) != 0 {
            let shape = all.shape;
            let loaded = load_cold(old, r, ord, &[], shape, err);
            let mut all_drop = all;
            sift_scube_free(&mut all_drop);
            let mut tables = match loaded {
                Ok(Some(tables)) if !tables.all.is_null() => tables,
                Ok(_) => return SiftStatus::Ok,
                Err(st) => return st,
            };
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scope_sub_state_init(l2, shape, has_time, dual_excl, null_filt)
            ));
            let l2r = &mut *l2;
            crate::try_status!(crate::status_of(
                err,
                scube_merge_inner(&mut l2r.all, tables.all, ptr::null())
            ));
            if !tables.months.is_null() {
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_smonth_merge(
                        &mut l2r.months,
                        l2r.shape,
                        tables.months,
                        ptr::null()
                    )
                ));
            }
            if !tables.days.is_null() {
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_sday_merge(&mut l2r.days, l2r.shape, tables.days, ptr::null())
                ));
            }
            l2r.excl = core::mem::take(&mut tables.excl);
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let st = crate::status_of(
            err,
            sift_rs_f2a_scope_sub_state_init(l2, all.shape, has_time, dual_excl, null_filt),
        );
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
            let mdoff = sift_f2a_l2_month_dir_off(&*r);
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_bytes_read(
                    ptr::from_ref(&oldr.l2),
                    mdoff,
                    (nm * size_of::<SiftScopeMonthCellC>()) as u64,
                    cells.as_mut_ptr().cast()
                )
            ));
            for cell in &cells {
                let (off, len) = (cbase + u64::from(cell.cube_off), u64::from(cell.cube_len));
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
                let st = crate::status_of(
                    err,
                    sift_rs_f2a_smonth_merge_cube(
                        &mut l2r.months,
                        l2r.shape,
                        cell.month_id,
                        &mc,
                        ptr::null(),
                    ),
                );
                sift_scube_free(&mut mc);
                crate::try_status!(st);
            }
        }
        if l2r.has_time && oldr.dayblocks.len > 0 {
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_dayblocks_unpack_key(old, ord, &mut l2r.days)
            ));
        }
        if l2r.dual_excl && oldr.excl.len > 0 {
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_scope_excl_merge_key(old, ord, l2r.shape, &mut l2r.excl)
            ));
        }
        *ok_out = true;
        SiftStatus::Ok
    })
}
