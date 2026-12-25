use super::frames::read_sub_lens;
use super::*;

/// FFI entrypoint for `sift_opt_put_dim_sparse`.
///
/// # Safety
/// `out` and `a` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_opt_put_dim_sparse(
    out: *mut c_void,
    a: *const SiftScopeCubeAccC,
    i: u32,
    wire_bin_meas: SiftMeasMaskC,
    float_bits: bool,
    ext_mode: u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = Vec::new();
    // SAFETY: `a` is valid.
    put_dim_sparse_vec(
        &mut buf,
        unsafe { &*a },
        i,
        wire_bin_meas,
        float_bits,
        ext_mode,
    );
    // SAFETY: appends to `StringInfo`.
    unsafe { si_append(out, &buf, err) }
}

/// # Safety
/// `c`, `mn`, and `mx` must be valid.
pub unsafe extern "C" fn sift_opt_get_extrema(
    c: *mut WireCurC,
    mn: *mut i64,
    mx: *mut i64,
    float_bits: bool,
) {
    // SAFETY: `c` is valid.
    let cr = unsafe { &mut *c };
    if float_bits {
        let mut b1 = [0u8; 8];
        let mut b2 = [0u8; 8];
        cr.get_bytes(&mut b1);
        cr.get_bytes(&mut b2);
        // SAFETY: `mn` and `mx` are valid.
        unsafe {
            *mn = i64::from_ne_bytes(b1);
            *mx = i64::from_ne_bytes(b2);
        }
    } else {
        let v1 = wire_unzig(cr.get_var());
        let v2 = wire_unzig(cr.get_var());
        // SAFETY: `mn` and `mx` are valid.
        unsafe {
            *mn = v1;
            *mx = v2;
        }
    }
}

/// # Safety
/// `c` and `a` must be valid.
pub unsafe extern "C" fn sift_opt_get_dim_head(
    c: *mut WireCurC,
    a: *mut SiftScopeCubeAccC,
    i: u32,
) -> *mut SiftScopeDimC {
    // SAFETY: `c` and `a` are valid.
    let (cr, ar) = unsafe { (&mut *c, &mut *a) };
    let ndims = u32::from(ar.shape.ndims);
    let d_ptr: *mut SiftScopeDimC = if i < ndims {
        &mut ar.dim[i as usize]
    } else {
        &mut ar.rollup[(i - ndims) as usize]
    };
    if i >= ndims {
        let def = &mut ar.shape.rollup[(i - ndims) as usize];
        def.nd = cr.get_u8();
        if def.nd < 1 || usize::from(def.nd) > SIFT_SCOPE_RDIMS_CAP {
            cr.bad = true;
        }
        if cr.bad {
            return ptr::null_mut();
        }
        cr.get_bytes(&mut def.dim[..usize::from(def.nd)]);
        for &dj in &def.dim[..usize::from(def.nd)] {
            if u16::from(dj) >= ar.shape.ndims {
                cr.bad = true;
            }
        }
        // SAFETY: `d_ptr` is valid.
        unsafe { (*d_ptr).nk = def.nd };
    }
    // SAFETY: `d_ptr` is valid.
    let nk = unsafe { u32::from((*d_ptr).nk) };
    let ng = cr.get_var();
    let ovf = cr.get_u8() != 0;
    // SAFETY: `d_ptr` is valid.
    unsafe { (*d_ptr).overflow = ovf };
    // SAFETY: `d_ptr` is valid.
    if cr.bad || ng > u64::from(unsafe { sift_dim_limit(d_ptr) }) {
        cr.bad = true;
        return ptr::null_mut();
    }
    if ng > 0 {
        // SAFETY: allocates `ng` zeroed group records.
        unsafe { sift_dim_size(a, d_ptr, ng as u32) };
    }
    // SAFETY: `a` and `d_ptr` are valid.
    let (sh, dref) = unsafe { (&(*a).shape, &*d_ptr) };
    for g in 0..(ng as u32) {
        // SAFETY: `g < ng`.
        let k = unsafe { dim_rec(sh, dref, g) }.cast::<i64>();
        let prev = if g == 0 {
            ptr::null()
        } else {
            // SAFETY: `g - 1 < ng`.
            unsafe { dim_rec(sh, dref, g - 1) }.cast::<i64>()
        };
        for j in 0..(nk as usize) {
            let v = cr.get_var();
            let val = if nk == 1 {
                if prev.is_null() {
                    wire_unzig(v)
                } else {
                    // SAFETY: `j < nk`.
                    (unsafe { *prev.add(j) } as u64).wrapping_add(v) as i64
                }
            } else {
                let pv = if prev.is_null() {
                    0u64
                } else {
                    // SAFETY: `j < nk`.
                    unsafe { *prev.add(j) as u64 }
                };
                pv.wrapping_add(wire_unzig(v) as u64) as i64
            };
            // SAFETY: `j < nk`.
            unsafe { *k.add(j) = val };
        }
    }
    for g in 0..(ng as u32) {
        let cnt = cr.get_var();
        // SAFETY: `g < ng`.
        unsafe { *rec_cnt_mut(dim_rec(sh, dref, g), nk) = cnt };
    }
    d_ptr
}

