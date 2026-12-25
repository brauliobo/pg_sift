use super::*;

#[inline]
fn float_cancelled(gross: f64, net: f64) -> bool {
    net.is_nan() || net.is_infinite() || net.abs() < gross.abs() / 64.0
}

pub(crate) unsafe fn scube_group_sub_inner(
    a: &SiftScopeCubeAccC,
    drec: *mut c_char,
    srec: *const c_char,
    nk: u32,
    ext_loss: &mut SiftMeasMaskC,
    flt_loss: &mut SiftMeasMaskC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: record pointers follow `sift_rec_*` layout.
    let ((dm, de, db), (sm, se, sb)) = unsafe {
        (
            ops::rec_agg_ptrs(&a.shape, drec, nk),
            ops::rec_agg_ptrs(&a.shape, srec.cast_mut(), nk),
        )
    };
    // SAFETY: subtracts row counts.
    let rem_cnt = unsafe {
        let dc = rec_cnt_mut(drec, nk);
        *dc = (*dc).wrapping_sub(*rec_cnt_mut(srec.cast_mut(), nk));
        *dc
    };
    for m in 0..u32::from(a.shape.nmeas) {
        let mi = m as usize;
        // SAFETY: `mi < nmeas`.
        let (dg, sg) = unsafe { (&mut *dm.add(mi), &*sm.add(mi)) };
        dg.nn = dg.nn.wrapping_sub(sg.nn);
        if !de.is_null() {
            // SAFETY: `de[mi]` and `se[mi]` are valid.
            let (dex, sex) = unsafe { (&mut *de.add(mi), &*se.add(mi)) };
            if ext_sub2(
                &a.shape,
                m,
                sg.nn > 0,
                dg.nn,
                &mut dex.min,
                &mut dex.max,
                &mut dex.min_cnt,
                &mut dex.max_cnt,
                &mut dex.min2_pack,
                &mut dex.max2_pack,
                sex.min,
                sex.max,
                sex.min_cnt,
                sex.max_cnt,
                sex.min2_pack,
                sex.max2_pack,
            ) {
                mm_set(ext_loss, m);
            }
        }
        if mm_test(a.shape.float_meas, m) {
            // SAFETY: float measure uses `sum_f`.
            unsafe {
                let gross = dg.val.sum_f;
                dg.val.sum_f -= sg.val.sum_f;
                if dg.nn == 0 {
                    dg.val.sum_f = 0.0;
                } else if sg.nn > 0 && rem_cnt > 0 && float_cancelled(gross, dg.val.sum_f) {
                    mm_set(flt_loss, m);
                }
            }
        } else {
            // SAFETY: integer measure uses `sum`.
            unsafe {
                let s = i128_from_a8(dg.val.sum).wrapping_sub(i128_from_a8(sg.val.sum));
                dg.val.sum = i128_to_a8(s);
            }
        }
        if !db.is_null() && mm_test(a.shape.bin_meas, m) {
            let bi = shape_bin_ord(&a.shape, m) as usize;
            // SAFETY: `bi < shape_nbins`.
            let (dbin, sbin) = unsafe { (&mut *db.add(bi), &*sb.add(bi)) };
            for b in 0..5 {
                if dbin.bin_n[b] < sbin.bin_n[b] {
                    return set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "scope dim bin subtract underflow",
                    );
                }
                dbin.bin_n[b] -= sbin.bin_n[b];
            }
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scube_sub_tracked`.
///
/// # Safety
/// `dst`, `src`, `loss`, and `mask_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scube_sub_tracked(
    dst: *mut SiftScopeCubeAccC,
    src_in: *const SiftScopeCubeAccC,
    need: SiftScopeNeedMaskC,
    loss: *mut SiftScopeSubLossC,
    mask_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tmp = NONE_CUBE.0;
    let mut copied = false;
    let meas_mask = mm_or(need.meas_mask, need.map_mask);
    // SAFETY: `dst` is valid.
    let (init_ndims, init_nrollups) = unsafe {
        (
            u32::from((*dst).shape.ndims),
            u32::from((*dst).shape.nrollups),
        )
    };
    let groups = need_group_mask(need, init_ndims, init_nrollups);
    // SAFETY: aligns shapes of `dst` and `src_in`.
    let src = match unsafe { scube_align(dst, src_in, &mut tmp, &mut copied, err) } {
        Ok(p) => p,
        Err(st) => {
            if copied {
                // SAFETY: frees temporary copy.
                unsafe { sift_scube_free(&mut tmp) };
            }
            return st;
        }
    };
    // SAFETY: `dst`, `src`, and `loss` are valid.
    let (dr, sr, lr) = unsafe { (&mut *dst, &*src, &mut *loss) };
    let s = dr.shape;
    if dr.row_count < sr.row_count {
        if copied {
            // SAFETY: frees temporary copy.
            unsafe { sift_scube_free(&mut tmp) };
        }
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope cube subtract: more rows out than in",
        );
    }
    if !shape_equal_ref(&s, &sr.shape) {
        if copied {
            // SAFETY: frees temporary copy.
            unsafe { sift_scube_free(&mut tmp) };
        }
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope cube subtract: shapes differ",
        );
    }
    let mut mask = 0u32;
    let rem_rows = dr.row_count - sr.row_count;
    for m in 0..u32::from(s.nmeas) {
        if !mm_test(meas_mask, m) {
            continue;
        }
        // SAFETY: both `dst` and `src` have full leaf arrays in subtract path.
        let l = unsafe { &mut *dr.leaf.add(m as usize) };
        // SAFETY: `m < nmeas`.
        let o = unsafe { &*sr.leaf.add(m as usize) };
        if (o.zflags & SIFT_SLA_SKIP) != 0 {
            l.zflags |= SIFT_SLA_SKIP;
            continue;
        }
        let gross = l.sum_f;
        let has = sr.row_count > o.nnull;
        l.nnull = l.nnull.wrapping_sub(o.nnull);
        l.sum = i128_to_a8(i128_from_a8(l.sum).wrapping_sub(i128_from_a8(o.sum)));
        l.sum_f -= o.sum_f;
        l.sumsq = i128_to_a8(i128_from_a8(l.sumsq).wrapping_sub(i128_from_a8(o.sumsq)));
        l.zflags |= o.zflags & SIFT_SLA_SUMSQ_OVF;
        if ext_sub2(
            &s,
            m,
            has,
            rem_rows.wrapping_sub(l.nnull),
            &mut l.min,
            &mut l.max,
            &mut l.min_cnt,
            &mut l.max_cnt,
            &mut l.min2_pack,
            &mut l.max2_pack,
            o.min,
            o.max,
            o.min_cnt,
            o.max_cnt,
            o.min2_pack,
            o.max2_pack,
        ) {
            mm_set(&mut lr.leaves, m);
            mask |= SIFT_SUB_BOUNDS;
        }
        if rem_rows == l.nnull {
            l.sum_f = 0.0;
        } else if has && mm_test(s.float_meas, m) && float_cancelled(gross, l.sum_f) {
            mm_set(&mut lr.float_leaves, m);
            mask |= SIFT_SUB_FLOAT;
        }
        leaf_bin_sub(l, o);
    }
    dr.row_count = rem_rows;
    if time_sub(
        &mut dr.has_time,
        &mut dr.time_min,
        &mut dr.time_max,
        &mut dr.time_nn,
        &mut dr.time_min_cnt,
        &mut dr.time_max_cnt,
        sr.has_time,
        sr.time_min,
        sr.time_max,
        sr.time_nn,
        sr.time_min_cnt,
        sr.time_max_cnt,
        dr.row_count,
    ) {
        lr.time_lost = true;
        mask |= SIFT_SUB_BOUNDS;
    }
    let ndall = ndim_all(dr);
    for i in 0..ndall {
        let dd = dim_at_ptr(dst, i);
        let sd = dim_at_ptr(src.cast_mut(), i);
        // SAFETY: `dd` and `sd` are valid.
        let (dd_ovf, sd_ovf) = unsafe { ((*dd).overflow, (*sd).overflow) };
        if (groups & (1u16 << i)) == 0 || dd_ovf {
            continue;
        }
        if sd_ovf {
            // SAFETY: marks `dd` overflow.
            unsafe { sift_sdim_overflow(dd) };
        } else {
            let mut ext_loss = SiftMeasMaskC::default();
            let mut flt_loss = SiftMeasMaskC::default();
            // SAFETY: subtracts `sd` from `dd`.
            let st = unsafe { sdim_sub_checked(dr, dd, sd, &mut ext_loss, &mut flt_loss, err) };
            if !st.is_ok() {
                if copied {
                    // SAFETY: frees temporary copy.
                    unsafe { sift_scube_free(&mut tmp) };
                }
                return st;
            }
            lr.groups = mm_or(lr.groups, ext_loss);
            lr.float_groups = mm_or(lr.float_groups, flt_loss);
            if mm_any(ext_loss) {
                mask |= SIFT_SUB_BOUNDS;
            }
            if mm_any(flt_loss) {
                mask |= SIFT_SUB_FLOAT;
            }
        }
    }
    for d in 0..u32::from(s.ndsets) {
        let ds = sr.dset[d as usize];
        if !ds.is_null() {
            // SAFETY: `ds` is valid.
            let (dn, dovf) = unsafe { ((*ds).n, (*ds).overflow) };
            if dn > 0 || dovf {
                lr.dsets |= 1u32 << d;
                mask |= SIFT_SUB_DSETS;
            }
        }
    }
    if copied {
        // SAFETY: frees temporary copy.
        unsafe { sift_scube_free(&mut tmp) };
    }
    // SAFETY: `mask_out` is valid.
    unsafe { *mask_out = mask };
    SiftStatus::Ok
}

