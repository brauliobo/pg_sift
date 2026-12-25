use super::*;

#[inline]
const fn id_hash(id: i32) -> u32 {
    (id as u32).wrapping_mul(2_654_435_761)
}

/// FFI entrypoint for `sift_idix_rebuild`.
///
/// # Safety
/// `ht`, `cap`, and `base` (when `n > 0`) must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_idix_rebuild(
    ht: *mut *mut u32,
    cap: *mut u32,
    base: *const c_void,
    stride: usize,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = u64::from(SDIM_HT_MIN);
    while c < u64::from(n) * 2 {
        c *= 2;
    }
    if c > u64::from(u32::MAX) || c > (PG_MAX_ALLOC_SIZE / size_of::<u32>()) as u64 {
        return set_err_hint(
            err,
            SiftStatus::ErrLimit,
            "scope summary time index exceeds size limit",
            "Use fewer distinct days or months per scope key.",
        );
    }
    // SAFETY: frees previous hash table if any.
    unsafe { pfree((*ht).cast::<c_void>()) };
    // SAFETY: allocates zeroed hash table.
    let new_ht = unsafe { palloc((c as usize) * size_of::<u32>(), true) }.cast::<u32>();
    // SAFETY: stores new table and capacity.
    unsafe {
        *ht = new_ht;
        *cap = c as u32;
    }
    for i in 0..n {
        // SAFETY: inserts slot `i`.
        unsafe { sift_idix_note(new_ht, c as u32, base, stride, i) };
    }
    SiftStatus::Ok
}

/// # Safety
/// `ht` and `base` must be valid; `cap` must be a power of two.
pub unsafe extern "C" fn sift_idix_note(
    ht: *mut u32,
    cap: u32,
    base: *const c_void,
    stride: usize,
    slot: u32,
) {
    // SAFETY: reads leading `i32` id at `slot * stride`.
    let id = unsafe {
        *base
            .cast::<u8>()
            .add((slot as usize) * stride)
            .cast::<i32>()
    };
    let mask = cap - 1;
    let mut at = id_hash(id) & mask;
    // SAFETY: open-addressed probe.
    while unsafe { *ht.add(at as usize) } != 0 {
        at = (at + 1) & mask;
    }
    // SAFETY: `at < cap`.
    unsafe { *ht.add(at as usize) = slot + 1 };
}

/// # Safety
/// `ht` and `base` must be valid; `cap` must be a power of two.
pub unsafe extern "C" fn sift_idix_find(
    ht: *const u32,
    cap: u32,
    base: *const c_void,
    stride: usize,
    id: i32,
) -> i32 {
    let mask = cap - 1;
    let mut at = id_hash(id) & mask;
    loop {
        // SAFETY: `at < cap`.
        let slot = unsafe { *ht.add(at as usize) };
        if slot == 0 {
            return -1;
        }
        // SAFETY: reads leading `i32` id at `(slot - 1) * stride`.
        let cand = unsafe {
            *base
                .cast::<u8>()
                .add(((slot - 1) as usize) * stride)
                .cast::<i32>()
        };
        if cand == id {
            return (slot - 1) as i32;
        }
        at = (at + 1) & mask;
    }
}

