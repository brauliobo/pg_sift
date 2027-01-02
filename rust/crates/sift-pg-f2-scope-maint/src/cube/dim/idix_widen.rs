use super::*;
pub unsafe fn sift_scube_shape_dim_note(
    sr: &SiftScopeShapeC,
    rec: *mut c_char,
    nk: u32,
    rr: &SiftScopeRowsC,
    row: u32,
    valid: &[bool],
    bin_cut: &[[f64; 2]],
) {
    let nmeas = usize::from(sr.nmeas);
    let nbins = shape_nbins(sr) as usize;
    let has_bins = sr.dim_bins && mm_any(sr.bin_meas) && !bin_cut.is_empty();
    // SAFETY: `rec` is a live group record for shape `sr` and `rr.meas[mi]` holds `rr.n` rows.
    let (gm, ge, gb) = unsafe {
        let cnt = rec_cnt_mut(rec, nk);
        *cnt = u64::wrapping_add(*cnt, 1);
        let gm = opt_slice_mut(rec_m_mut(rec, nk), nmeas);
        let ge = if sr.minmax { opt_slice_mut(rec_ext_mut(sr, rec, nk), nmeas) } else { &mut [] };
        let gb = if has_bins { opt_slice_mut(rec_bins_mut(sr, rec, nk), nbins) } else { &mut [] };
        (gm, ge, gb)
    };
    for m in 0..u32::from(sr.nmeas) {
        let mi = m as usize;
        if !valid[mi] {
            continue;
        }
        // SAFETY: `rr.meas[mi]` has at least `rr.n` elements and `row < rr.n`.
        let v = unsafe { opt_slice(rr.meas[mi], rr.n as usize)[row as usize] };
        let g = &mut gm[mi];
        let first = g.nn == 0;
        g.nn += 1;
        if mm_test(sr.float_meas, m) {
            // SAFETY: `float_meas` selects the `sum_f` variant of `g.val`.
            unsafe { g.val.sum_f += f64::from_bits(v as u64) };
        } else {
            // SAFETY: `!float_meas` selects the `sum` variant of `g.val`.
            let sum = i128_from_a8(unsafe { g.val.sum }).wrapping_add(i128::from(v));
            g.val.sum = i128_to_a8(sum);
        }
        if !ge.is_empty() {
            let e = &mut ge[mi];
            ext_add_one2_raw(
                mm_test(sr.float_meas, m),
                first,
                v,
                &mut e.min,
                &mut e.max,
                &mut e.min_cnt,
                &mut e.max_cnt,
                &mut e.min2_pack,
                &mut e.max2_pack,
            );
        }
        if !gb.is_empty() && mm_test(sr.bin_meas, m) {
            let bi = shape_bin_ord(sr, m) as usize;
            let bidx = bin_idx(sr, bin_cut, m, v);
            gb[bi].bin_n[bidx] += 1;
        }
    }
}
pub fn sift_scube_dim_init_arr(sr: &SiftScopeShapeC, dims: &mut [SiftScopeDimC]) {
    let nd = usize::from(sr.ndims);

    let (simple, rollups) = dims.split_at_mut(nd);
    for dim in simple {
        dim.nk = 1;
    }
    for (dim, def) in rollups.iter_mut().zip(&sr.rollup) {
        dim.nk = def.nd;
    }
}
#[inline]
fn dim_bytes_of(s: &SiftScopeShapeC, d: &SiftScopeDimC) -> usize {
    (d.cap as usize) * rec_size(s, u32::from(d.nk)) + (d.ht_cap.get() as usize) * size_of::<u16>()
}
fn update_dim_bytes(total: Option<&mut usize>, s: &SiftScopeShapeC, d: &SiftScopeDimC, before: usize) {
    if let Some(total) = total {
        let after = dim_bytes_of(s, d);
        if after >= before {
            *total += after - before;
        } else {
            *total = total.saturating_sub(before - after);
        }
    }
}
pub fn sift_rs_f2a_scube_dim_add_row(
    s: &SiftScopeShapeC,
    dims: &mut [SiftScopeDimC],
    r: &SiftScopeRowsC,
    row: u32,
    valid: &[bool],
    bin_cut: &[[f64; 2]],
    mut bytes_io: Option<&mut usize>,
) -> Result<(), sift_host::SiftError> {
    let (sr, _rr) = (&*s, &*r);
    let ndims = u32::from(sr.ndims);
    let ndall = ndims + u32::from(sr.nrollups);
    for i in 0..ndall {
        let d = &mut dims[i as usize];
        let before = if bytes_io.is_some() { dim_bytes_of(sr, d) } else { 0 };
        crate::f2::cube::cube::ops::dim_note_row(s, d, i, &*r, row, valid, bin_cut)?;
        update_dim_bytes(bytes_io.as_deref_mut(), sr, d, before);
    }
    Ok(())
}
pub(in crate::cube) fn sift_scube_drop_dim_bins(ar: &mut SiftScopeCubeAccC) -> Result<(), SiftError> {
    unsafe {
        let old_sh = ar.shape;
        if !old_sh.dim_bins {
            return Ok(());
        }
        let mut new_sh = old_sh;
        new_sh.dim_bins = false;
        let ndims = usize::from(old_sh.ndims);
        let ndall = ndims + usize::from(old_sh.nrollups);
        for i in 0..ndall {
            let d = if i < ndims { &mut ar.dim[i] } else { &mut ar.rollup[i - ndims] };
            let old_rsz = rec_size(&old_sh, u32::from(d.nk));
            let new_rsz = rec_size(&new_sh, u32::from(d.nk));
            if old_rsz != new_rsz && d.ngroups > 0 && !d.groups.is_null() {
                let n = d.ngroups as usize;
                let ng = palloc_checked(n * new_rsz)?.cast::<c_char>();
                let src = opt_slice(d.groups.cast::<u8>(), n * old_rsz);
                let dst = opt_slice_mut(ng.cast::<u8>(), n * new_rsz);
                for (s, t) in src.chunks_exact(old_rsz).zip(dst.chunks_exact_mut(new_rsz)) {
                    t.copy_from_slice(&s[..new_rsz]);
                }
                pfree(d.groups);
                d.groups = ng;
                d.cap = d.ngroups;
            }
        }
        ar.shape.dim_bins = false;
        Ok(())
    }
}
fn widen_record(from: &SiftScopeShapeC, to: &SiftScopeShapeC, src: &[u8], dst: &mut [u8], nk: u32) {
    let head = (nk as usize + 1) * size_of::<i64>();
    let from_m = usize::from(from.nmeas) * size_of::<SiftScopeGroupMC>();
    let to_m = usize::from(to.nmeas) * size_of::<SiftScopeGroupMC>();
    dst.fill(0);
    dst[..head + from_m].copy_from_slice(&src[..head + from_m]);
    if from.minmax {
        let len = usize::from(from.nmeas) * size_of::<SiftScopeGroupExtC>();
        dst[head + to_m..head + to_m + len].copy_from_slice(&src[head + from_m..head + from_m + len]);
    }
    let fbins = shape_nbins(from) as usize;
    if fbins > 0 {
        let ext_sz = if from.minmax { size_of::<SiftScopeGroupExtC>() } else { 0 };
        let s_off = head + usize::from(from.nmeas) * (size_of::<SiftScopeGroupMC>() + ext_sz);
        let d_off = head + usize::from(to.nmeas) * (size_of::<SiftScopeGroupMC>() + ext_sz);
        let len = fbins * size_of::<SiftScopeGroupBinsC>();
        dst[d_off..d_off + len].copy_from_slice(&src[s_off..s_off + len]);
    }
}
pub(in crate::cube) fn scube_widen_inner(
    a: &mut SiftScopeCubeAccC,
    to: &SiftScopeShapeC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let from = a.shape;
        if from.nmeas >= to.nmeas || u32::from(to.nmeas) > SIFT_SCOPE_MEAS_CAP {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope cube widen: invalid measure range"));
        }
        let grown = mm_andnot(mm_low_bits(u32::from(to.nmeas)), mm_low_bits(u32::from(from.nmeas)));
        let mut wide = from;
        wide.nmeas = to.nmeas;
        wide.float_meas = mm_or(wide.float_meas, mm_and(to.float_meas, grown));
        wide.bin_meas = mm_or(wide.bin_meas, mm_and(to.bin_meas, grown));
        let ndims = usize::from(from.ndims);
        let ndall = ndims + usize::from(from.nrollups);
        for i in 0..ndall {
            let d = if i < ndims { &mut a.dim[i] } else { &mut a.rollup[i - ndims] };
            if d.groups.is_null() || d.cap == 0 {
                continue;
            }
            let nk = u32::from(d.nk);
            let old_rsz = rec_size(&from, nk);
            let new_rsz = rec_size(&wide, nk);
            let groups = sift_pg_base::pg::palloc_checked((d.cap as usize) * new_rsz)?.cast::<c_char>();
            let n = d.ngroups as usize;
            let src = opt_slice(d.groups.cast::<u8>(), n * old_rsz);
            let dst = opt_slice_mut(groups.cast::<u8>(), n * new_rsz);
            for (s, t) in src.chunks_exact(old_rsz).zip(dst.chunks_exact_mut(new_rsz)) {
                widen_record(&from, &wide, s, t, nk);
            }
            pfree(d.groups);
            d.groups = groups;
        }
        if !a.leaf.is_null() && !mm_any(a.null_leaves) {
            let new_bytes = usize::from(wide.nmeas) * size_of::<SiftScopeLeafAggC>();
            a.leaf = sift_pg_base::pg::repalloc_checked(a.leaf.cast(), new_bytes)?.cast::<SiftScopeLeafAggC>();
            let leaves = opt_slice_mut(a.leaf, usize::from(wide.nmeas));
            for m in u32::from(from.nmeas)..u32::from(wide.nmeas) {
                leaves[m as usize] = SiftScopeLeafAggC {
                    zflags: leaf_flags(&wide, m),
                    nnull: a.row_count,
                    ..SiftScopeLeafAggC::default()
                };
            }
        } else {
            a.null_leaves = mm_or(a.null_leaves, grown);
        }
        a.shape = wide;
        Ok(())
    }
}
pub fn sift_rs_f2a_scube_widen(a: &mut SiftScopeCubeAccC, to: &SiftScopeShapeC) -> Result<(), sift_host::SiftError> {
    scube_widen_inner(a, to)
}
pub(in crate::cube) fn sift_rs_f2a_scube_dim_merge_dims(
    s: &SiftScopeShapeC,
    dst_dims: &mut [SiftScopeDimC],
    src: &SiftScopeCubeAccC,
    mut bytes_io: Option<&mut usize>,
) -> Result<(), sift_host::SiftError> {
    let (sr, srcr) = (&*s, src);
    if sr.dim_bins && !srcr.shape.dim_bins {
        return Err(crate::err_of(SiftStatus::ErrInvariant, "scope dim merge: source lacks dim_bins"));
    }
    let ndims = u32::from(sr.ndims);
    let ndall = ndims + u32::from(sr.nrollups);
    for i in 0..ndall {
        let ddr = &mut dst_dims[i as usize];
        let sdr = if i < ndims { &srcr.dim[i as usize] } else { &srcr.rollup[(i - ndims) as usize] };
        let before = if bytes_io.is_some() { dim_bytes_of(sr, ddr) } else { 0 };
        if sdr.overflow {
            sift_sdim_overflow(ddr);
        } else if sr.dim_bins == srcr.shape.dim_bins {
            if !ddr.overflow {
                sift_sdim_merge(sr, ddr, sdr)?;
            }
        } else {
            let nk = u32::from(sdr.nk);
            unsafe {
                for g in 0..sdr.ngroups {
                    let srec = dim_rec(&srcr.shape, sdr, g);
                    let mut key = [0i64; SIFT_SCOPE_RDIMS_CAP];
                    key[..nk as usize].copy_from_slice(opt_slice(rec_key(srec), nk as usize));
                    let Some(at) = sift_sdim_group_for(s, ddr, &key)? else { break };
                    let drec = dim_rec(s, ddr, at);
                    scube_group_merge_inner(sr, drec, srec, nk);
                }
            }
        }
        update_dim_bytes(bytes_io.as_deref_mut(), sr, ddr, before);
    }
    Ok(())
}
pub unsafe fn sift_idix_note(ht: &mut [u32], cap: u32, base: *const u8, stride: usize, slot: u32) {
    let off = slot as usize * stride;
    let bytes = unsafe { opt_slice(base, off + size_of::<i32>()) };
    let id = i32::from_ne_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
    crate::cube::topk::note(&mut ht[..cap as usize], id, slot);
}