/// # Safety
/// `a` must be valid and `dim < a.shape.ndims`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_group(
    a: *const SiftScopeCubeAccC,
    dim: u32,
    key: i64,
) -> *const c_void {
    // SAFETY: `a` is valid.
    let sh = unsafe { ptr::addr_of!((*a).shape) };
    let d_ptr = dim_at_ptr(a.cast_mut(), dim);
    // SAFETY: sorts dim if unsorted and binary searches for `key`.
    unsafe {
        sift_sdim_sort(sh, d_ptr);
        let mut found = false;
        let at = sift_sdim_search(sh, d_ptr, &key, &mut found);
        if found {
            dim_rec(&*sh, &*d_ptr, at).cast::<c_void>()
        } else {
            ptr::null()
        }
    }
}

/// # Safety
/// `a` must be valid and `r < a.shape.nrollups`.
pub unsafe extern "C" fn sift_scube_rollup_cells(a: *const SiftScopeCubeAccC, r: u32) -> u32 {
    // SAFETY: `a` is valid.
    unsafe { (*a).rollup[r as usize].ngroups }
}

/// # Safety
/// `a` and `tuple` must be valid.
pub unsafe extern "C" fn sift_scube_rollup_rows(
    a: *const SiftScopeCubeAccC,
    r: u32,
    tuple: *const i64,
) -> u64 {
    // SAFETY: `a` is valid.
    let ar = unsafe { &*a };
    let sh = &ar.shape as *const SiftScopeShapeC;
    // SAFETY: `a` is valid and `r < a.shape.nrollups`.
    let rp = unsafe { ptr::addr_of!((*a).rollup[r as usize]).cast_mut() };
    // SAFETY: sorts rollup and binary searches for `tuple`.
    unsafe {
        sift_sdim_sort(sh, rp);
        let mut found = false;
        let at = sift_sdim_search(sh, rp, tuple, &mut found);
        if found {
            let rec = dim_rec(&ar.shape, &*rp, at);
            *rec_cnt_mut(rec, u32::from((*rp).nk))
        } else {
            0
        }
    }
}