/// # Safety
/// `c`, `a`, and `d` must be valid.
pub unsafe extern "C" fn sift_opt_get_dim_meas_tail(
    c: *mut WireCurC,
    a: *mut SiftScopeCubeAccC,
    d: *mut SiftScopeDimC,
    m: u32,
    wire_dim_bins: bool,
    float_bits: bool,
    ext_mode: u8,
) {
    // SAFETY: `c`, `a`, `d` are valid.
    let (cr, ar, dr) = unsafe { (&mut *c, &*a, &*d) };
    let nk = u32::from(dr.nk);
    let mi = m as usize;
    let is_flt = mm_test(ar.shape.float_meas, m);
    for g in 0..dr.ngroups {
        if cr.bad {
            break;
        }
        // SAFETY: `g < dr.ngroups` and `mi < nmeas`.
        let gm = unsafe { &mut *rec_m_mut(dim_rec(&ar.shape, dr, g), nk).add(mi) };
        if gm.nn == 0 {
            continue;
        }
        if is_flt {
            let mut b = [0u8; 8];
            cr.get_bytes(&mut b);
            gm.val.sum_f = f64::from_ne_bytes(b);
        } else {
            gm.val.sum = i128_to_a8(wire_unzig128(cr.get_var128()));
        }
    }
    if ar.shape.minmax {
        for g in 0..dr.ngroups {
            if cr.bad {
                break;
            }
            // SAFETY: `g < dr.ngroups`.
            let rec = unsafe { dim_rec(&ar.shape, dr, g) };
            // SAFETY: `mi < nmeas`.
            if unsafe { (*rec_m_mut(rec, nk).add(mi)).nn } == 0 {
                continue;
            }
            // SAFETY: `ar.shape.minmax` is true.
            let ext = unsafe { &mut *rec_ext_mut(&ar.shape, rec, nk).add(mi) };
            // SAFETY: reads extrema pair.
            unsafe { sift_opt_get_extrema(cr, &mut ext.min, &mut ext.max, float_bits && is_flt) };
        }
        if (ext_mode & SIFT_EXT_WIRE_COUNTS) != 0 && !cr.bad {
            get_dim_ext_counts(cr, ar, dr, m);
        }
        if (ext_mode & SIFT_EXT_WIRE_TOP2) != 0 && !cr.bad {
            get_dim_ext_top2(cr, ar, dr, m);
        }
    }
    if wire_dim_bins && mm_test(ar.shape.bin_meas, m) {
        let ord = shape_bin_ord(&ar.shape, m) as usize;
        for b in 0..5 {
            if cr.bad {
                break;
            }
            for g in 0..dr.ngroups {
                if cr.bad {
                    break;
                }
                // SAFETY: `g < dr.ngroups`.
                let rec = unsafe { dim_rec(&ar.shape, dr, g) };
                // SAFETY: `mi < nmeas`.
                let nn = unsafe { (*rec_m_mut(rec, nk).add(mi)).nn };
                if nn == 0 {
                    continue;
                }
                let v = cr.get_var();
                if v > nn {
                    cr.bad = true;
                }
                if ar.shape.dim_bins {
                    // SAFETY: `ord < shape_nbins`.
                    unsafe { (*rec_bins_mut(&ar.shape, rec, nk).add(ord)).bin_n[b] = v };
                }
            }
        }
    }
}

