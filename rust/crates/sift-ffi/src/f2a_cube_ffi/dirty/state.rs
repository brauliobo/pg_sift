use super::*;

/// C-ABI export for `sift_scope_fold_repair`.
///
/// # Safety
/// `repair`, `src`, `all`, `loss`, and `seen` must be valid.
pub unsafe extern "C" fn sift_scope_fold_repair(
    repair: *mut SiftScopeCubeAccC,
    src: *mut SiftScopeCubeAccC,
    all: *mut SiftScopeCubeAccC,
    loss: *const SiftScopeSubLossC,
    seen: *mut SiftMeasMaskC,
) {
    // SAFETY: all pointers are valid.
    let (rr, sr, ar, lr, seen_r) =
        unsafe { (&mut *repair, &mut *src, &mut *all, &*loss, &mut *seen) };
    let nmeas = u32::from(ar.shape.nmeas);
    for m in 0..nmeas {
        // SAFETY: `m < nmeas`.
        let leaf = unsafe { &mut *rr.leaf.add(m as usize) };
        // SAFETY: `m < nmeas`.
        let sleaf = unsafe { &*sr.leaf.add(m as usize) };
        if mm_test(lr.leaves, m)
            && sr.row_count > sleaf.nnull
            && (sleaf.zflags & SIFT_SLA_SKIP) == 0
        {
            crate::f2a_cube_ffi::extrema::ext_merge_leaf(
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
            // SAFETY: checks overflow flag on `all`'s dim/rollup `d`.
            if unsafe { (*repair_dim(ar, d)).overflow } {
                continue;
            }
            // SAFETY: accesses dim/rollup `d` of `src` and `repair`.
            let sd = unsafe { &*repair_dim(sr, d) };
            let dd = repair_dim(rr, d);
            // SAFETY: `dd` is valid.
            let dd_nk = u32::from(unsafe { (*dd).nk });
            let sd_nk = u32::from(sd.nk);
            let ash = ar.shape;
            let ssh = sr.shape;
            let rsh = rr.shape;
            for j in 0..sd.ngroups {
                // SAFETY: accesses group record `j` in `sd` and gets/creates target in `dd`.
                let from = unsafe { dim_rec(&ssh, sd, j) };
                // SAFETY: looks up or inserts group in `dd`.
                let to = unsafe { sift_sdim_group_for(&rsh, dd, from.cast::<i64>()) };
                // SAFETY: accesses group measures & extrema.
                let sm = unsafe { rec_m(from, sd_nk) };
                // SAFETY: accesses group extrema.
                let se = unsafe { rec_ext(&ssh, from, sd_nk) };
                // SAFETY: accesses target group measures.
                let dm = unsafe { rec_m(to, dd_nk) };
                // SAFETY: accesses target group extrema.
                let de = unsafe { rec_ext(&rsh, to, dd_nk) };
                for m in 0..nmeas {
                    let mi = m as usize;
                    // SAFETY: `mi < nmeas`.
                    let sm_m = unsafe { &*sm.add(mi) };
                    // SAFETY: `mi < nmeas`.
                    let dm_m = unsafe { &mut *dm.add(mi) };
                    if mm_test(lr.groups, m) && sm_m.nn > 0 {
                        // SAFETY: `mi < nmeas`.
                        let (se_m, de_m) = unsafe { (&*se.add(mi), &mut *de.add(mi)) };
                        crate::f2a_cube_ffi::extrema::ext_merge_group(
                            &ash,
                            m,
                            dm_m.nn > 0,
                            de_m,
                            se_m,
                        );
                        dm_m.nn = 1;
                    }
                    if mm_test(lr.float_groups, m) {
                        // SAFETY: union field `sum_f` for float measure.
                        unsafe { dm_m.val.sum_f += sm_m.val.sum_f };
                    }
                }
            }
        }
    }
    for d in 0..u32::from(ar.shape.ndsets) {
        if ((lr.dsets >> d) & 1) != 0 && !sr.dset[d as usize].is_null() {
            let mut n = 0u32;
            // SAFETY: reads distinct set ids.
            let ids = unsafe { sift_scube_dset_ids(sr, d, &mut n) };
            // SAFETY: checks overflow flag.
            if unsafe { (*sr.dset[d as usize]).overflow } {
                // SAFETY: marks overflow in `repair`.
                unsafe { sift_scube_dset_append(rr, d, ptr::null(), 1) };
            } else {
                // SAFETY: appends ids into `repair`.
                unsafe { sift_scube_dset_append(rr, d, ids, n) };
            }
        }
    }
}

/// C-ABI export for `sift_scope_apply_repair`.
///
/// # Safety
/// `all`, `repair`, and `loss` must be valid.
pub unsafe extern "C" fn sift_scope_apply_repair(
    all: *mut SiftScopeCubeAccC,
    repair: *mut SiftScopeCubeAccC,
    loss: *const SiftScopeSubLossC,
    seen: SiftMeasMaskC,
) {
    // SAFETY: all pointers are valid.
    let (ar, rr, lr) = unsafe { (&mut *all, &mut *repair, &*loss) };
    let nmeas = u32::from(ar.shape.nmeas);
    for m in 0..nmeas {
        // SAFETY: `m < nmeas`.
        let al = unsafe { &mut *ar.leaf.add(m as usize) };
        // SAFETY: `m < nmeas`.
        let rl = unsafe { &*rr.leaf.add(m as usize) };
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
            // SAFETY: `dd` is valid.
            if unsafe { (*dd).overflow } {
                continue;
            }
            // SAFETY: sorts `sd` before binary search.
            unsafe { sift_sdim_sort(&rsh, sd) };
            // SAFETY: `sd` and `dd` are valid.
            let (dd_ng, dd_nk, sd_nk) =
                unsafe { ((*dd).ngroups, u32::from((*dd).nk), u32::from((*sd).nk)) };
            for j in 0..dd_ng {
                // SAFETY: accesses record `j` in `dd`.
                let to = unsafe { dim_rec(&ash, &*dd, j) };
                let mut found = false;
                // SAFETY: searches `sd` for key at `to`.
                let idx = unsafe { sift_sdim_search(&rsh, sd, to.cast::<i64>(), &mut found) };
                if found {
                    // SAFETY: accesses matching record in `sd`.
                    let from = unsafe { dim_rec(&rsh, &*sd, idx) };
                    // SAFETY: accesses extrema and measures.
                    let se = unsafe { rec_ext(&rsh, from, sd_nk) };
                    // SAFETY: accesses target extrema.
                    let de = unsafe { rec_ext(&ash, to, dd_nk) };
                    // SAFETY: accesses source measures.
                    let sm = unsafe { rec_m(from, sd_nk) };
                    // SAFETY: accesses target measures.
                    let dm = unsafe { rec_m(to, dd_nk) };
                    for m in 0..nmeas {
                        let mi = m as usize;
                        if mm_test(lr.groups, m) {
                            // SAFETY: `mi < nmeas`.
                            unsafe { *de.add(mi) = *se.add(mi) };
                        }
                        if mm_test(lr.float_groups, m) {
                            // SAFETY: `mi < nmeas`.
                            unsafe { (*dm.add(mi)).val.sum_f = (*sm.add(mi)).val.sum_f };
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

/// FFI entrypoint for `sift_scope_sub_state_init`.
///
/// # Safety
/// `st` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_sub_state_init(
    st: *mut SiftKeySubStateC,
    shape: SiftScopeShapeC,
    has_time: bool,
    dual_excl: bool,
    null_filt: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zeroes `st` and initializes fields.
    let s = unsafe {
        ptr::write_bytes(st, 0, 1);
        &mut *st
    };
    s.shape = shape;
    s.l1_sh = meas_only_shape(shape);
    s.has_time = has_time;
    s.dual_excl = dual_excl;
    s.null_filt = null_filt;
    // SAFETY: initializes cubes/tables.
    crate::try_status!(unsafe { scube_init_inner(&mut s.all, shape, err) });
    // SAFETY: initializes month/day tables.
    unsafe {
        sift_smonth_init(&mut s.months);
        sift_sday_init(&mut s.days);
    }
    SiftStatus::Ok
}

/// C-ABI export for `sift_scope_sub_state_free`.
///
/// # Safety
/// `st` must be valid.
pub unsafe extern "C" fn sift_scope_sub_state_free(st: *mut SiftKeySubStateC) {
    // SAFETY: `st` is valid.
    let s = unsafe { &mut *st };
    // SAFETY: frees all owned sub-structures.
    unsafe {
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
pub unsafe extern "C" fn sift_rs_f2a_scope_sub_state_ensure_excl(
    st: *mut SiftKeySubStateC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `st` is valid.
    let s = unsafe { &mut *st };
    if s.excl.is_null() {
        // SAFETY: allocates zeroed `SiftKeyExclC`.
        let ex = unsafe { palloc(size_of::<SiftKeyExclC>(), true) }.cast::<SiftKeyExclC>();
        s.excl = ex;
        // SAFETY: initializes excl tables.
        crate::try_status!(unsafe { scube_init_inner(&mut (*ex).all, s.shape, err) });
        // SAFETY: initializes excl month/day tables.
        unsafe {
            sift_smonth_init(&mut (*ex).months);
            sift_sday_init(&mut (*ex).days);
        }
    }
    SiftStatus::Ok
}

pub(super) unsafe fn project_cube_to_shape(
    c: *mut SiftScopeCubeAccC,
    want: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `c` is valid.
    if shape_equal_ref(unsafe { &(*c).shape }, &want) {
        return SiftStatus::Ok;
    }
    let mut proj = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    // SAFETY: initializes projected cube.
    crate::try_status!(unsafe { scube_init_inner(proj.as_mut_ptr(), want, err) });
    // SAFETY: merges leaf measures.
    let st = unsafe { sift_rs_f2a_scube_merge_leaves(proj.as_mut_ptr(), c, err) };
    if !st.is_ok() {
        // SAFETY: frees `proj`.
        unsafe { sift_scube_free(proj.as_mut_ptr()) };
        return st;
    }
    // SAFETY: replaces `c` with `proj`.
    unsafe {
        sift_scube_free(c);
        *c = proj.assume_init();
    }
    SiftStatus::Ok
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
    // SAFETY: `dir_off` is within `blk`.
    let dir = unsafe { blk.add(dir_off as usize) };
    let mut ok = true;
    for j in 0..nmonths {
        if !ok {
            break;
        }
        let mut cell = SiftScopeMonthCellC::default();
        // SAFETY: copies `SiftScopeMonthCellC`.
        unsafe {
            ptr::copy_nonoverlapping(
                dir.add((j as usize) * size_of::<SiftScopeMonthCellC>())
                    .cast::<u8>(),
                ptr::from_mut(&mut cell).cast::<u8>(),
                size_of::<SiftScopeMonthCellC>(),
            );
        }
        let mut mc = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        // SAFETY: decodes month cube.
        let st = unsafe {
            sift_rs_f2a_scube_read_bytes(
                blk.add((cell.cube_off - cbase) as usize),
                cell.cube_len,
                mc.as_mut_ptr(),
                true,
                true,
                &mut ok,
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        if ok {
            // SAFETY: projects and merges into `months`.
            let st = unsafe { project_cube_to_shape(mc.as_mut_ptr(), l1_sh, err) };
            if !st.is_ok() {
                // SAFETY: frees `mc`.
                unsafe { sift_scube_free(mc.as_mut_ptr()) };
                return Err(st);
            }
            // SAFETY: merges month cube.
            let st = unsafe {
                sift_rs_f2a_smonth_merge_cube(
                    months,
                    l1_sh,
                    cell.month_id,
                    mc.as_ptr(),
                    ptr::null(),
                    err,
                )
            };
            // SAFETY: frees `mc`.
            unsafe { sift_scube_free(mc.as_mut_ptr()) };
            if !st.is_ok() {
                return Err(st);
            }
        }
    }
    Ok(ok)
}

/// FFI entrypoint for `sift_scope_load_l1_node_state`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_load_l1_node_state(
    old: *const SiftScopeMetaC,
    nd: *const SiftScopeL1NodeC,
    l1_sh: SiftScopeShapeC,
    dual_excl: bool,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    excl: *mut SiftKeySubStateC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `old` and `nd` are valid.
    let (oldr, ndr) = unsafe { (&*old, &*nd) };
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
    // SAFETY: computes L1 base offset.
    crate::try_status!(unsafe { sift_rs_f2a_scope_l1_base(old, nd, &mut blk_off, err) });
    let blen = (block_end(ndr) - u64::from(base)) as u32;
    // SAFETY: views section bytes.
    let (owned, blk) = match unsafe {
        crate::f2a_cube_ffi::bytes_view(
            ptr::from_ref(&oldr.l1).cast::<c_void>(),
            blk_off,
            u64::from(blen),
            err,
        )
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: initializes output tables.
    unsafe {
        sift_smonth_init(months);
        sift_sday_init(days);
    }
    let mut ok = false;
    // SAFETY: decodes `all` cube.
    let mut status = unsafe {
        sift_rs_f2a_scube_read_bytes(
            blk.add((ndr.all_cube_off - base) as usize),
            ndr.all_cube_len,
            all,
            true,
            true,
            &mut ok,
            err,
        )
    };
    if status.is_ok() && ok {
        // SAFETY: projects `all` to `l1_sh`.
        status = unsafe { project_cube_to_shape(all, l1_sh, err) };
    }
    if status.is_ok() && ok && ndr.nmonths > 0 {
        // SAFETY: loads node month cubes.
        match unsafe {
            load_node_months(
                blk,
                cbase,
                ndr.month_dir_off - base,
                u32::from(ndr.nmonths),
                l1_sh,
                months,
                err,
            )
        } {
            Ok(v) => ok = v,
            Err(st) => status = st,
        }
    }
    if status.is_ok() && ok && ndr.day_len > 0 {
        // SAFETY: decodes L1 day table.
        status = unsafe {
            sift_rs_f2a_l1_days_read(
                blk.add((ndr.day_off - base) as usize),
                ndr.day_len,
                days,
                &mut ok,
                err,
            )
        };
    }
    if status.is_ok() && ok && (ndr.flags & SIFT_L1_MONTHS_FROM_DAYS) != 0 {
        // SAFETY: `days` is valid.
        if unsafe { (*days).n } > 0 {
            // SAFETY: derives months from days.
            status = unsafe { sift_rs_f2a_smonth_from_days(months, l1_sh, days, err) };
        }
    }
    if status.is_ok() && ok && dual_excl && ndr.excl_len > 0 {
        // SAFETY: ensures `excl` sub-state exists.
        status = unsafe { sift_rs_f2a_scope_sub_state_ensure_excl(excl, err) };
        if status.is_ok() {
            // SAFETY: `excl->excl` is non-null.
            let ex = unsafe { &mut *(*excl).excl };
            // SAFETY: decodes L1 excl block.
            status = unsafe {
                sift_rs_f2a_l1_excl_read(
                    blk.add((ndr.excl_off - base) as usize),
                    ndr.excl_len,
                    &mut ex.all,
                    &mut ex.months,
                    &mut ex.days,
                    &mut ok,
                    err,
                )
            };
            if status.is_ok() && ok && !shape_equal_ref(&ex.all.shape, &l1_sh) {
                // SAFETY: projects excl cubes to `l1_sh`.
                status = unsafe { project_cube_to_shape(&mut ex.all, l1_sh, err) };
                for j in 0..(ex.months.n as usize) {
                    if !status.is_ok() {
                        break;
                    }
                    // SAFETY: `j < ex.months.n`.
                    status = unsafe {
                        project_cube_to_shape(&mut (*ex.months.e.add(j)).cube, l1_sh, err)
                    };
                }
            }
        }
    }
    // SAFETY: frees view copy if allocated.
    unsafe { pfree(owned.cast::<c_void>()) };
    crate::try_status!(status);
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_load_l2_state`.
///
/// # Safety
/// `old`, `r`, `l2`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_load_l2_state(
    old: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    ord: u32,
    l2: *mut SiftKeySubStateC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `old`, `r`, `ok_out` are valid.
    let (oldr, rr) = unsafe {
        *ok_out = false;
        (&*old, &*r)
    };
    let mut all = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut have = false;
    // SAFETY: reads all-time L2 cube.
    let st = unsafe {
        sift_f2a_scope_key_cube(
            old.cast::<c_void>(),
            r,
            SIFT_SCOPE_NO_MONTH,
            all.as_mut_ptr(),
            &mut have,
            err,
        )
    };
    if !st.is_ok() || !have {
        return st;
    }
    // SAFETY: `all` is initialized.
    let all = unsafe { all.assume_init() };
    let has_time = oldr.hdr.time_leaf >= 0;
    let dual_excl = (oldr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;
    let null_filt = (oldr.hdr.flags & SIFT_SMETA_NULL_FILTERED) != 0;

    if (rr.flags & SIFT_L2_PART_LOCAL) != 0 {
        let mut ka: *mut SiftScopeCubeAccC = ptr::null_mut();
        let mut km: *mut SiftScopeMonthTableC = ptr::null_mut();
        let mut kd: *mut SiftScopeDayTableC = ptr::null_mut();
        let mut ke: *mut SiftKeyExclC = ptr::null_mut();
        let mut vok = false;
        let shape = all.shape;
        // SAFETY: loads v3 cold partition contributions.
        let st = unsafe {
            sift_rs_f2a_v3_load_cold(
                old.cast::<c_void>(),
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
            )
        };
        let mut all_drop = all;
        // SAFETY: frees temporary `all`.
        unsafe { sift_scube_free(&mut all_drop) };
        if !st.is_ok() || !vok || ka.is_null() {
            return st;
        }
        // SAFETY: initializes `l2`.
        crate::try_status!(unsafe {
            sift_rs_f2a_scope_sub_state_init(l2, shape, has_time, dual_excl, null_filt, err)
        });
        // SAFETY: `l2` is valid.
        let l2r = unsafe { &mut *l2 };
        // SAFETY: merges `ka` and frees it.
        let st = unsafe { scube_merge_inner(&mut l2r.all, ka, ptr::null(), err) };
        // SAFETY: frees `ka`.
        unsafe { crate::f2a_cube_ffi::kept::free_pg_table(ka, sift_scube_free) };
        crate::try_status!(st);
        if !km.is_null() {
            // SAFETY: merges `km` and frees it.
            let st = unsafe {
                sift_rs_f2a_smonth_merge(&mut l2r.months, l2r.shape, km, ptr::null(), err)
            };
            // SAFETY: frees `km`.
            unsafe { crate::f2a_cube_ffi::kept::free_pg_table(km, sift_smonth_free) };
            crate::try_status!(st);
        }
        if !kd.is_null() {
            // SAFETY: merges `kd` and frees it.
            let st =
                unsafe { sift_rs_f2a_sday_merge(&mut l2r.days, l2r.shape, kd, ptr::null(), err) };
            // SAFETY: frees `kd`.
            unsafe { crate::f2a_cube_ffi::kept::free_pg_table(kd, sift_sday_free) };
            crate::try_status!(st);
        }
        l2r.excl = ke;
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }

    // SAFETY: initializes `l2`.
    let st = unsafe {
        sift_rs_f2a_scope_sub_state_init(l2, all.shape, has_time, dual_excl, null_filt, err)
    };
    if !st.is_ok() {
        let mut all_drop = all;
        // SAFETY: frees `all`.
        unsafe { sift_scube_free(&mut all_drop) };
        return st;
    }
    // SAFETY: replaces `l2->all` with `all`.
    let l2r = unsafe {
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
        // SAFETY: reads month directory offset.
        let mdoff = unsafe { sift_f2a_l2_month_dir_off(r) };
        // SAFETY: reads month directory cells.
        crate::try_status!(unsafe {
            sift_f2a_bytes_read(
                ptr::from_ref(&oldr.l2).cast::<c_void>(),
                mdoff,
                (nm * size_of::<SiftScopeMonthCellC>()) as u64,
                cells.as_mut_ptr().cast::<c_void>(),
                err,
            )
        });
        for cell in &cells {
            let off = cbase + u64::from(cell.cube_off);
            let len = u64::from(cell.cube_len);
            if off > oldr.l2.len || len > oldr.l2.len - off {
                return SiftStatus::Ok;
            }
            // SAFETY: reads month cube.
            let mut mc = match unsafe {
                crate::f2a_cube_ffi::cube::ops::read_cube_opt(
                    old.cast::<c_void>(),
                    ptr::from_ref(&oldr.l2).cast::<c_void>(),
                    off,
                    cell.cube_len,
                    need_all_mask(),
                    err,
                )
            } {
                Ok(Some(v)) => v,
                Ok(None) => return SiftStatus::Ok,
                Err(st) => return st,
            };
            // SAFETY: merges month cube into `l2r.months`.
            let st = unsafe {
                sift_rs_f2a_smonth_merge_cube(
                    &mut l2r.months,
                    l2r.shape,
                    cell.month_id,
                    &mc,
                    ptr::null(),
                    err,
                )
            };
            // SAFETY: frees `mc`.
            unsafe { sift_scube_free(&mut mc) };
            crate::try_status!(st);
        }
    }
    if l2r.has_time && oldr.dayblocks.len > 0 {
        // SAFETY: unpacks dayblocks for key `ord`.
        crate::try_status!(unsafe { sift_f2a_dayblocks_unpack_key(old, ord, &mut l2r.days, err) });
    }
    if l2r.dual_excl && oldr.excl.len > 0 {
        // SAFETY: merges excluded cubes for key `ord`.
        crate::try_status!(unsafe {
            sift_f2a_scope_excl_merge_key(old.cast::<c_void>(), ord, l2r.shape, &mut l2r.excl, err)
        });
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}