/// # Safety
/// `t` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_smonth_init(t: *mut SiftScopeMonthTableC) {
    if !t.is_null() {
        // SAFETY: zeroes `*t`.
        unsafe { ptr::write_bytes(t, 0, 1) };
    }
}

/// # Safety
/// `t` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_smonth_clear(t: *mut SiftScopeMonthTableC) {
    // SAFETY: `t` is valid.
    let tr = unsafe { &mut *t };
    for i in 0..tr.n {
        // SAFETY: frees cube `i`.
        unsafe { sift_scube_free(ptr::addr_of_mut!((*tr.e.add(i as usize)).cube)) };
    }
    tr.n = 0;
    tr.last = 0;
    tr.unsorted = false;
    tr.bytes = (tr.cap as usize) * size_of::<SiftScopeMonthEntryC>();
}

/// # Safety
/// `t` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_smonth_free(t: *mut SiftScopeMonthTableC) {
    // SAFETY: clears and frees backing arrays.
    unsafe {
        sift_smonth_clear(t);
        pfree((*t).e.cast::<c_void>());
        pfree((*t).ht.cast::<c_void>());
        ptr::write_bytes(t, 0, 1);
    }
}

/// # Safety
/// `ct` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_smonth_sort(ct: *const SiftScopeMonthTableC) {
    // SAFETY: mirrors C cast-away-const lazy sort on `SiftScopeMonthTable`.
    let t = unsafe { &mut *ct.cast_mut() };
    // SAFETY: `t.e` holds `t.n` initialized month entries.
    unsafe {
        crate::f2a_cube_ffi::sort_lazy_table(t.e, t.n, &mut t.unsorted, &mut t.last, |e| {
            e.month_id
        });
    }
}

