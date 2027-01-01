use super::*;
#[inline]
pub(crate) fn float_cancelled(gross: f64, net: f64) -> bool {
    net.is_nan() || net.is_infinite() || net.abs() < gross.abs() / 64.0
}
fn damaged_summary() -> sift_host::SiftError {
    crate::err_of(SiftStatus::ErrInvariant, "scope cube subtract: damaged summary")
}
pub(crate) unsafe fn scube_group_sub_inner(
    a: &SiftScopeCubeAccC,
    drec: *mut c_char,
    srec: *const c_char,
    nk: u32,
    meas_mask: SiftMeasMaskC,
    ext_loss: &mut SiftMeasMaskC,
    flt_loss: &mut SiftMeasMaskC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ((dm, de, db), (sm, se, sb)) =
            (ops::rec_agg_ptrs(&a.shape, drec, nk), ops::rec_agg_ptrs(&a.shape, srec.cast_mut(), nk));
        let rem_cnt = {
            let dc = rec_cnt_mut(drec, nk);
            *dc = (*dc).checked_sub(*rec_cnt_mut(srec.cast_mut(), nk)).ok_or_else(damaged_summary)?;
            *dc
        };
        let nmeas = usize::from(a.shape.nmeas);
        let nbins = crate::cube::extrema::shape_nbins(&a.shape) as usize;
        let dm = sift_pg_base::guard::opt_slice_mut(dm, nmeas);
        let sm = sift_pg_base::guard::opt_slice(sm, nmeas);
        let de = sift_pg_base::guard::opt_slice_mut(de, nmeas);
        let se = sift_pg_base::guard::opt_slice(se, nmeas);
        let db = sift_pg_base::guard::opt_slice_mut(db, nbins);
        let sb = sift_pg_base::guard::opt_slice(sb, nbins);
        for m in 0..u32::from(a.shape.nmeas) {
            if !mm_test(meas_mask, m) {
                continue;
            }
            let mi = m as usize;
            let (dg, sg) = (&mut dm[mi], &sm[mi]);
            dg.nn = dg.nn.checked_sub(sg.nn).ok_or_else(damaged_summary)?;
            if !de.is_empty() {
                let (dex, sex) = (&mut de[mi], &se[mi]);
                if crate::cube::extrema::dset::ext_sub2_rec(&a.shape, m, sg.nn > 0, dg.nn, dex, sex) {
                    mm_set(ext_loss, m);
                }
            }
            if mm_test(a.shape.float_meas, m) {
                let gross = dg.val.sum_f;
                dg.val.sum_f -= sg.val.sum_f;
                if dg.nn == 0 {
                    dg.val.sum_f = 0.0;
                } else if sg.nn > 0 && rem_cnt > 0 && float_cancelled(gross, dg.val.sum_f) {
                    mm_set(flt_loss, m);
                }
            } else {
                let s = i128_from_a8(dg.val.sum).wrapping_sub(i128_from_a8(sg.val.sum));
                dg.val.sum = i128_to_a8(s);
            }
            if !db.is_empty() && mm_test(a.shape.bin_meas, m) {
                let bi = shape_bin_ord(&a.shape, m) as usize;
                let (dbin, sbin) = (&mut db[bi], &sb[bi]);
                for b in 0..5 {
                    if dbin.bin_n[b] < sbin.bin_n[b] {
                        return Err(damaged_summary());
                    }
                    dbin.bin_n[b] -= sbin.bin_n[b];
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_scube_sub_tracked(
    dst: *mut SiftScopeCubeAccC,
    src_in: *const SiftScopeCubeAccC,
    need: SiftScopeNeedMaskC,
    loss: *mut SiftScopeSubLossC,
    mask_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut tmp, mut copied) = (NONE_CUBE.0, false);
        let meas_mask = mm_or(need.meas_mask, need.map_mask);
        let (init_ndims, init_nrollups) = (u32::from((&*dst).shape.ndims), u32::from((&*dst).shape.nrollups));
        let groups = need_group_mask(need, init_ndims, init_nrollups);
        let src = match scube_align(dst, src_in, &mut tmp, &mut copied) {
            Ok(p) => p,
            Err(st) => {
                if copied {
                    sift_scube_free(&mut tmp);
                }
                return Err(st);
            }
        };
        let (dr, sr, lr) = (&mut *dst, &*src, &mut *loss);
        let s = dr.shape;
        if dr.row_count < sr.row_count {
            if copied {
                sift_scube_free(&mut tmp);
            }
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope cube subtract: more rows out than in"));
        }
        if !shape_equal_ref(&s, &sr.shape) {
            if copied {
                sift_scube_free(&mut tmp);
            }
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope cube subtract: shapes differ"));
        }
        let (mut mask, rem_rows) = (0u32, dr.row_count - sr.row_count);
        let leaf_s = sift_pg_base::guard::opt_slice_mut(dr.leaf, (u32::from(s.nmeas)) as usize);
        let leaf_sl = sift_pg_base::guard::opt_slice(sr.leaf, (u32::from(s.nmeas)) as usize);
        for m in 0..u32::from(s.nmeas) {
            if !mm_test(meas_mask, m) {
                continue;
            }
            let (l, o) = (&mut leaf_s[m as usize], &leaf_sl[m as usize]);
            if (o.zflags & SIFT_SLA_SKIP) != 0 {
                l.zflags |= SIFT_SLA_SKIP;
                continue;
            }
            let gross = l.sum_f;
            let has = sr.row_count > o.nnull;
            l.nnull = match l.nnull.checked_sub(o.nnull) {
                Some(v) => v,
                None => {
                    if copied {
                        sift_scube_free(&mut tmp);
                    }
                    return Err(damaged_summary());
                }
            };
            l.sum = i128_to_a8(i128_from_a8(l.sum).wrapping_sub(i128_from_a8(o.sum)));
            l.sum_f -= o.sum_f;
            l.sumsq = i128_to_a8(i128_from_a8(l.sumsq).wrapping_sub(i128_from_a8(o.sumsq)));
            l.zflags |= o.zflags & SIFT_SLA_SUMSQ_OVF;
            if crate::cube::extrema::dset::ext_sub2_leaf(&s, m, has, rem_rows.wrapping_sub(l.nnull), l, o) {
                mm_set(&mut lr.leaves, m);
                mask |= SIFT_SUB_BOUNDS;
            }
            if rem_rows == l.nnull {
                l.sum_f = 0.0;
            } else if has && mm_test(s.float_meas, m) && float_cancelled(gross, l.sum_f) {
                mm_set(&mut lr.float_leaves, m);
                mask |= SIFT_SUB_FLOAT;
            }
            if (l.zflags & crate::cube::abi::SIFT_SLA_BINS) != 0 && (o.zflags & crate::cube::abi::SIFT_SLA_BINS) != 0 {
                for b in 0..5 {
                    l.bin_n[b] = match l.bin_n[b].checked_sub(o.bin_n[b]) {
                        Some(v) => v,
                        None => {
                            if copied {
                                sift_scube_free(&mut tmp);
                            }
                            return Err(damaged_summary());
                        }
                    };
                }
            } else {
                leaf_bin_sub(l, o);
            }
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
            let (dd_ovf, sd_ovf) = ((&*dd).overflow, (&*sd).overflow);
            if (groups & (1u16 << i)) == 0 || dd_ovf {
                continue;
            }
            if sd_ovf {
                sift_sdim_overflow(dd);
            } else {
                let mut ext_loss = SiftMeasMaskC::default();
                let mut flt_loss = SiftMeasMaskC::default();
                let st = sdim_sub_checked(dr, dd, sd, meas_mask, &mut ext_loss, &mut flt_loss);
                if !st.is_ok() {
                    if copied {
                        sift_scube_free(&mut tmp);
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
            if need.dset_mask & (1u8 << d) == 0 {
                continue;
            }
            let ds = sr.dset[d as usize];
            if !ds.is_null() {
                let ds = &*ds;
                let (dn, dovf) = (ds.n, ds.overflow);
                if dn > 0 || dovf {
                    lr.dsets |= 1u32 << d;
                    mask |= SIFT_SUB_DSETS;
                }
            }
        }
        if copied {
            sift_scube_free(&mut tmp);
        }
        *mask_out = mask;
        Ok(())
    }
}
pub unsafe fn sift_scube_group(a: *const SiftScopeCubeAccC, dim: u32, key: i64) -> *const c_char {
    unsafe {
        let sh = ptr::addr_of!((&*a).shape);
        let d_ptr = dim_at_ptr(a.cast_mut(), dim);
        sift_sdim_sort(&*sh, d_ptr);
        if let Ok(at) = sift_sdim_search(&*sh, &*d_ptr, &[key]) { dim_rec(&*sh, &*d_ptr, at) } else { ptr::null() }
    }
}
pub unsafe fn sift_smonth_init(t: *mut SiftScopeMonthTableC) {
    if !t.is_null() {
        unsafe { *t = sift_pg_base::zero::FromZeros::new_zeroed() };
    }
}
pub(crate) unsafe fn sift_smonth_clear(t: *mut SiftScopeMonthTableC) {
    unsafe {
        let tr = &mut *t;
        let e_s = sift_pg_base::guard::opt_slice_mut(tr.e, tr.n as usize);
        for e in e_s {
            sift_scube_free(ptr::addr_of_mut!(e.cube));
        }
        tr.n = 0;
        tr.last = 0;
        tr.unsorted = false;
        tr.bytes = (tr.cap as usize) * size_of::<SiftScopeMonthEntryC>();
    }
}
pub unsafe extern "C" fn sift_smonth_free(t: *mut SiftScopeMonthTableC) {
    unsafe {
        sift_smonth_clear(t);
        pfree((&*t).e);
        pfree((&*t).ht);
        *t = sift_pg_base::zero::FromZeros::new_zeroed();
    }
}
pub unsafe fn sift_smonth_sort(ct: *const SiftScopeMonthTableC) {
    unsafe {
        let t = &mut *ct.cast_mut();
        crate::f2::cube::sort_lazy_table(t.e, t.n, &mut t.unsorted, &mut t.last, |e| e.month_id);
    }
}
pub unsafe fn sift_rs_f2a_smonth_get(
    t: *mut SiftScopeMonthTableC,
    month_id: i32,
    shape: SiftScopeShapeC,
    out: *mut *mut SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let tr = &mut *t;
        if tr.last < tr.n {
            let last_ent = &mut sift_pg_base::guard::opt_slice_mut(tr.e, (tr.n) as usize)[tr.last as usize];
            if last_ent.month_id == month_id {
                *out = &mut last_ent.cube;
                return Ok(());
            }
        }
        let esz = size_of::<SiftScopeMonthEntryC>();
        let (found, mut at) = crate::f2::cube::topk::IdixTable::from_months(tr).lookup(month_id);
        if found {
            tr.last = at;
            *out = &mut sift_pg_base::guard::opt_slice_mut(tr.e, tr.n as usize)[at as usize].cube;
            return Ok(());
        }
        if tr.n == tr.cap {
            let old = (tr.cap as usize) * esz;
            tr.cap = if tr.cap == 0 { 1 } else { tr.cap * 2 };
            let new_bytes = (tr.cap as usize) * esz;
            tr.e = repalloc_or_alloc(tr.e.cast(), new_bytes).cast::<SiftScopeMonthEntryC>();
            tr.bytes += new_bytes - old;
        }
        crate::f2::cube::topk::IdixTable::from_months(tr).prepare_insert(&mut at, SMONTH_SORTED_MAX)?;
        tr.n += 1;
        sift_pg_base::zero::zero_slice(tr.e.add(at as usize), 1);
        let ent = &mut sift_pg_base::guard::opt_slice_mut(tr.e, tr.n as usize)[at as usize];
        ent.month_id = month_id;
        scube_init_inner(&mut ent.cube, shape)?;
        tr.bytes += sift_scube_bytes(&ent.cube) - size_of::<SiftScopeCubeAccC>();
        let new_n = tr.n;
        crate::f2::cube::topk::IdixTable::from_months(tr).after_insert(new_n, at)?;
        tr.last = at;
        *out = &mut ent.cube;
        Ok(())
    }
}
pub(crate) use self::sift_rs_f2a_smonth_get as smonth_get_inner;
pub unsafe fn sift_smonth_find(t: *const SiftScopeMonthTableC, month_id: i32) -> *const SiftScopeCubeAccC {
    unsafe {
        let t_ref = &*t;
        sift_smonth_sort(t);
        let mut found = false;
        let at = sift_idix_search(t_ref.e.cast(), size_of::<SiftScopeMonthEntryC>(), t_ref.n, month_id, &mut found);
        if found {
            ptr::addr_of!(sift_pg_base::guard::opt_slice(t_ref.e, t_ref.n as usize)[at as usize].cube)
        } else {
            ptr::null()
        }
    }
}

pub unsafe fn sift_rs_f2a_smonth_add_rows(
    t: *mut SiftScopeMonthTableC,
    shape: SiftScopeShapeC,
    r: *const SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    bin_cut: *const [f64; 2],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let tr = &mut *t;
        let mut cur_mid: Option<i32> = None;
        let mut cur_c: *mut SiftScopeCubeAccC = ptr::null_mut();
        let mut cur_flat = false;
        let mut cur_before: usize = 0;
        let mut cur_nl = SiftMeasMaskC::default();
        let flush = |tr: &mut SiftScopeMonthTableC,
                     cur_c: *mut SiftScopeCubeAccC,
                     cur_flat: bool,
                     cur_before: usize,
                     cur_nl: SiftMeasMaskC| {
            if !cur_c.is_null() {
                if cur_flat {
                    let nl_after = (&*cur_c).null_leaves;
                    if !mm_eq(cur_nl, nl_after) {
                        let materialized = mm_popcount(cur_nl).saturating_sub(mm_popcount(nl_after));
                        tr.bytes = tr.bytes.wrapping_add((materialized as usize) * size_of::<SiftScopeLeafAggC>());
                    }
                } else {
                    let after = sift_scube_bytes(cur_c);
                    tr.bytes = tr.bytes.wrapping_add(after.wrapping_sub(cur_before));
                }
            }
        };
        let st = crate::f2::cube::for_each_timed_row(&*r, sel, nsel, |row, ts| {
            let mid = scope_month_of(ts);
            if cur_mid != Some(mid) {
                flush(tr, cur_c, cur_flat, cur_before, cur_nl);
                cur_c = ptr::null_mut();
                cur_mid = None;
                let mut c = ptr::null_mut();
                smonth_get_inner(t, mid, shape, &mut c)?;
                cur_mid = Some(mid);
                cur_c = c;
                let cs = (&*c).shape;
                cur_flat = cs.ndims == 0 && cs.nrollups == 0 && cs.ndsets == 0;
                if cur_flat {
                    cur_nl = (&*c).null_leaves;
                } else {
                    cur_before = sift_scube_bytes(c);
                }
            }
            scube_add_row_inner(cur_c, r, row, bin_cut)?;
            Ok(())
        });
        flush(tr, cur_c, cur_flat, cur_before, cur_nl);
        st
    }
}
pub unsafe fn sift_rs_f2a_smonth_merge_cube(
    t: *mut SiftScopeMonthTableC,
    shape: SiftScopeShapeC,
    month_id: i32,
    src: *const SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut c = ptr::null_mut();
        smonth_get_inner(t, month_id, shape, &mut c)?;
        let before = sift_scube_bytes(c);
        scube_merge_inner(c, src)?;
        let after = sift_scube_bytes(c);
        let t = &mut *t;
        t.bytes = t.bytes.wrapping_add(after.wrapping_sub(before));
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_smonth_merge(
    dst: *mut SiftScopeMonthTableC,
    shape: SiftScopeShapeC,
    src: *const SiftScopeMonthTableC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sr = &*src;
        let e_s = sift_pg_base::guard::opt_slice(sr.e, (sr.n) as usize);
        for i in 0..sr.n {
            let ent = &e_s[i as usize];
            sift_rs_f2a_smonth_merge_cube(dst, shape, ent.month_id, &ent.cube)?;
        }
        Ok(())
    }
}
pub fn sift_smonth_bytes(t: &SiftScopeMonthTableC) -> usize {
    let tr = &*t;
    tr.bytes + (tr.ht_cap as usize) * size_of::<u32>()
}
