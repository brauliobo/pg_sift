use super::*;
#[inline]
unsafe fn dset_fold(dst: *mut SiftScopeCubeAccC, src: *const SiftScopeCubeAccC, d: u32) {
    unsafe {
        let ds = (&*src).dset[d as usize];
        if ds.is_null() {
            return;
        }
        if (&*ds).overflow {
            sift_scube_dset_append(dst, d, ptr::null(), 1);
        } else {
            let mut n = 0u32;
            let ids = sift_scube_dset_ids(src, d, &mut n);
            sift_scube_dset_append(dst, d, ids, n);
        }
    }
}
pub unsafe fn sift_scube_copy(dst: *mut SiftScopeCubeAccC, src: *const SiftScopeCubeAccC) {
    unsafe {
        sift_scube_sort(src);
        *dst = *src;
        let (dr, sr) = (&mut *dst, &*src);
        dr.leaf = palloc(
            usize::from(sr.shape.nmeas) * size_of::<SiftScopeLeafAggC>(),
            false,
        )
        .cast::<SiftScopeLeafAggC>();
        dr.null_leaves = SiftMeasMaskC::default();
        let leaf_s = sift_pg_base::guard::opt_slice_mut(dr.leaf, usize::from(sr.shape.nmeas));
        for m in 0..u32::from(sr.shape.nmeas) {
            leaf_s[m as usize] = leaf_at(sr, m);
        }
        for i in 0..ndim_all(sr) {
            let (sd, dd) = (&*dim_at_ptr(src.cast_mut(), i), &mut *dim_at_ptr(dst, i));
            let bytes = (sd.ngroups as usize) * rec_size(&sr.shape, u32::from(sd.nk));
            dd.groups = ptr::null_mut();
            dd.ht = ptr::null_mut();
            dd.ht_cap = 0;
            dd.cap = 0;
            if bytes > 0 {
                dd.groups = palloc(bytes, false).cast::<c_char>();
                dd.cap = sd.ngroups;
                sift_pg_base::guard::copy_opt(
                    sd.groups.cast::<u8>(),
                    dd.groups.cast::<u8>(),
                    bytes,
                );
            }
        }
        for s in 0..SIFT_SCOPE_DSETS_CAP {
            dr.dset[s] = ptr::null_mut();
            dset_fold(dst, src, s as u32);
        }
    }
}
pub(crate) unsafe fn sift_scube_bytes(a: *const SiftScopeCubeAccC) -> usize {
    unsafe {
        let ar = &*a;
        let live_leaves = (u32::from(ar.shape.nmeas) - mm_popcount(ar.null_leaves)) as usize;
        let mut n = size_of::<SiftScopeCubeAccC>() + size_of::<SiftScopeLeafAggC>() * live_leaves;
        for i in 0..ndim_all(ar) {
            let d = &*dim_at_ptr(a.cast_mut(), i);
            n += (d.cap as usize) * rec_size(&ar.shape, u32::from(d.nk))
                + (d.ht_cap as usize) * size_of::<u16>();
        }
        for s in 0..SIFT_SCOPE_DSETS_CAP {
            let ds = ar.dset[s];
            if !ds.is_null() {
                n += size_of::<SiftScopeDSetC>() + ((&*ds).cap as usize) * size_of::<i64>();
            }
        }
        n
    }
}
pub unsafe fn sift_scube_dset_append(
    a: *mut SiftScopeCubeAccC,
    d: u32,
    mut ids: *const i64,
    mut n: u32,
) {
    unsafe {
        if n == 0 {
            return;
        }
        let ar = &mut *a;
        let mut sp = ar.dset[d as usize];
        if sp.is_null() {
            sp = palloc(size_of::<SiftScopeDSetC>(), true).cast::<SiftScopeDSetC>();
            ar.dset[d as usize] = sp;
        }
        let s = &mut *sp;
        if s.overflow || ids.is_null() {
            if ids.is_null() {
                dset_mark_overflow(s);
            }
            return;
        }
        while n > 0 && !s.overflow {
            if s.n == SIFT_SCOPE_DSET_CAP {
                dset_norm(s);
                if s.overflow {
                    return;
                }
                if s.n == SIFT_SCOPE_DSET_CAP {
                    let slice_ids = sift_pg_base::guard::opt_slice(ids, n as usize);
                    if !dset_full_has(s, slice_ids) {
                        dset_mark_overflow(s);
                    }
                    return;
                }
            }
            let take = n.min(SIFT_SCOPE_DSET_CAP - s.n);
            if s.n + take > s.cap {
                s.cap = (s.cap * 2).max(16).max(s.n + take).min(SIFT_SCOPE_DSET_CAP);
                let bytes = (s.cap as usize) * size_of::<i64>();
                s.ids = repalloc_or_alloc(s.ids.cast(), bytes).cast::<i64>();
            }
            sift_pg_base::guard::copy_opt(ids, s.ids.add(s.n as usize), take as usize);
            ids = ids.add(take as usize);
            s.n += take;
            n -= take;
            if s.n - s.sorted > s.sorted.max(64) || s.n >= SIFT_SCOPE_DSET_CAP {
                dset_norm(s);
            }
        }
    }
}
pub unsafe fn sift_scube_dset_ids(
    a: *const SiftScopeCubeAccC,
    d: u32,
    n_out: &mut u32,
) -> *const i64 {
    unsafe {
        let sp = (&*a).dset[d as usize];
        if sp.is_null() {
            *n_out = 0;
            return ptr::null();
        }
        let s = &mut *sp;
        dset_norm(s);
        *n_out = s.n;
        s.ids
    }
}
pub unsafe fn sift_scube_distinct(a: *const SiftScopeCubeAccC, d: u32) -> u32 {
    let mut n = 0u32;
    unsafe {
        let _ = sift_scube_dset_ids(a, d, &mut n);
    }
    n
}
#[inline(always)]
unsafe fn dim_note_row_with(
    s: *const SiftScopeShapeC,
    d_ptr: *mut SiftScopeDimC,
    dim_idx: u32,
    r: *const SiftScopeRowsC,
    row: u32,
    valid: *const bool,
    bin_cut: *const [f64; 2],
    mut map_key: impl FnMut(u32, i64) -> Result<i64, sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (sr, rr, nk) = (&*s, &*r, u32::from((&*d_ptr).nk));
        let ndims = u32::from(sr.ndims);
        let mut key = [0i64; SIFT_SCOPE_RDIMS_CAP];
        let mut all_present = true;
        for (j, slot) in key[..nk as usize].iter_mut().enumerate() {
            let comp = if dim_idx < ndims {
                dim_idx
            } else {
                u32::from(sr.rollup[(dim_idx - ndims) as usize].dim[j])
            };
            let col = rr.dim[comp as usize];
            if col.is_null() {
                all_present = false;
                break;
            }
            let raw = sift_pg_base::guard::opt_slice(col, rr.n as usize)[row as usize];
            *slot = map_key(comp, raw)?;
        }
        if all_present {
            let rec = sift_sdim_group_for(&*s, d_ptr, key.as_ptr());
            if !rec.is_null() {
                sift_scube_shape_dim_note(&*s, rec, nk, &*r, row, valid, bin_cut);
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn dim_note_row_checked(
    s: *const SiftScopeShapeC,
    d_ptr: *mut SiftScopeDimC,
    dim_idx: u32,
    r: *const SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
    valid: *const bool,
    bin_cut: *const [f64; 2],
) -> Result<(), sift_host::SiftError> {
    if map.is_null() {
        return unsafe {
            dim_note_row_with(s, d_ptr, dim_idx, r, row, valid, bin_cut, |_, raw| Ok(raw))
        };
    }
    unsafe {
        dim_note_row_with(s, d_ptr, dim_idx, r, row, valid, bin_cut, |comp, raw| {
            dim_key_checked(map, comp, raw)
        })
    }
}
pub unsafe fn sift_rs_f2a_scube_add_row(
    a: *mut SiftScopeCubeAccC,
    r: *const SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (ar, rr) = (&mut *a, &*r);
        let s = ar.shape;
        let mut valid = [false; SIFT_SCOPE_MEAS_CAP as usize];
        if mm_any(ar.null_leaves) {
            row_leaves(ar, rr, row);
        }
        let mut leaf_i = 0usize;
        for m in 0..u32::from(s.nmeas) {
            let mi = m as usize;
            if mm_test(ar.null_leaves, m) {
                valid[mi] = false;
                continue;
            }
            let l = &mut sift_pg_base::guard::opt_slice_mut(
                ar.leaf,
                (u32::from(ar.shape.nmeas) - mm_popcount(ar.null_leaves)) as usize,
            )[leaf_i];
            leaf_i += 1;
            let is_aside = rr.meas[mi].is_null()
                || (!rr.meas_null[mi].is_null()
                    && sift_pg_base::guard::opt_slice(rr.meas_null[mi], rr.n as usize)
                        [row as usize]
                        == SIFT_MEAS_ASIDE);
            if is_aside {
                valid[mi] = false;
                l.zflags |= SIFT_SLA_SKIP;
                continue;
            }
            let is_valid = rr.meas_null[mi].is_null()
                || sift_pg_base::guard::opt_slice(rr.meas_null[mi], rr.n as usize)[row as usize]
                    == 0;
            valid[mi] = is_valid;
            if !is_valid {
                l.nnull += 1;
                continue;
            }
            let v = sift_pg_base::guard::opt_slice(rr.meas[mi], rr.n as usize)[row as usize];
            leaf_add_val(&ar.shape, bin_cut, l, m, ar.row_count == l.nnull, v);
        }
        if !rr.time.is_null()
            && (rr.time_null.is_null()
                || sift_pg_base::guard::opt_slice(rr.time_null, rr.n as usize)[row as usize] == 0)
        {
            let t = sift_pg_base::guard::opt_slice(rr.time, rr.n as usize)[row as usize];
            time_add_one(
                &mut ar.has_time,
                &mut ar.time_min,
                &mut ar.time_max,
                &mut ar.time_nn,
                &mut ar.time_min_cnt,
                &mut ar.time_max_cnt,
                t,
            );
        }
        let ndall = ndim_all(ar);
        let shape_ptr = &ar.shape as *const SiftScopeShapeC;
        for i in 0..ndall {
            let d_ptr = dim_at_ptr(a, i);
            dim_note_row_checked(shape_ptr, d_ptr, i, r, row, map, valid.as_ptr(), bin_cut)?;
        }
        sift_dset_filter_cube_row(a, r, row);
        ar.row_count += 1;
        Ok(())
    }
}
pub(crate) use self::sift_rs_f2a_scube_add_row as scube_add_row_inner;
pub unsafe fn sift_rs_f2a_scube_add_rows(
    a: *mut SiftScopeCubeAccC,
    r: *const SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
) -> Result<(), sift_host::SiftError> {
    for i in 0..nsel {
        let row = if sel.is_null() {
            i
        } else {
            unsafe { sift_pg_base::guard::opt_slice(sel, nsel as usize)[i as usize] }
        };
        unsafe { scube_add_row_inner(a, r, row, map, bin_cut) }?;
    }
    Ok(())
}
fn dim_remapped(a: &SiftScopeCubeAccC, i: u32, map: *const SiftScopeDictMapC) -> bool {
    if map.is_null() {
        return false;
    }
    let mref = unsafe { &*map };
    let nk = unsafe { u32::from((*dim_at_ptr(ptr::from_ref(a).cast_mut(), i)).nk) };
    for j in 0..nk {
        if !mref.map[comp_dim(a, i, j) as usize].is_null() {
            return true;
        }
    }
    false
}
unsafe fn scube_own_copy(
    src: *const SiftScopeCubeAccC,
    tmp: *mut SiftScopeCubeAccC,
    copied: &mut bool,
) -> *const SiftScopeCubeAccC {
    if !*copied {
        unsafe { sift_scube_copy(tmp, src) };
        *copied = true;
    }
    tmp
}
pub(super) unsafe fn scube_align(
    dst: *mut SiftScopeCubeAccC,
    mut src: *const SiftScopeCubeAccC,
    tmp: &mut SiftScopeCubeAccC,
    copied: &mut bool,
) -> Result<*const SiftScopeCubeAccC, sift_host::SiftError> {
    unsafe {
        *copied = false;
        let (d_sh, s_sh) = ((&*dst).shape, (&*src).shape);
        if d_sh.nmeas < s_sh.nmeas {
            crate::f2::cube::dim::scube_widen_inner(&mut *dst, &s_sh)?;
        } else if s_sh.nmeas < d_sh.nmeas {
            src = scube_own_copy(src, tmp, copied);
            crate::f2::cube::dim::scube_widen_inner(&mut *tmp, &d_sh)?;
        }
        let (d_sh2, s_sh2) = ((&*dst).shape, (&*src).shape);
        if d_sh2.dim_bins && (!s_sh2.dim_bins || !mm_eq(d_sh2.bin_meas, s_sh2.bin_meas)) {
            sift_scube_drop_dim_bins(dst);
        }
        let d_bins_now = (&*dst).shape.dim_bins;
        if !d_bins_now && s_sh2.dim_bins {
            src = scube_own_copy(src, tmp, copied);
            sift_scube_drop_dim_bins(tmp);
        }
        Ok(src)
    }
}
pub(crate) unsafe fn rec_agg_ptrs(
    shape: &SiftScopeShapeC,
    rec: *mut c_char,
    nk: u32,
) -> (
    *mut crate::f2::cube::abi::SiftScopeGroupMC,
    *mut crate::f2::cube::abi::SiftScopeGroupExtC,
    *mut crate::f2::cube::abi::SiftScopeGroupBinsC,
) {
    unsafe {
        let m = rec_m_mut(rec, nk);
        let e = if shape.minmax {
            rec_ext_mut(shape, rec, nk)
        } else {
            ptr::null_mut()
        };
        let b = if shape.dim_bins && mm_any(shape.bin_meas) {
            rec_bins_mut(shape, rec, nk)
        } else {
            ptr::null_mut()
        };
        (m, e, b)
    }
}
#[inline(always)]
pub(crate) fn ext_merge_group_fast(
    shape: &SiftScopeShapeC,
    m: u32,
    is_flt: bool,
    has_dst: bool,
    dst: &mut crate::f2::cube::abi::SiftScopeGroupExtC,
    src: &crate::f2::cube::abi::SiftScopeGroupExtC,
) {
    if !has_dst {
        *dst = *src;
        return;
    }
    if is_flt {
        let dmin = f64::from_bits(dst.min as u64);
        let smin = f64::from_bits(src.min as u64);
        let dmax = f64::from_bits(dst.max as u64);
        let smax = f64::from_bits(src.max as u64);
        if !dmin.is_nan() && !smin.is_nan() && !dmax.is_nan() && !smax.is_nan() {
            if smin < dmin {
                dst.min = src.min;
                dst.min_cnt = src.min_cnt;
            } else if smin == dmin {
                dst.min_cnt = if dst.min_cnt == 0 || src.min_cnt == 0 {
                    0
                } else {
                    dst.min_cnt.checked_add(src.min_cnt).unwrap_or(0)
                };
            }
            if smax > dmax {
                dst.max = src.max;
                dst.max_cnt = src.max_cnt;
            } else if smax == dmax {
                dst.max_cnt = if dst.max_cnt == 0 || src.max_cnt == 0 {
                    0
                } else {
                    dst.max_cnt.checked_add(src.max_cnt).unwrap_or(0)
                };
            }
            dst.min2_pack = 0;
            dst.max2_pack = 0;
            return;
        }
    }
    crate::f2::cube::extrema::ext_merge_group(shape, m, true, dst, src);
}

pub(crate) unsafe fn scube_group_merge_inner(
    a: &SiftScopeCubeAccC,
    drec: *mut c_char,
    srec: *const c_char,
    nk: u32,
) {
    unsafe {
        let ((dm, de, db), (sm, se, sb)) = (
            rec_agg_ptrs(&a.shape, drec, nk),
            rec_agg_ptrs(&a.shape, srec.cast_mut(), nk),
        );
        *rec_cnt_mut(drec, nk) += *rec_cnt_mut(srec.cast_mut(), nk);
        let nmeas = u32::from(a.shape.nmeas);
        let has_ext = !de.is_null();
        let has_bins = !db.is_null();
        let nmeas_usize = usize::from(a.shape.nmeas);
        let dm = sift_pg_base::guard::opt_slice_mut(dm, nmeas_usize);
        let sm = sift_pg_base::guard::opt_slice(sm, nmeas_usize);
        let de = sift_pg_base::guard::opt_slice_mut(de, nmeas_usize);
        let se = sift_pg_base::guard::opt_slice(se, nmeas_usize);
        let mut had_dst = [0u64; 2];
        let mut src_has = [0u64; 2];
        for m in 0..nmeas {
            let mi = m as usize;
            let sg = &sm[mi];
            if sg.nn == 0 {
                continue;
            }
            let w = (m >> 6) as usize;
            let bit = 1u64 << (m & 63);
            src_has[w] |= bit;
            let dg = &mut dm[mi];
            if dg.nn > 0 {
                had_dst[w] |= bit;
            }
            dg.nn += sg.nn;
            if mm_test(a.shape.float_meas, m) {
                dg.val.sum_f += sg.val.sum_f;
            } else {
                let s = i128_from_a8(dg.val.sum).wrapping_add(i128_from_a8(sg.val.sum));
                dg.val.sum = i128_to_a8(s);
            }
        }
        if has_ext {
            for (w, &mut_bits) in src_has.iter().enumerate() {
                let mut bits = mut_bits;
                let hd = had_dst[w];
                let flt = a.shape.float_meas.w[w];
                while bits != 0 {
                    let b = bits.trailing_zeros();
                    bits &= bits - 1;
                    let m = ((w as u32) << 6) | b;
                    let mi = m as usize;
                    ext_merge_group_fast(
                        &a.shape,
                        m,
                        ((flt >> b) & 1) != 0,
                        ((hd >> b) & 1) != 0,
                        &mut de[mi],
                        &se[mi],
                    );
                }
            }
        }
        if has_bins {
            let nbins = crate::f2::cube::extrema::shape_nbins(&a.shape) as usize;
            let d_bins = sift_pg_base::guard::opt_slice_mut(db, nbins);
            let s_bins = sift_pg_base::guard::opt_slice(sb, nbins);
            for (dbin, sbin) in d_bins.iter_mut().zip(s_bins) {
                for b in 0..5 {
                    dbin.bin_n[b] += sbin.bin_n[b];
                }
            }
        }
    }
}
pub unsafe fn sift_scube_group_merge(
    a: *const SiftScopeCubeAccC,
    drec: *mut c_char,
    srec: *const c_char,
    nk: u32,
) {
    unsafe { scube_group_merge_inner(&*a, drec, srec, nk) };
}
pub(crate) unsafe fn read_cube_opt(
    m: *const crate::cube::abi::SiftScopeMetaC,
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    len: u32,
    need: SiftScopeNeedMaskC,
) -> Result<Option<SiftScopeCubeAccC>, sift_host::SiftError> {
    let mut out = SiftScopeCubeAccC::default();
    let mut ok = false;
    unsafe {
        crate::f2::cube::cubewire::sift_rs_f2a_scube_read_ext(
            m, sec, off, len, need, &mut out, &mut ok,
        )
    }?;
    Ok(ok.then_some(out))
}
pub(crate) unsafe fn read_cube_checked(
    m: *const crate::cube::abi::SiftScopeMetaC,
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    len: u32,
    need: SiftScopeNeedMaskC,
    msg: &str,
) -> Result<SiftScopeCubeAccC, sift_host::SiftError> {
    unsafe { read_cube_opt(m, sec, off, len, need) }?
        .ok_or_else(|| crate::err_of(SiftStatus::ErrInvariant, msg))
}
#[inline]
pub(crate) fn scube_merge_time(dst: &mut SiftScopeCubeAccC, src: &SiftScopeCubeAccC) {
    if src.has_time {
        time_merge(
            &mut dst.has_time,
            &mut dst.time_min,
            &mut dst.time_max,
            &mut dst.time_nn,
            &mut dst.time_min_cnt,
            &mut dst.time_max_cnt,
            true,
            src.time_min,
            src.time_max,
            src.time_nn,
            src.time_min_cnt,
            src.time_max_cnt,
        );
    }
}
pub(crate) unsafe fn scube_fold_leaves_and_time(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
) {
    let (dr, sr) = unsafe { (&mut *dst, &*src) };
    unsafe { sift_scube_fold_leaves(&mut *dst, &*src) };
    scube_merge_time(dr, sr);
    dr.row_count += sr.row_count;
}
pub unsafe fn sift_rs_f2a_scube_merge(
    dst: *mut SiftScopeCubeAccC,
    src_in: *const SiftScopeCubeAccC,
    map: *const SiftScopeDictMapC,
) -> Result<(), sift_host::SiftError> {
    let (mut tmp, mut copied) = (NONE_CUBE.0, false);
    let src = match unsafe { scube_align(dst, src_in, &mut tmp, &mut copied) } {
        Ok(p) => p,
        Err(e) => {
            if copied {
                unsafe { sift_scube_free(&mut tmp) };
            }
            return Err(e);
        }
    };
    let (dr, sr) = unsafe { (&mut *dst, &*src) };
    let s = dr.shape;
    if !shape_equal_ref(&s, &sr.shape) {
        if copied {
            unsafe { sift_scube_free(&mut tmp) };
        }
        return Err(crate::err_of(
            SiftStatus::ErrInvariant,
            "scope cube merge: shapes differ",
        ));
    }
    unsafe { scube_fold_leaves_and_time(dst, src) };
    let ndall = ndim_all(dr);
    for i in 0..ndall {
        let dd = dim_at_ptr(dst, i);
        let sd = dim_at_ptr(src.cast_mut(), i);
        let (dd_ovf, sd_ovf, sd_ng, sd_nk) = unsafe {
            let sd = &*sd;
            ((&*dd).overflow, sd.overflow, sd.ngroups, u32::from(sd.nk))
        };
        if sd_ovf {
            unsafe { sift_sdim_overflow(dd) };
            continue;
        }
        if !dim_remapped(dr, i, map) {
            if !dd_ovf {
                unsafe { sift_sdim_merge(dst, dd, sd, sift_scube_group_merge) };
            }
            continue;
        }
        for g in 0..sd_ng {
            let srec = unsafe { dim_rec(&sr.shape, &*sd, g) };
            let mut key = [0i64; SIFT_SCOPE_RDIMS_CAP];
            for j in 0..sd_nk {
                let raw = unsafe { *rec_key(srec).add(j as usize) };
                match dim_key_checked(map, comp_dim(dr, i, j), raw) {
                    Ok(v) => key[j as usize] = v,
                    Err(e) => {
                        if copied {
                            unsafe { sift_scube_free(&mut tmp) };
                        }
                        return Err(e);
                    }
                }
            }
            let drec = unsafe { sift_sdim_group_for(&dr.shape, dd, key.as_ptr()) };
            if drec.is_null() {
                break;
            }
            unsafe { scube_group_merge_inner(dr, drec, srec, sd_nk) };
        }
    }
    for d in 0..u32::from(s.ndsets) {
        unsafe { dset_fold(dst, src, d) };
    }
    dr.partial |= sr.partial;
    if copied {
        unsafe { sift_scube_free(&mut tmp) };
    }
    Ok(())
}
pub(crate) use self::sift_rs_f2a_scube_merge as scube_merge_inner;