pub(crate) unsafe fn smonth_get_inner(
    t: *mut SiftScopeMonthTableC,
    month_id: i32,
    shape: SiftScopeShapeC,
    out: *mut *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `t` is valid.
    let tr = unsafe { &mut *t };
    if tr.last < tr.n {
        // SAFETY: `tr.last < tr.n`.
        let last_ent = unsafe { &mut *tr.e.add(tr.last as usize) };
        if last_ent.month_id == month_id {
            // SAFETY: `out` is valid.
            unsafe { *out = &mut last_ent.cube };
            return SiftStatus::Ok;
        }
    }
    let esz = size_of::<SiftScopeMonthEntryC>();
    // SAFETY: looks up `month_id` in sorted or hashed index.
    let (found, mut at) =
        unsafe { crate::f2a_cube_ffi::topk::IdixTable::from_months(tr).lookup(month_id) };
    if found {
        tr.last = at;
        // SAFETY: `at < tr.n`.
        unsafe { *out = ptr::addr_of_mut!((*tr.e.add(at as usize)).cube) };
        return SiftStatus::Ok;
    }
    if tr.n == tr.cap {
        let old = (tr.cap as usize) * esz;
        tr.cap = if tr.cap == 0 { 1 } else { tr.cap * 2 };
        let new_bytes = (tr.cap as usize) * esz;
        // SAFETY: grows `tr.e`.
        tr.e = unsafe { repalloc_or_alloc(tr.e.cast::<c_void>(), new_bytes) }
            .cast::<SiftScopeMonthEntryC>();
        tr.bytes += new_bytes - old;
    }
    // SAFETY: prepares insertion slot `at`.
    crate::try_status!(unsafe {
        crate::f2a_cube_ffi::topk::IdixTable::from_months(tr).prepare_insert(
            &mut at,
            SMONTH_SORTED_MAX,
            err,
        )
    });
    tr.n += 1;
    // SAFETY: `at < tr.n <= tr.cap`.
    let ent = unsafe { &mut *tr.e.add(at as usize) };
    ent.month_id = month_id;
    // SAFETY: initializes new month cube.
    crate::try_status!(unsafe { scube_init_inner(&mut ent.cube, shape, err) });
    // SAFETY: accounts cube bytes.
    tr.bytes += unsafe { sift_scube_bytes(&ent.cube) } - size_of::<SiftScopeCubeAccC>();
    let new_n = tr.n;
    // SAFETY: updates hash index after insert.
    crate::try_status!(unsafe {
        crate::f2a_cube_ffi::topk::IdixTable::from_months(tr).after_insert(new_n, at, err)
    });
    tr.last = at;
    // SAFETY: `out` is valid.
    unsafe { *out = &mut ent.cube };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_smonth_get`.
///
/// # Safety
/// `t` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_smonth_get(
    t: *mut SiftScopeMonthTableC,
    month_id: i32,
    shape: SiftScopeShapeC,
    out: *mut *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `smonth_get_inner`.
    unsafe { smonth_get_inner(t, month_id, shape, out, err) }
}

/// # Safety
/// `t` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_smonth_find(
    t: *const SiftScopeMonthTableC,
    month_id: i32,
) -> *const SiftScopeCubeAccC {
    // SAFETY: sorts if needed and binary searches for `month_id`.
    unsafe {
        sift_smonth_sort(t);
        let mut found = false;
        let at = sift_idix_search(
            (*t).e.cast::<c_void>(),
            size_of::<SiftScopeMonthEntryC>(),
            (*t).n,
            month_id,
            &mut found,
        );
        if found {
            ptr::addr_of!((*(*t).e.add(at as usize)).cube)
        } else {
            ptr::null()
        }
    }
}

/// FFI entrypoint for `sift_smonth_add_rows`.
///
/// # Safety
/// `t` and `r` must be valid; `sel`, `map`, and `bin_cut` may be null.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_smonth_add_rows(
    t: *mut SiftScopeMonthTableC,
    shape: SiftScopeShapeC,
    r: *const SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `t` is valid.
    let tr = unsafe { &mut *t };
    // SAFETY: iterates non-null timed rows in `sel`.
    unsafe {
        crate::f2a_cube_ffi::for_each_timed_row(r, sel, nsel, |row, ts| {
            let mut c: *mut SiftScopeCubeAccC = ptr::null_mut();
            // SAFETY: gets or creates month cube.
            crate::try_status!(smonth_get_inner(t, scope_month_of(ts), shape, &mut c, err));
            // SAFETY: measures bytes before and after adding row.
            let before = sift_scube_bytes(c);
            // SAFETY: folds row into month cube.
            crate::try_status!(scube_add_row_inner(c, r, row, map, bin_cut, err));
            // SAFETY: updates tracked byte count.
            let after = sift_scube_bytes(c);
            tr.bytes = tr.bytes.wrapping_add(after.wrapping_sub(before));
            SiftStatus::Ok
        })
    }
}

/// FFI entrypoint for `sift_smonth_merge_cube`.
///
/// # Safety
/// `t` and `src` must be valid; `map` may be null.
pub unsafe extern "C" fn sift_rs_f2a_smonth_merge_cube(
    t: *mut SiftScopeMonthTableC,
    shape: SiftScopeShapeC,
    month_id: i32,
    src: *const SiftScopeCubeAccC,
    map: *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c: *mut SiftScopeCubeAccC = ptr::null_mut();
    // SAFETY: gets or creates month cube.
    crate::try_status!(unsafe { smonth_get_inner(t, month_id, shape, &mut c, err) });
    // SAFETY: measures bytes before merge.
    let before = unsafe { sift_scube_bytes(c) };
    // SAFETY: merges `src` into month cube.
    crate::try_status!(unsafe { scube_merge_inner(c, src, map, err) });
    // SAFETY: updates tracked byte count.
    let after = unsafe { sift_scube_bytes(c) };
    // SAFETY: `t` is valid.
    unsafe {
        (*t).bytes = (*t).bytes.wrapping_add(after.wrapping_sub(before));
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_smonth_merge`.
///
/// # Safety
/// `dst` and `src` must be valid; `map` may be null.
pub unsafe extern "C" fn sift_rs_f2a_smonth_merge(
    dst: *mut SiftScopeMonthTableC,
    shape: SiftScopeShapeC,
    src: *const SiftScopeMonthTableC,
    map: *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `src` is valid.
    let sr = unsafe { &*src };
    for i in 0..sr.n {
        // SAFETY: `i < sr.n`.
        let ent = unsafe { &*sr.e.add(i as usize) };
        // SAFETY: merges month entry `i`.
        crate::try_status!(unsafe {
            sift_rs_f2a_smonth_merge_cube(dst, shape, ent.month_id, &ent.cube, map, err)
        });
    }
    SiftStatus::Ok
}

/// # Safety
/// `t` must be valid.
pub unsafe extern "C" fn sift_smonth_bytes(t: *const SiftScopeMonthTableC) -> usize {
    // SAFETY: `t` is valid.
    let tr = unsafe { &*t };
    tr.bytes + (tr.ht_cap as usize) * size_of::<u32>()
}
