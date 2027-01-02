use super::*;
use crate::cube::abi::Section;
pub(in crate::cube) fn dset_fold(
    dst: &mut SiftScopeCubeAccC,
    src: &SiftScopeCubeAccC,
    d: usize,
) -> Result<(), SiftError> {
    if let Some(set) = unsafe { src.dset[d].as_mut() } {
        let ids = if set.overflow { None } else { Some(set.normalized()) };
        dst.append_dset(d, ids)?;
    }
    Ok(())
}
pub fn sift_scube_copy(src: &SiftScopeCubeAccC) -> Result<SiftScopeCubeAccC, SiftError> {
    sift_scube_sort(src);
    let mut copy = SiftScopeCubeAccC {
        leaf: ptr::null_mut(),
        null_leaves: SiftMeasMaskC::default(),
        dim: [ZERO_DIM; SIFT_SCOPE_DIMS_CAP],
        rollup: [ZERO_DIM; SIFT_SCOPE_ROLLUPS_CAP],
        dset: [ptr::null_mut(); SIFT_SCOPE_DSETS_CAP],
        ..*src
    };
    let result = copy_tables(&mut copy, src);
    if let Err(e) = result {
        crate::f2::cube::cube::scube_free_inner(&mut copy);
        return Err(e);
    }
    Ok(copy)
}
fn copy_tables(dr: &mut SiftScopeCubeAccC, sr: &SiftScopeCubeAccC) -> Result<(), SiftError> {
    unsafe {
        dr.leaf =
            sift_pg_base::pg::palloc_checked(usize::from(sr.shape.nmeas) * size_of::<SiftScopeLeafAggC>())?.cast();
        for m in 0..u32::from(sr.shape.nmeas) {
            dr.leaf.add(m as usize).write(leaf_at(sr, m));
        }
        for (sd, dd) in sr.dim.iter().zip(&mut dr.dim).chain(sr.rollup.iter().zip(&mut dr.rollup)) {
            *dd = SiftScopeDimC { ngroups: sd.ngroups, nk: sd.nk, overflow: sd.overflow, ..Default::default() };
            let bytes = sd.ngroups as usize * rec_size(&sr.shape, u32::from(sd.nk));
            if bytes > 0 {
                dd.groups = sift_pg_base::pg::palloc_checked(bytes)?.cast();
                dd.cap = sd.ngroups;
                sift_pg_base::guard::copy_opt(sd.groups, dd.groups, bytes);
            }
        }
        for s in 0..SIFT_SCOPE_DSETS_CAP {
            dset_fold(dr, sr, s)?;
        }
        Ok(())
    }
}
pub(crate) fn sift_scube_bytes(a: &SiftScopeCubeAccC) -> usize {
    unsafe {
        let ar = &*a;
        let live_leaves = (u32::from(ar.shape.nmeas) - mm_popcount(ar.null_leaves)) as usize;
        let mut n = size_of::<SiftScopeCubeAccC>() + size_of::<SiftScopeLeafAggC>() * live_leaves;
        for i in 0..ndim_all(ar) {
            let d = dim_at(ar, i);
            n += (d.cap as usize) * rec_size(&ar.shape, u32::from(d.nk)) + (d.ht_cap.get() as usize) * size_of::<u16>();
        }
        for s in 0..SIFT_SCOPE_DSETS_CAP {
            let ds = ar.dset[s];
            if !ds.is_null() {
                n += (&*ds).bytes();
            }
        }
        n
    }
}
pub fn sift_scube_dset_ids(a: &SiftScopeCubeAccC, d: u32) -> &[i64] {
    match unsafe { a.dset[d as usize].as_mut() } {
        Some(set) => set.normalized(),
        None => &[],
    }
}
pub fn sift_scube_distinct(a: &SiftScopeCubeAccC, d: u32) -> u32 {
    sift_scube_dset_ids(a, d).len() as u32
}
#[inline(always)]
pub(crate) fn dim_note_row(
    sr: &SiftScopeShapeC,
    dim: &mut SiftScopeDimC,
    dim_idx: u32,
    rr: &SiftScopeRowsC,
    row: u32,
    valid: &[bool],
    bin_cut: &[[f64; 2]],
) -> Result<(), SiftError> {
    unsafe {
        let nk = u32::from(dim.nk);
        let ndims = u32::from(sr.ndims);
        let mut key = [0i64; SIFT_SCOPE_RDIMS_CAP];
        let mut all_present = true;
        for (j, slot) in key[..nk as usize].iter_mut().enumerate() {
            let comp = if dim_idx < ndims { dim_idx } else { u32::from(sr.rollup[(dim_idx - ndims) as usize].dim[j]) };
            let col = rr.dim[comp as usize];
            if col.is_null() {
                all_present = false;
                break;
            }
            *slot = sift_pg_base::guard::opt_slice(col, rr.n as usize)[row as usize];
        }
        if all_present && let Some(at) = sift_sdim_group_for(sr, dim, &key)? {
            sift_scube_shape_dim_note(sr, dim_rec(sr, dim, at), nk, rr, row, valid, bin_cut);
        }
        Ok(())
    }
}
pub(crate) fn scube_add_row_inner(
    a: &mut SiftScopeCubeAccC,
    r: &SiftScopeRowsC,
    row: u32,
    bin_cut: &[[f64; 2]],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (ar, rr) = (&mut *a, &*r);
        let s = ar.shape;
        let mut valid = [false; SIFT_SCOPE_MEAS_CAP as usize];
        if mm_any(ar.null_leaves) {
            row_leaves(ar, rr, row)?;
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
                    && sift_pg_base::guard::opt_slice(rr.meas_null[mi], rr.n as usize)[row as usize]
                        == SIFT_MEAS_ASIDE);
            if is_aside {
                valid[mi] = false;
                l.zflags |= SIFT_SLA_SKIP;
                continue;
            }
            let is_valid = rr.meas_null[mi].is_null()
                || sift_pg_base::guard::opt_slice(rr.meas_null[mi], rr.n as usize)[row as usize] == 0;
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
        let shape = ar.shape;
        for i in 0..ndall {
            let d_ptr = dim_at_mut(ar, i);
            dim_note_row(&shape, d_ptr, i, rr, row, &valid, bin_cut)?;
        }
        sift_dset_filter_cube_row(ar, rr, row)?;
        ar.row_count += 1;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_scube_add_row(
    a: &mut SiftScopeCubeAccC,
    r: &SiftScopeRowsC,
    row: u32,
    thresholds: *const [f64; 2],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cuts = if thresholds.is_null() {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(thresholds, a.shape.nmeas as usize)
        };
        scube_add_row_inner(a, r, row, cuts)
    }
}
pub fn sift_rs_f2a_scube_add_rows(
    a: &mut SiftScopeCubeAccC,
    r: &SiftScopeRowsC,
    selected: impl IntoIterator<Item = u32>,
    bin_cut: &[[f64; 2]],
) -> Result<(), sift_host::SiftError> {
    for row in selected {
        scube_add_row_inner(&mut *a, &*r, row, bin_cut)?;
    }
    Ok(())
}
#[derive(Default)]
pub(crate) struct CubeGuard(pub(crate) SiftScopeCubeAccC);
impl CubeGuard {
    pub(crate) fn into_inner(mut self) -> SiftScopeCubeAccC {
        core::mem::take(&mut self.0)
    }
}
impl Drop for CubeGuard {
    fn drop(&mut self) {
        crate::f2::cube::cube::scube_free_inner(&mut self.0);
    }
}