/// # Safety
/// `c` and `a` must be valid.
pub unsafe extern "C" fn sift_opt_get_dim_sparse(
    c: *mut WireCurC,
    a: *mut SiftScopeCubeAccC,
    i: u32,
    wire_dim_bins: bool,
    float_bits: bool,
    ext_mode: u8,
) {
    // SAFETY: reads dim header.
    let d = unsafe { sift_opt_get_dim_head(c, a, i) };
    if d.is_null() {
        return;
    }
    // SAFETY: `c`, `a`, `d` are valid.
    let (cr, ar, dr) = unsafe { (&mut *c, &*a, &*d) };
    let nk = u32::from(dr.nk);
    let mask_bytes = (dr.ngroups as usize).div_ceil(8);
    let mut nn_bits = vec![0u8; mask_bytes];
    for m in 0..u32::from(ar.shape.nmeas) {
        if cr.bad {
            break;
        }
        let mode = cr.get_u8();
        if cr.bad || mode > 2 {
            cr.bad = true;
            return;
        }
        if mode == 0 {
            continue;
        }
        if mode == 2 {
            cr.get_bytes(&mut nn_bits);
        }
        for g in 0..dr.ngroups {
            if cr.bad {
                break;
            }
            let has = mode == 1 || ((nn_bits[(g >> 3) as usize] >> (g & 7)) & 1) != 0;
            if !has {
                continue;
            }
            // SAFETY: `g < dr.ngroups`.
            let rec = unsafe { dim_rec(&ar.shape, dr, g) };
            // SAFETY: reads group row count.
            let cnt = unsafe { *rec_cnt_mut(rec, nk) };
            let nn = cr.get_var().wrapping_add(1);
            if nn == 0 || nn > cnt {
                cr.bad = true;
            }
            // SAFETY: `m < nmeas`.
            unsafe { (*rec_m_mut(rec, nk).add(m as usize)).nn = nn };
        }
        // SAFETY: reads measure tail.
        unsafe { sift_opt_get_dim_meas_tail(cr, a, d, m, wire_dim_bins, float_bits, ext_mode) };
    }
}

pub(crate) fn put_group_frame_vec(
    out: &mut Vec<u8>,
    a: &SiftScopeCubeAccC,
    present_mask: u16,
    wire_bin_meas: SiftMeasMaskC,
    ext_mode: u8,
) {
    let n = usize::from(a.shape.ndims) + usize::from(a.shape.nrollups);
    put_pod(out, &present_mask);
    put_mm(out, wire_bin_meas, u32::from(a.shape.nmeas));
    sift_f2_cube::opt_frames::encode_masked_subframes(out, n, u64::from(present_mask), |sub, i| {
        put_dim_sparse_vec(sub, a, i as u32, wire_bin_meas, true, ext_mode)
    });
}

/// FFI entrypoint for `sift_opt_put_group_frame`.
///
/// # Safety
/// `out` and `a` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_opt_put_group_frame(
    out: *mut c_void,
    a: *const SiftScopeCubeAccC,
    present_mask: u16,
    wire_bin_meas: SiftMeasMaskC,
    ext_mode: u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = Vec::new();
    // SAFETY: `a` is valid.
    put_group_frame_vec(
        &mut buf,
        unsafe { &*a },
        present_mask,
        wire_bin_meas,
        ext_mode,
    );
    // SAFETY: appends to `StringInfo`.
    unsafe { si_append(out, &buf, err) }
}