/// # Safety
/// `base` (when `n > 0`) and `found` must be valid pointers.
pub unsafe extern "C" fn sift_idix_search(
    base: *const c_void,
    stride: usize,
    n: u32,
    id: i32,
    found: *mut bool,
) -> u32 {
    let mut lo = 0u32;
    let mut hi = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: reads leading `i32` id at `mid * stride`.
        let cand = unsafe { *base.cast::<u8>().add((mid as usize) * stride).cast::<i32>() };
        if cand < id {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let hit = lo < n && {
        // SAFETY: `lo < n`.
        unsafe { *base.cast::<u8>().add((lo as usize) * stride).cast::<i32>() == id }
    };
    // SAFETY: `found` is valid.
    unsafe { *found = hit };
    lo
}

/// # Safety
/// `s`, `rec`, `r`, and `valid` must be valid; `bin_cut` may be null.
pub unsafe extern "C" fn sift_scube_shape_dim_note(
    s: *const SiftScopeShapeC,
    rec: *mut c_char,
    nk: u32,
    r: *const SiftScopeRowsC,
    row: u32,
    valid: *const bool,
    bin_cut: *const [f64; 2],
) {
    // SAFETY: `s` and `r` are valid.
    let (sr, rr) = unsafe { (&*s, &*r) };
    // SAFETY: record pointers follow `sift_rec_*` layout.
    let gm = unsafe { rec_m_mut(rec, nk) };
    let ge = if sr.minmax {
        // SAFETY: `sr.minmax` is true.
        unsafe { rec_ext_mut(sr, rec, nk) }
    } else {
        ptr::null_mut()
    };
    let gb = if sr.dim_bins && mm_any(sr.bin_meas) && !bin_cut.is_null() {
        // SAFETY: `sr.dim_bins` is true.
        unsafe { rec_bins_mut(sr, rec, nk) }
    } else {
        ptr::null_mut()
    };
    // SAFETY: increments row count in record.
    unsafe {
        let cnt = rec_cnt_mut(rec, nk);
        *cnt = (*cnt).wrapping_add(1);
    }
    for m in 0..u32::from(sr.nmeas) {
        let mi = m as usize;
        // SAFETY: `valid` has `nmeas` entries.
        if !unsafe { *valid.add(mi) } {
            continue;
        }
        // SAFETY: `rr.meas[mi]` is non-null when `valid[mi]` is true.
        let v = unsafe { *rr.meas[mi].add(row as usize) };
        // SAFETY: `gm[mi]` is valid.
        let g = unsafe { &mut *gm.add(mi) };
        let first = g.nn == 0;
        g.nn += 1;
        if mm_test(sr.float_meas, m) {
            // SAFETY: float measure uses `sum_f` arm of union.
            unsafe { g.val.sum_f += f64::from_bits(v as u64) };
        } else {
            // SAFETY: integer measure uses `sum` arm of union.
            unsafe {
                let sum = i128_from_a8(g.val.sum).wrapping_add(i128::from(v));
                g.val.sum = i128_to_a8(sum);
            }
        }
        if !ge.is_null() {
            // SAFETY: `ge[mi]` is valid.
            let e = unsafe { &mut *ge.add(mi) };
            ext_add_one2(
                sr,
                m,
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
        if !gb.is_null() && mm_test(sr.bin_meas, m) {
            let bi = shape_bin_ord(sr, m) as usize;
            let bidx = bin_idx(sr, bin_cut, m, v);
            // SAFETY: `bi < shape_nbins(sr)`.
            unsafe { (*gb.add(bi)).bin_n[bidx] += 1 };
        }
    }
}

/// # Safety
/// `s` and `dims` (length `ndims + nrollups`) must be valid.
pub unsafe extern "C" fn sift_scube_dim_init_arr(
    s: *const SiftScopeShapeC,
    dims: *mut SiftScopeDimC,
) {
    // SAFETY: `s` is valid.
    let sr = unsafe { &*s };
    let nd = usize::from(sr.ndims);
    for d in 0..nd {
        // SAFETY: `d < ndims`.
        unsafe { (*dims.add(d)).nk = 1 };
    }
    for r in 0..usize::from(sr.nrollups) {
        // SAFETY: `nd + r < ndims + nrollups`.
        unsafe { (*dims.add(nd + r)).nk = sr.rollup[r].nd };
    }
}

#[inline]
fn dim_bytes_of(s: &SiftScopeShapeC, d: &SiftScopeDimC) -> usize {
    (d.cap as usize) * rec_size(s, u32::from(d.nk)) + (d.ht_cap as usize) * size_of::<u16>()
}

/// FFI entrypoint for `sift_scube_dim_add_row`.
///
/// # Safety
/// `s`, `dims`, `r`, `valid` must be valid; `map`, `bin_cut`, `bytes_io` may be null.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scube_dim_add_row(
    s: *const SiftScopeShapeC,
    dims: *mut SiftScopeDimC,
    r: *const SiftScopeRowsC,
    row: u32,
    valid: *const bool,
    map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
    bytes_io: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s` and `r` are valid.
    let (sr, _rr) = unsafe { (&*s, &*r) };
    let ndims = u32::from(sr.ndims);
    let ndall = ndims + u32::from(sr.nrollups);
    for i in 0..ndall {
        // SAFETY: `i < ndall`.
        let d_ptr = unsafe { dims.add(i as usize) };
        let before = if !bytes_io.is_null() {
            // SAFETY: `d_ptr` is valid.
            dim_bytes_of(sr, unsafe { &*d_ptr })
        } else {
            0
        };
        // SAFETY: folds row into dimension `i`.
        crate::try_status!(unsafe {
            crate::f2a_cube_ffi::cube::ops::dim_note_row_checked(
                s, d_ptr, i, r, row, map, valid, bin_cut, err,
            )
        });
        if !bytes_io.is_null() {
            // SAFETY: `d_ptr` and `bytes_io` are valid.
            let after = dim_bytes_of(sr, unsafe { &*d_ptr });
            // SAFETY: `bytes_io` is valid.
            let bio = unsafe { &mut *bytes_io };
            if after >= before {
                *bio += after - before;
            } else {
                *bio -= (*bio).min(before - after);
            }
        }
    }
    SiftStatus::Ok
}

/// # Safety
/// `a` must be valid.
pub unsafe extern "C" fn sift_scube_drop_dim_bins(a: *mut SiftScopeCubeAccC) {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    let old_sh = ar.shape;
    if !old_sh.dim_bins {
        return;
    }
    let mut new_sh = old_sh;
    new_sh.dim_bins = false;
    let ndims = usize::from(old_sh.ndims);
    let ndall = ndims + usize::from(old_sh.nrollups);
    for i in 0..ndall {
        let d = if i < ndims {
            &mut ar.dim[i]
        } else {
            &mut ar.rollup[i - ndims]
        };
        let old_rsz = rec_size(&old_sh, u32::from(d.nk));
        let new_rsz = rec_size(&new_sh, u32::from(d.nk));
        if old_rsz != new_rsz && d.ngroups > 0 && !d.groups.is_null() {
            // SAFETY: allocates compacted groups buffer.
            let ng = unsafe { palloc((d.ngroups as usize) * new_rsz, false) }.cast::<c_char>();
            for g in 0..(d.ngroups as usize) {
                // SAFETY: copies prefix without bins.
                unsafe {
                    ptr::copy_nonoverlapping(
                        d.groups.add(g * old_rsz).cast::<u8>(),
                        ng.add(g * new_rsz).cast::<u8>(),
                        new_rsz,
                    );
                }
            }
            // SAFETY: frees old buffer.
            unsafe { pfree(d.groups.cast::<c_void>()) };
            d.groups = ng;
            d.cap = d.ngroups;
        }
    }
    ar.shape.dim_bins = false;
}

unsafe fn widen_record(
    from: &SiftScopeShapeC,
    to: &SiftScopeShapeC,
    src: *const c_char,
    dst: *mut c_char,
    nk: u32,
) {
    let head = (nk as usize + 1) * size_of::<i64>();
    let to_sz = rec_size(to, nk);
    // SAFETY: zeroes `dst` and copies header + existing `SiftScopeGroupM` entries.
    unsafe {
        ptr::write_bytes(dst.cast::<u8>(), 0, to_sz);
        ptr::copy_nonoverlapping(
            src.cast::<u8>(),
            dst.cast::<u8>(),
            head + usize::from(from.nmeas) * size_of::<SiftScopeGroupMC>(),
        );
    }
    if from.minmax {
        // SAFETY: copies existing extrema array.
        unsafe {
            ptr::copy_nonoverlapping(
                rec_ext_mut(from, src.cast_mut(), nk).cast::<u8>(),
                rec_ext_mut(to, dst, nk).cast::<u8>(),
                usize::from(from.nmeas) * size_of::<SiftScopeGroupExtC>(),
            );
        }
    }
    let fbins = shape_nbins(from) as usize;
    if fbins > 0 {
        // SAFETY: copies existing bins array.
        unsafe {
            ptr::copy_nonoverlapping(
                rec_bins_mut(from, src.cast_mut(), nk).cast::<u8>(),
                rec_bins_mut(to, dst, nk).cast::<u8>(),
                fbins * size_of::<SiftScopeGroupBinsC>(),
            );
        }
    }
}

pub(crate) unsafe fn scube_widen_inner(
    a: &mut SiftScopeCubeAccC,
    to: &SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let from = a.shape;
    if from.nmeas >= to.nmeas || u32::from(to.nmeas) > SIFT_SCOPE_MEAS_CAP {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope cube widen: invalid measure range",
        );
    }
    let grown = mm_andnot(
        mm_low_bits(u32::from(to.nmeas)),
        mm_low_bits(u32::from(from.nmeas)),
    );
    let mut wide = from;
    wide.nmeas = to.nmeas;
    wide.float_meas = mm_or(wide.float_meas, mm_and(to.float_meas, grown));
    wide.bin_meas = mm_or(wide.bin_meas, mm_and(to.bin_meas, grown));
    let ndims = usize::from(from.ndims);
    let ndall = ndims + usize::from(from.nrollups);
    for i in 0..ndall {
        let d = if i < ndims {
            &mut a.dim[i]
        } else {
            &mut a.rollup[i - ndims]
        };
        if d.groups.is_null() || d.cap == 0 {
            continue;
        }
        let old_rsz = rec_size(&from, u32::from(d.nk));
        let new_rsz = rec_size(&wide, u32::from(d.nk));
        // SAFETY: allocates widened group array.
        let groups = unsafe { palloc((d.cap as usize) * new_rsz, false) }.cast::<c_char>();
        for g in 0..(d.ngroups as usize) {
            // SAFETY: widens record `g`.
            unsafe {
                widen_record(
                    &from,
                    &wide,
                    d.groups.add(g * old_rsz),
                    groups.add(g * new_rsz),
                    u32::from(d.nk),
                );
            }
        }
        // SAFETY: frees old group buffer.
        unsafe { pfree(d.groups.cast::<c_void>()) };
        d.groups = groups;
    }
    if !a.leaf.is_null() && !mm_any(a.null_leaves) {
        let new_bytes = usize::from(wide.nmeas) * size_of::<SiftScopeLeafAggC>();
        // SAFETY: grows `a.leaf`.
        a.leaf = unsafe { repalloc_or_alloc(a.leaf.cast::<c_void>(), new_bytes) }
            .cast::<SiftScopeLeafAggC>();
        for m in u32::from(from.nmeas)..u32::from(wide.nmeas) {
            // SAFETY: initializes newly added leaf.
            unsafe {
                *a.leaf.add(m as usize) = SiftScopeLeafAggC {
                    zflags: leaf_flags(&wide, m),
                    nnull: a.row_count,
                    ..SiftScopeLeafAggC::default()
                };
            }
        }
    } else {
        a.null_leaves = mm_or(a.null_leaves, grown);
    }
    a.shape = wide;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scube_widen`.
///
/// # Safety
/// `a` and `to` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_scube_widen(
    a: *mut SiftScopeCubeAccC,
    to: *const SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` and `to` are valid.
    unsafe { scube_widen_inner(&mut *a, &*to, err) }
}

/// FFI entrypoint for `sift_scube_dim_merge_dims`.
///
/// # Safety
/// `s`, `dst_dims`, and `src` must be valid; `map` and `bytes_io` may be null.
pub unsafe extern "C" fn sift_rs_f2a_scube_dim_merge_dims(
    s: *const SiftScopeShapeC,
    dst_dims: *mut SiftScopeDimC,
    src: *const SiftScopeCubeAccC,
    map: *const SiftScopeDictMapC,
    bytes_io: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s` and `src` are valid.
    let (sr, srcr) = unsafe { (&*s, &*src) };
    if sr.dim_bins && !srcr.shape.dim_bins {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope dim merge: source lacks dim_bins",
        );
    }
    let mut tmp = SiftScopeCubeAccC {
        shape: *sr,
        row_count: 0,
        time_min: 0,
        time_max: 0,
        time_nn: 0,
        time_min_cnt: 0,
        time_max_cnt: 0,
        has_time: false,
        partial: false,
        null_leaves: SiftMeasMaskC::default(),
        leaf: ptr::null_mut(),
        dim: [SiftScopeDimC {
            ngroups: 0,
            cap: 0,
            overflow: false,
            nk: 0,
            unsorted: false,
            ht: ptr::null_mut(),
            ht_cap: 0,
            groups: ptr::null_mut(),
        }; 8],
        rollup: [SiftScopeDimC {
            ngroups: 0,
            cap: 0,
            overflow: false,
            nk: 0,
            unsorted: false,
            ht: ptr::null_mut(),
            ht_cap: 0,
            groups: ptr::null_mut(),
        }; 4],
        dset: [ptr::null_mut(); 4],
    };
    let ndims = u32::from(sr.ndims);
    let ndall = ndims + u32::from(sr.nrollups);
    for i in 0..ndall {
        // SAFETY: `i < ndall`.
        let dd = unsafe { dst_dims.add(i as usize) };
        let sd_ptr: *const SiftScopeDimC = if i < ndims {
            &srcr.dim[i as usize]
        } else {
            &srcr.rollup[(i - ndims) as usize]
        };
        // SAFETY: `dd` and `sd_ptr` are valid.
        let (ddr, sdr) = unsafe { (&*dd, &*sd_ptr) };
        let before = if !bytes_io.is_null() {
            dim_bytes_of(sr, ddr)
        } else {
            0
        };
        let mut remapped = false;
        if !map.is_null() {
            // SAFETY: `map` is valid.
            let mref = unsafe { &*map };
            for j in 0..u32::from(sdr.nk) {
                let comp = if i < ndims {
                    i
                } else {
                    u32::from(sr.rollup[(i - ndims) as usize].dim[j as usize])
                };
                if !mref.map[comp as usize].is_null() {
                    remapped = true;
                }
            }
        }
        if sdr.overflow {
            // SAFETY: marks `dd` overflow.
            unsafe { sift_sdim_overflow(dd) };
        } else if !remapped && sr.dim_bins == srcr.shape.dim_bins {
            if !ddr.overflow {
                // SAFETY: linear merge of sorted dims.
                unsafe {
                    sift_sdim_merge(
                        &tmp,
                        dd,
                        sd_ptr.cast_mut(),
                        crate::f2a_cube_ffi::cube::sift_scube_group_merge,
                    );
                }
            }
        } else {
            let merge_bins = sr.dim_bins && srcr.shape.dim_bins;
            let nk = u32::from(sdr.nk);
            for g in 0..sdr.ngroups {
                // SAFETY: `g < sdr.ngroups`.
                let srec = unsafe { dim_rec(&srcr.shape, sdr, g) };
                let mut key = [0i64; SIFT_SCOPE_RDIMS_CAP];
                for j in 0..nk {
                    let comp = if i < ndims {
                        i
                    } else {
                        u32::from(sr.rollup[(i - ndims) as usize].dim[j as usize])
                    };
                    // SAFETY: `j < nk`.
                    let raw = unsafe { *rec_key(srec).add(j as usize) };
                    match dim_key_checked(map, comp, raw, err) {
                        Ok(v) => key[j as usize] = v,
                        Err(st) => return st,
                    }
                }
                // SAFETY: looks up or creates destination group record.
                let drec = unsafe { sift_sdim_group_for(s, dd, key.as_ptr()) };
                if drec.is_null() {
                    break;
                }
                if merge_bins {
                    // SAFETY: merges full record including bins.
                    unsafe { scube_group_merge_inner(&tmp, drec, srec, nk) };
                } else {
                    tmp.shape.dim_bins = false;
                    // SAFETY: merges record without bins.
                    unsafe { scube_group_merge_inner(&tmp, drec, srec, nk) };
                    tmp.shape.dim_bins = sr.dim_bins;
                }
            }
        }
        if !bytes_io.is_null() {
            // SAFETY: `dd` and `bytes_io` are valid.
            let after = dim_bytes_of(sr, unsafe { &*dd });
            // SAFETY: `bytes_io` is valid.
            let bio = unsafe { &mut *bytes_io };
            if after >= before {
                *bio += after - before;
            } else {
                *bio -= (*bio).min(before - after);
            }
        }
    }
    SiftStatus::Ok
}