pub(super) fn scube_align<'a>(
    dst: &mut SiftScopeCubeAccC,
    src: &'a SiftScopeCubeAccC,
    tmp: &'a mut CubeGuard,
) -> Result<&'a SiftScopeCubeAccC, SiftError> {
    let widen_src = src.shape.nmeas < dst.shape.nmeas;
    if dst.shape.nmeas < src.shape.nmeas {
        crate::cube::dim::scube_widen_inner(dst, &src.shape)?;
    }
    let aligned = if widen_src {
        tmp.0 = sift_scube_copy(src)?;
        crate::cube::dim::scube_widen_inner(&mut tmp.0, &dst.shape)?;
        &tmp.0
    } else {
        src
    };
    if dst.shape.dim_bins && (!aligned.shape.dim_bins || !mm_eq(dst.shape.bin_meas, aligned.shape.bin_meas)) {
        sift_scube_drop_dim_bins(dst)?;
    }
    if !dst.shape.dim_bins && aligned.shape.dim_bins {
        if !widen_src {
            tmp.0 = sift_scube_copy(src)?;
        }
        sift_scube_drop_dim_bins(&mut tmp.0)?;
        return Ok(&tmp.0);
    }
    Ok(if widen_src { &tmp.0 } else { src })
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
        let e = if shape.minmax { rec_ext_mut(shape, rec, nk) } else { ptr::null_mut() };
        let b = if shape.dim_bins && mm_any(shape.bin_meas) { rec_bins_mut(shape, rec, nk) } else { ptr::null_mut() };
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
    if !is_flt {
        if src.min < dst.min {
            dst.min = src.min;
            dst.min_cnt = src.min_cnt;
        } else if src.min == dst.min {
            dst.min_cnt = if dst.min_cnt == 0 || src.min_cnt == 0 {
                0
            } else {
                dst.min_cnt.checked_add(src.min_cnt).unwrap_or(0)
            };
        }
        if src.max > dst.max {
            dst.max = src.max;
            dst.max_cnt = src.max_cnt;
        } else if src.max == dst.max {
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
    crate::f2::cube::extrema::ext_merge_group(shape, m, true, dst, src);
}

pub(crate) unsafe fn scube_group_merge_inner(shape: &SiftScopeShapeC, drec: *mut c_char, srec: *const c_char, nk: u32) {
    unsafe {
        let m_base = (nk as usize + 1) * size_of::<i64>();
        let nmeas = u32::from(shape.nmeas);
        let nmeas_usize = usize::from(shape.nmeas);
        *rec_cnt_mut(drec, nk) += *rec_cnt_mut(srec.cast_mut(), nk);
        let dm = sift_pg_base::guard::opt_slice_mut(
            drec.add(m_base).cast::<crate::f2::cube::abi::SiftScopeGroupMC>(),
            nmeas_usize,
        );
        let sm = sift_pg_base::guard::opt_slice(
            srec.add(m_base).cast::<crate::f2::cube::abi::SiftScopeGroupMC>(),
            nmeas_usize,
        );
        let e_base = m_base + nmeas_usize * size_of::<crate::f2::cube::abi::SiftScopeGroupMC>();
        let flt_w = shape.float_meas.w;
        if shape.minmax {
            let de = sift_pg_base::guard::opt_slice_mut(
                drec.add(e_base).cast::<crate::f2::cube::abi::SiftScopeGroupExtC>(),
                nmeas_usize,
            );
            let se = sift_pg_base::guard::opt_slice(
                srec.add(e_base).cast::<crate::f2::cube::abi::SiftScopeGroupExtC>(),
                nmeas_usize,
            );
            for m in 0..nmeas {
                let mi = m as usize;
                let sg = &sm[mi];
                if sg.nn == 0 {
                    continue;
                }
                let dg = &mut dm[mi];
                let had_dst = dg.nn > 0;
                dg.nn += sg.nn;
                let is_flt = ((flt_w[(m >> 6) as usize] >> (m & 63)) & 1) != 0;
                if is_flt {
                    dg.val.sum_f += sg.val.sum_f;
                } else {
                    dg.val.sum = i128_to_a8(i128_from_a8(dg.val.sum).wrapping_add(i128_from_a8(sg.val.sum)));
                }
                ext_merge_group_fast(shape, m, is_flt, had_dst, &mut de[mi], &se[mi]);
            }
        } else {
            for m in 0..nmeas {
                let mi = m as usize;
                let sg = &sm[mi];
                if sg.nn == 0 {
                    continue;
                }
                let dg = &mut dm[mi];
                dg.nn += sg.nn;
                if ((flt_w[(m >> 6) as usize] >> (m & 63)) & 1) != 0 {
                    dg.val.sum_f += sg.val.sum_f;
                } else {
                    dg.val.sum = i128_to_a8(i128_from_a8(dg.val.sum).wrapping_add(i128_from_a8(sg.val.sum)));
                }
            }
        }
        if shape.dim_bins && mm_any(shape.bin_meas) {
            let ext_sz = if shape.minmax { size_of::<crate::f2::cube::abi::SiftScopeGroupExtC>() } else { 0 };
            let b_base = e_base + nmeas_usize * ext_sz;
            let nbins = crate::f2::cube::extrema::shape_nbins(shape) as usize;
            let d_bins = sift_pg_base::guard::opt_slice_mut(
                drec.add(b_base).cast::<crate::f2::cube::abi::SiftScopeGroupBinsC>(),
                nbins,
            );
            let s_bins = sift_pg_base::guard::opt_slice(
                srec.add(b_base).cast::<crate::f2::cube::abi::SiftScopeGroupBinsC>(),
                nbins,
            );
            for (dbin, sbin) in d_bins.iter_mut().zip(s_bins) {
                for b in 0..5 {
                    dbin.bin_n[b] += sbin.bin_n[b];
                }
            }
        }
    }
}
pub(in crate::cube) fn read_cube_opt(
    m: &crate::cube::abi::SiftScopeMetaC,
    sec: Section<'_>,
    off: u64,
    len: u32,
    need: SiftScopeNeedMaskC,
) -> Result<Option<SiftScopeCubeAccC>, sift_host::SiftError> {
    let mut out = SiftScopeCubeAccC::default();
    let mut ok = false;
    crate::f2::cube::cubewire::sift_rs_f2a_scube_read_ext(Some(m), sec, off, len, need, &mut out, &mut ok)?;
    Ok(ok.then_some(out))
}
pub(in crate::cube) fn read_cube_checked(
    m: &crate::cube::abi::SiftScopeMetaC,
    sec: Section<'_>,
    off: u64,
    len: u32,
    need: SiftScopeNeedMaskC,
    msg: &str,
) -> Result<SiftScopeCubeAccC, sift_host::SiftError> {
    read_cube_opt(m, sec, off, len, need)?.ok_or_else(|| crate::err_of(SiftStatus::ErrInvariant, msg))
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
pub(in crate::cube) fn scube_fold_leaves_and_time(
    dr: &mut SiftScopeCubeAccC,
    sr: &SiftScopeCubeAccC,
) -> Result<(), SiftError> {
    sift_scube_fold_leaves(dr, sr)?;
    scube_merge_time(dr, sr);
    dr.row_count += sr.row_count;
    Ok(())
}
pub(crate) fn scube_merge_inner(
    dst: &mut SiftScopeCubeAccC,
    src_in: &SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    let mut tmp = CubeGuard::default();
    let dr = &mut *dst;
    let sr = scube_align(dr, &*src_in, &mut tmp)?;
    let s = dr.shape;
    if !shape_equal_ref(&s, &sr.shape) {
        return Err(crate::err_of(SiftStatus::ErrInvariant, "scope cube merge: shapes differ"));
    }
    scube_fold_leaves_and_time(dr, sr)?;
    let ndall = ndim_all(dr);
    for i in 0..ndall {
        let dd = dim_at_mut(dr, i);
        let sd = dim_at(sr, i);
        let (dd_ovf, sd_ovf) = (dd.overflow, sd.overflow);
        if sd_ovf {
            sift_sdim_overflow(dd);
            continue;
        }
        if !dd_ovf {
            sift_sdim_merge(&s, dd, sd)?;
        }
    }
    for d in 0..u32::from(s.ndsets) {
        dset_fold(dr, sr, d as usize)?;
    }
    dr.partial |= sr.partial;
    Ok(())
}
pub fn sift_rs_f2a_scube_merge(
    dst: &mut SiftScopeCubeAccC,
    src_in: &SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    scube_merge_inner(dst, src_in)
}