/// # Safety
/// `p` (for `len` bytes) and `a` must be valid.
pub unsafe extern "C" fn sift_opt_get_group_frame(
    p: *const c_char,
    len: u32,
    a: *mut SiftScopeCubeAccC,
    expect_mask: u16,
    want_mask: u16,
    want_dim_bins: bool,
    ext_mode: u8,
) -> bool {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    let n = u32::from(ar.shape.ndims) + u32::from(ar.shape.nrollups);
    let mut c = WireCurC::from_raw(p, len as usize);
    let mut mb = [0u8; 2];
    c.get_bytes(&mut mb);
    let mask = u16::from_ne_bytes(mb);
    let wire_bin_meas = c.get_mm(u32::from(ar.shape.nmeas));
    if c.bad || mask != expect_mask || (n < 16 && (mask >> n) != 0) {
        return false;
    }
    if mm_any(mm_andnot(wire_bin_meas, ar.shape.bin_meas)) {
        return false;
    }
    ar.shape.dim_bins = mm_any(wire_bin_meas) && want_dim_bins && mm_any(ar.shape.bin_meas);
    let mut sub_len = [0u64; SIFT_SCOPE_DIMS_CAP + SIFT_SCOPE_ROLLUPS_CAP];
    if !read_sub_lens(&mut c, mask, n, &mut sub_len) {
        return false;
    }
    let has_wbm = mm_any(wire_bin_meas);
    frames::for_each_masked_subframe(&mut c, mask, want_mask, n, &sub_len, |i, sub| {
        // SAFETY: decodes sparse dim/rollup `i`.
        unsafe { sift_opt_get_dim_sparse(sub, a, i, has_wbm, true, ext_mode) };
        true
    })
}

pub(crate) unsafe fn opt_rebind_cube_vec(
    out: &mut Vec<u8>,
    src: *const c_void,
    sec: *const c_void,
    off: u64,
    len: u32,
    dst_opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut h = SiftScopeCubeHeaderC::default();
    let mut hlen = 0u32;
    // SAFETY: reads cube header.
    let hdr_ok = match unsafe { scube_read_header_inner(sec, off, len, &mut h, &mut hlen, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if !hdr_ok {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope opt rebind: truncated or invalid cube",
        );
    }
    // SAFETY: views section bytes.
    let (owned, bytes) =
        match unsafe { crate::f2a_cube_ffi::bytes_view(sec, off, u64::from(len), err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    let mut status = SiftStatus::Ok;
    let all_need = crate::f2a_cube_ffi::delta::need_all_mask();
    if (h.flags & (SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)) == 0 {
        if dst_opt.is_null() {
            // SAFETY: `bytes` spans `len` bytes.
            let sl = unsafe { slice::from_raw_parts(bytes.cast::<u8>(), len as usize) };
            out.extend_from_slice(sl);
        } else {
            let mut c = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            // SAFETY: reads inline cube.
            match unsafe { scube_read_ext_inner(src, sec, off, len, all_need, c.as_mut_ptr(), err) }
            {
                Ok(true) => {
                    // SAFETY: `c` was initialized.
                    let mut c = unsafe { c.assume_init() };
                    // SAFETY: re-encodes with `dst_opt`.
                    status = unsafe {
                        scube_write_ex_vec(out, &c, dst_opt, SIFT_EXT_TOP2_MIN_ROWS, err)
                    };
                    // SAFETY: frees `c`.
                    unsafe { sift_scube_free(&mut c) };
                }
                Ok(false) => {
                    status = set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "scope opt rebind: damaged inline cube",
                    );
                }
                Err(e) => status = e,
            }
        }
    } else if dst_opt.is_null() {
        let mut c = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();
        // SAFETY: reads external cube.
        match unsafe { scube_read_ext_inner(src, sec, off, len, all_need, c.as_mut_ptr(), err) } {
            Ok(true) => {
                // SAFETY: `c` was initialized.
                let mut c = unsafe { c.assume_init() };
                // SAFETY: writes inline cube.
                status = unsafe { scube_write_ex_vec(out, &c, ptr::null_mut(), 2, err) };
                // SAFETY: frees `c`.
                unsafe { sift_scube_free(&mut c) };
            }
            Ok(false) => {
                status = set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope opt rebind: damaged external cube",
                );
            }
            Err(e) => status = e,
        }
    } else {
        let mut src_ext = false;
        if !src.is_null() {
            let mut ds: *const SiftScopeSectionC = ptr::null();
            let mut gs: *const SiftScopeSectionC = ptr::null();
            let mut od: *const SiftScopeSectionC = ptr::null();
            let mut c0: *mut SiftOptStreamCacheC = ptr::null_mut();
            let mut c1: *mut SiftOptStreamCacheC = ptr::null_mut();
            // SAFETY: queries optional stream lengths.
            unsafe {
                sift_f2a_meta_opt_info(src, &mut ds, &mut gs, &mut od, &mut c0, &mut c1);
                src_ext = (*ds).len > 0 || (*gs).len > 0;
            }
        }
        let body_end = hlen + h.comp_len;
        if !src_ext || body_end > len {
            status = set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope opt rebind: invalid external cube framing",
            );
        } else {
            // SAFETY: `body_end <= len`; decodes external dset/group tail references.
            if let Some((dmask, gmask, dord, gord)) = unsafe {
                crate::f2a_cube_ffi::cubewire::read::decode_ext_tail(
                    bytes.add(body_end as usize),
                    len - body_end,
                    h.flags,
                )
            } {
                // SAFETY: `bytes` spans `body_end` bytes.
                let body = unsafe { slice::from_raw_parts(bytes.cast::<u8>(), body_end as usize) };
                out.extend_from_slice(body);
                put_u8(out, dmask);
                out.extend_from_slice(&gmask.to_ne_bytes());
                // SAFETY: `dst_opt` is non-null.
                let dopt = unsafe { &mut *dst_opt };
                if (h.flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0 && dmask != 0 {
                    // SAFETY: rebinds external dset frame into `dopt.dset`.
                    status = unsafe {
                        rebind_one_opt_frame(
                            src,
                            SIFT_OPT_STREAM_MAGIC_DSET,
                            dord as u32,
                            true,
                            &mut dopt.dset,
                            out,
                            "scope opt rebind: missing dset frame",
                            err,
                        )
                    };
                }
                if status.is_ok() && (h.flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0 && gmask != 0 {
                    // SAFETY: rebinds external group frame into `dopt.group`.
                    status = unsafe {
                        rebind_one_opt_frame(
                            src,
                            SIFT_OPT_STREAM_MAGIC_GROUP,
                            gord as u32,
                            false,
                            &mut dopt.group,
                            out,
                            "scope opt rebind: missing group frame",
                            err,
                        )
                    };
                }
            } else {
                status = set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope opt rebind: malformed external reference",
                );
            }
        }
    }
    if !owned.is_null() {
        // SAFETY: frees view buffer.
        unsafe { pfree(owned.cast::<c_void>()) };
    }
    status
}

#[allow(clippy::too_many_arguments)]
unsafe fn rebind_one_opt_frame(
    src: *const c_void,
    magic: u32,
    ord: u32,
    is_dset: bool,
    dst_stream: &mut SiftOptStreamWriterC,
    out: &mut Vec<u8>,
    missing_msg: &str,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut fbuf: *mut c_char = ptr::null_mut();
    let mut flen = 0u32;
    // SAFETY: reads frame from `src`.
    match unsafe {
        opt_stream_read_frame_inner(src, magic, ord, is_dset, false, &mut fbuf, &mut flen, err)
    } {
        Ok(true) => {
            let fsl = if flen == 0 {
                &[][..]
            } else {
                // SAFETY: `fbuf` spans `flen` bytes.
                unsafe { slice::from_raw_parts(fbuf.cast::<u8>(), flen as usize) }
            };
            // SAFETY: appends frame to `dst_stream`.
            let app = unsafe { opt_stream_append_inner(dst_stream, fsl, err) };
            // SAFETY: frees frame buffer.
            unsafe { pfree(fbuf.cast::<c_void>()) };
            match app {
                Ok(new_ord) => {
                    put_var(out, u64::from(new_ord));
                    SiftStatus::Ok
                }
                Err(e) => e,
            }
        }
        Ok(false) => set_err(err, SiftStatus::ErrInvariant, missing_msg),
        Err(e) => e,
    }
}

/// FFI entrypoint for `sift_opt_rebind_cube`.
///
/// # Safety
/// `out` and `sec` must be valid; `src` and `dst_opt` may be null.
pub unsafe extern "C" fn sift_rs_f2a_opt_rebind_cube(
    out: *mut c_void,
    src: *const c_void,
    sec: *const c_void,
    off: u64,
    len: u32,
    dst_opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = Vec::new();
    // SAFETY: rebinds cube bytes into `buf`.
    crate::try_status!(unsafe { opt_rebind_cube_vec(&mut buf, src, sec, off, len, dst_opt, err) });
    // SAFETY: appends to `StringInfo`.
    unsafe { si_append(out, &buf, err) }
}

/// FFI entrypoint for `sift_opt_rebind_months`.
///
/// # Safety
/// `sec`, `blk`, and `mdir_rel_out` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_opt_rebind_months(
    src: *const c_void,
    sec: *const c_void,
    dir_abs: u64,
    nmonths: u32,
    cbase: u64,
    orig_all_abs: u64,
    orig_all_len: u32,
    new_all_rel: u32,
    new_all_len: u32,
    opt: *mut SiftOptWritersC,
    blk: *mut c_void,
    mdir_rel_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cells = vec![SiftScopeMonthCellC::default(); nmonths as usize];
    if nmonths > 0 {
        // SAFETY: reads month directory cells via `SIFT_HOST_TRY`.
        crate::try_status!(unsafe {
            sift_f2a_bytes_read(
                sec,
                dir_abs,
                u64::from(nmonths) * (size_of::<SiftScopeMonthCellC>() as u64),
                cells.as_mut_ptr().cast::<c_void>(),
                err,
            )
        });
    }
    // SAFETY: reads current `StringInfo` length.
    let mut cur_len = unsafe { crate::c_host::sift_host_stringinfo_len(blk) } as u32;
    let mut out_buf = Vec::new();
    for cell in &mut cells {
        if cell.cube_len == orig_all_len
            && orig_all_len > 0
            && cbase + u64::from(cell.cube_off) == orig_all_abs
        {
            cell.cube_off = new_all_rel;
            cell.cube_len = new_all_len;
            continue;
        }
        let cat = cur_len;
        let before = out_buf.len();
        if cell.cube_len > 0 {
            // SAFETY: rebinds month cube.
            crate::try_status!(unsafe {
                opt_rebind_cube_vec(
                    &mut out_buf,
                    src,
                    sec,
                    cbase + u64::from(cell.cube_off),
                    cell.cube_len,
                    opt,
                    err,
                )
            });
        }
        let wrote = (out_buf.len() - before) as u32;
        cell.cube_off = cat;
        cell.cube_len = wrote;
        cur_len += wrote;
    }
    let mdir_rel = cur_len;
    if !cells.is_empty() {
        // SAFETY: `cells` is plain POD array.
        let cbytes = unsafe {
            slice::from_raw_parts(
                cells.as_ptr().cast::<u8>(),
                cells.len() * size_of::<SiftScopeMonthCellC>(),
            )
        };
        out_buf.extend_from_slice(cbytes);
    }
    // SAFETY: appends to `blk`.
    let st = unsafe { si_append(blk, &out_buf, err) };
    if st.is_ok() {
        // SAFETY: `mdir_rel_out` is valid.
        unsafe { *mdir_rel_out = mdir_rel };
    }
    st
}
