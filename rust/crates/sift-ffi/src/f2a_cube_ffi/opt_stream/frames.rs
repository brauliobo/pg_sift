use super::*;

pub(crate) unsafe fn opt_stream_read_frame_inner(
    m: *const c_void,
    expect_magic: u32,
    ordinal: u32,
    is_dset: bool,
    count_stats: bool,
    buf_out: *mut *mut c_char,
    len_out: *mut u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if m.is_null() {
        return Ok(false);
    }
    // SAFETY: queries optional stream sections and caches from `m`.
    let MetaOptInfo {
        dset_sec,
        group_sec,
        opt_dir,
        cache0,
        cache1,
    } = unsafe { meta_opt_info(m) };
    let sec = if is_dset { dset_sec } else { group_sec };
    // SAFETY: `opt_dir` is valid.
    let use_dir = unsafe { (*opt_dir).len } > 0;
    let dir_sec = if use_dir { opt_dir } else { sec };
    // SAFETY: `cache0`/`cache1` are valid.
    let cache = unsafe { &mut *(if is_dset { cache0 } else { cache1 }) };
    if !cache.ft_valid {
        let ok = if use_dir {
            let mut r = false;
            // SAFETY: reads v2 directory footer.
            let st = unsafe {
                sift_f2a_opt_dir_read_footer(
                    dir_sec.cast::<c_void>(),
                    expect_magic,
                    &mut cache.ft,
                    &mut r,
                    err,
                )
            };
            if !st.is_ok() {
                return Err(st);
            }
            r
        } else {
            // SAFETY: reads v1 footer.
            unsafe { opt_read_footer(sec, expect_magic, &mut cache.ft, err)? }
        };
        if !ok {
            return Ok(false);
        }
        cache.ft_valid = true;
        cache.block_valid = false;
    }
    if cache.ft.magic != expect_magic || ordinal >= cache.ft.nframes {
        return Ok(false);
    }
    let pay_lim = if use_dir {
        // SAFETY: `sec` is valid.
        unsafe { (*sec).len }
    } else {
        cache.ft.restarts_off
    };
    let block = ordinal / SIFT_OPT_STREAM_RESTART;
    let in_block = (ordinal % SIFT_OPT_STREAM_RESTART) as usize;
    if !cache.block_valid || cache.block != block {
        let cnt = SIFT_OPT_STREAM_RESTART.min(cache.ft.nframes - block * SIFT_OPT_STREAM_RESTART);
        // SAFETY: reads block start offset.
        let st = unsafe {
            sift_f2a_bytes_read(
                dir_sec.cast::<c_void>(),
                cache.ft.restarts_off + u64::from(block) * 8,
                8,
                ptr::from_mut(&mut cache.block_off).cast::<c_void>(),
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        // SAFETY: reads block frame lengths.
        let st = unsafe {
            sift_f2a_bytes_read(
                dir_sec.cast::<c_void>(),
                cache.ft.lengths_off + u64::from(block) * u64::from(SIFT_OPT_STREAM_RESTART) * 4,
                u64::from(cnt) * 4,
                cache.lens.as_mut_ptr().cast::<c_void>(),
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        cache.block = block;
        cache.block_valid = true;
    }
    let mut off = cache.block_off;
    for &l in &cache.lens[..in_block] {
        if off > pay_lim || u64::from(l) > pay_lim - off {
            return Ok(false);
        }
        off += u64::from(l);
    }
    let flen = cache.lens[in_block];
    if off > pay_lim || u64::from(flen) > pay_lim - off {
        return Ok(false);
    }
    // SAFETY: allocates frame buffer in `CurrentMemoryContext`.
    let buf = unsafe { palloc(flen.max(1) as usize, false) };
    if flen > 0 {
        // SAFETY: reads frame payload.
        let st = unsafe {
            sift_f2a_bytes_read(
                sec.cast::<c_void>(),
                off,
                u64::from(flen),
                buf.cast::<c_void>(),
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees buffer on error.
            unsafe { pfree(buf.cast::<c_void>()) };
            return Err(st);
        }
    }
    #[cfg(feature = "testing")]
    if count_stats {
        // SAFETY: single-threaded PG backend stats counter.
        unsafe {
            let st = sift_f2_scope_opt_stats.as_ptr();
            if is_dset {
                (*st).dset_stream_reads += 1;
                (*st).dset_stream_bytes += i64::from(flen);
            } else {
                (*st).lazy_group_reads += 1;
                (*st).lazy_group_bytes += i64::from(flen);
            }
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = count_stats;

    // SAFETY: writes outputs.
    unsafe {
        *buf_out = buf.cast::<c_char>();
        *len_out = flen;
    }
    Ok(true)
}

/// FFI entrypoint for `sift_opt_stream_read_frame`.
///
/// # Safety
/// Output pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_opt_stream_read_frame(
    m: *const c_void,
    expect_magic: u32,
    ordinal: u32,
    is_dset: bool,
    count_stats: bool,
    buf_out: *mut *mut c_char,
    len_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `opt_stream_read_frame_inner`.
    match unsafe {
        opt_stream_read_frame_inner(
            m,
            expect_magic,
            ordinal,
            is_dset,
            count_stats,
            buf_out,
            len_out,
            err,
        )
    } {
        Ok(ok) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// FFI entrypoint for `sift_opt_stream_verify`.
///
/// # Safety
/// `sec` and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_opt_stream_verify(
    sec: *const SiftScopeSectionC,
    expect_magic: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sec` is valid.
    if unsafe { (*sec).len } == 0 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    let mut ft = SiftScopeOptStreamFooterC::default();
    // SAFETY: reads footer.
    let ok = match unsafe { opt_read_footer(sec, expect_magic, &mut ft, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if !ok {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let mut off = 0u64;
    let mut vok = false;
    // SAFETY: verifies restart/length ranges via `SIFT_HOST_TRY`.
    crate::try_status!(unsafe {
        sift_f2a_opt_stream_verify_ranges(
            sec.cast::<c_void>(),
            &ft,
            ft.restarts_off,
            &mut off,
            &mut vok,
            err,
        )
    });
    // SAFETY: `ok_out` is valid.
    unsafe {
        *ok_out = vok && off <= ft.restarts_off && (ft.restarts_off - off) < MAXIMUM_ALIGNOF;
    }
    SiftStatus::Ok
}

/// # Safety
/// `a` must be valid.
pub unsafe extern "C" fn sift_opt_dset_present_mask(a: *const SiftScopeCubeAccC) -> u8 {
    // SAFETY: `a` is valid.
    let ar = unsafe { &*a };
    let mut mask = 0u8;
    for d in 0..usize::from(ar.shape.ndsets) {
        let ds = ar.dset[d];
        if !ds.is_null() {
            // SAFETY: `ds` is non-null.
            let (ovf, n) = unsafe { ((*ds).overflow, (*ds).n) };
            if ovf || n > 0 {
                mask |= 1u8 << d;
            }
        }
    }
    mask
}

/// # Safety
/// `a` must be valid.
pub unsafe extern "C" fn sift_opt_group_present_mask(a: *const SiftScopeCubeAccC) -> u16 {
    // SAFETY: `a` is valid.
    let ar = unsafe { &*a };
    let mut mask = 0u16;
    let ndims = usize::from(ar.shape.ndims);
    let n = ndims + usize::from(ar.shape.nrollups);
    for i in 0..n {
        let d = if i < ndims {
            &ar.dim[i]
        } else {
            &ar.rollup[i - ndims]
        };
        if d.ngroups > 0 || d.overflow {
            mask |= 1u16 << i;
        }
    }
    mask
}

pub(crate) fn put_one_dset_vec(out: &mut Vec<u8>, a: &SiftScopeCubeAccC, d: u32) {
    let ds = a.dset[d as usize];
    if !ds.is_null() {
        // SAFETY: `ds` is non-null.
        if unsafe { (*ds).overflow } {
            put_var(out, u64::MAX);
            return;
        }
    }
    let mut n = 0u32;
    // SAFETY: normalizes and reads distinct ids.
    let ids = unsafe { sift_scube_dset_ids(a, d, &mut n) };
    put_var(out, u64::from(n));
    for i in 0..(n as usize) {
        // SAFETY: `i < n`.
        let v = unsafe { *ids.add(i) };
        let enc = if i == 0 {
            wire_zig(v)
        } else {
            // SAFETY: `i - 1 < n`.
            let prev = unsafe { *ids.add(i - 1) };
            (v as u64).wrapping_sub(prev as u64)
        };
        put_var(out, enc);
    }
}

/// FFI entrypoint for `sift_opt_put_one_dset`.
///
/// # Safety
/// `out` and `a` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_opt_put_one_dset(
    out: *mut c_void,
    a: *const SiftScopeCubeAccC,
    d: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = Vec::new();
    // SAFETY: `a` is valid.
    put_one_dset_vec(&mut buf, unsafe { &*a }, d);
    // SAFETY: appends to `StringInfo`.
    unsafe { si_append(out, &buf, err) }
}

pub(crate) fn put_dset_frame_vec(out: &mut Vec<u8>, a: &SiftScopeCubeAccC, present_mask: u8) {
    put_u8(out, present_mask);
    sift_f2_cube::opt_frames::encode_masked_subframes(
        out,
        usize::from(a.shape.ndsets),
        u64::from(present_mask),
        |sub, d| put_one_dset_vec(sub, a, d as u32),
    );
}

/// FFI entrypoint for `sift_opt_put_dset_frame`.
///
/// # Safety
/// `out` and `a` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_opt_put_dset_frame(
    out: *mut c_void,
    a: *const SiftScopeCubeAccC,
    present_mask: u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = Vec::new();
    // SAFETY: `a` is valid.
    put_dset_frame_vec(&mut buf, unsafe { &*a }, present_mask);
    // SAFETY: appends to `StringInfo`.
    unsafe { si_append(out, &buf, err) }
}

/// # Safety
/// `c` and `a` must be valid.
pub unsafe extern "C" fn sift_opt_get_one_dset(
    c: *mut WireCurC,
    a: *mut SiftScopeCubeAccC,
    d: u32,
    signed64: bool,
) -> bool {
    // SAFETY: `c` is valid.
    let cr = unsafe { &mut *c };
    let n = cr.get_var();
    if cr.bad {
        return false;
    }
    if n == u64::MAX {
        // SAFETY: marks distinct set overflow.
        unsafe { sift_scube_dset_append(a, d, ptr::null(), 1) };
        return true;
    }
    if n > u64::from(SIFT_SCOPE_DSET_CAP) || n > cr.avail() as u64 {
        return false;
    }
    let mut ids = Vec::with_capacity(n as usize);
    let mut prev = 0i64;
    for i in 0..n {
        let v = cr.get_var();
        if cr.bad || (i > 0 && v == 0) {
            return false;
        }
        if signed64 {
            let next = if i == 0 {
                wire_unzig(v)
            } else {
                (prev as u64).wrapping_add(v) as i64
            };
            if i > 0 && next <= prev {
                return false;
            }
            prev = next;
            ids.push(next);
        } else {
            let next = if i == 0 {
                v
            } else {
                (prev as u64).wrapping_add(v)
            };
            if next > u64::from(u32::MAX) {
                return false;
            }
            prev = next as i64;
            ids.push(prev);
        }
    }
    // SAFETY: appends decoded ids into distinct set `d`.
    unsafe { sift_scube_dset_append(a, d, ids.as_ptr(), n as u32) };
    true
}

pub(super) fn read_sub_lens(c: &mut WireCurC, mask: u16, n: u32, sub_len: &mut [u64]) -> bool {
    let mut nsub = 0usize;
    for i in 0..n {
        if ((mask >> i) & 1) != 0 {
            if nsub >= sub_len.len() {
                return false;
            }
            sub_len[nsub] = c.get_var();
            nsub += 1;
        }
    }
    !c.bad
}

pub(super) fn slice_sub_frame(c: &mut WireCurC, sl: u64, sub: &mut WireCurC) -> bool {
    if sl > c.avail() as u64 {
        return false;
    }
    *sub = WireCurC::from_raw(c.p, sl as usize);
    // SAFETY: `sl <= c.avail()`.
    c.p = unsafe { c.p.add(sl as usize) };
    true
}

/// # Safety
/// `p` (for `len` bytes) and `a` must be valid.
pub unsafe extern "C" fn sift_opt_get_dset_frame(
    p: *const c_char,
    len: u32,
    a: *mut SiftScopeCubeAccC,
    expect_mask: u8,
    want_mask: u8,
) -> bool {
    // SAFETY: `a` is valid.
    let ndsets = unsafe { u32::from((*a).shape.ndsets) };
    let mut c = WireCurC::from_raw(p, len as usize);
    let mask = c.get_u8();
    if c.bad || mask != expect_mask || (mask >> ndsets) != 0 {
        return false;
    }
    let mut sub_len = [0u64; SIFT_SCOPE_DSETS_CAP];
    if !read_sub_lens(&mut c, u16::from(mask), ndsets, &mut sub_len) {
        return false;
    }
    for_each_masked_subframe(
        &mut c,
        u16::from(mask),
        u16::from(want_mask),
        ndsets,
        &sub_len,
        |d, sub| {
            // SAFETY: decodes distinct set `d`.
            unsafe { sift_opt_get_one_dset(sub, a, d, true) }
        },
    )
}

pub(super) fn for_each_masked_subframe(
    c: &mut WireCurC,
    mask: u16,
    want_mask: u16,
    n: u32,
    sub_len: &[u64],
    mut on_wanted: impl FnMut(u32, &mut WireCurC) -> bool,
) -> bool {
    let mut si = 0usize;
    for i in 0..n {
        if ((mask >> i) & 1) == 0 {
            continue;
        }
        let mut sub = WireCurC::from_raw(ptr::null(), 0);
        if !slice_sub_frame(c, sub_len[si], &mut sub) {
            return false;
        }
        si += 1;
        if ((want_mask >> i) & 1) != 0 && (!on_wanted(i, &mut sub) || sub.bad || sub.p != sub.end) {
            return false;
        }
    }
    !c.bad && c.p == c.end
}

pub(crate) fn put_dim_sparse_vec(
    out: &mut Vec<u8>,
    a: &SiftScopeCubeAccC,
    i: u32,
    wire_bin_meas: SiftMeasMaskC,
    float_bits: bool,
    ext_mode: u8,
) {
    let ndims = u32::from(a.shape.ndims);
    let d_ptr: *const SiftScopeDimC = if i < ndims {
        &a.dim[i as usize]
    } else {
        &a.rollup[(i - ndims) as usize]
    };
    // SAFETY: lazy sort of dim/rollup before serialization.
    unsafe { sift_sdim_sort(&a.shape, d_ptr.cast_mut()) };
    // SAFETY: `d_ptr` is valid.
    let d = unsafe { &*d_ptr };
    let nk = u32::from(d.nk);
    let ng = d.ngroups;
    let mask_bytes = (ng as usize).div_ceil(8);
    let mut nn_bits = vec![0u8; mask_bytes];

    if i >= ndims {
        let def = &a.shape.rollup[(i - ndims) as usize];
        put_u8(out, def.nd);
        out.extend_from_slice(&def.dim[..usize::from(def.nd)]);
    }
    put_var(out, u64::from(ng));
    put_u8(out, u8::from(d.overflow));
    for g in 0..ng {
        // SAFETY: `g < ng`.
        let k = rec_key(unsafe { dim_rec(&a.shape, d, g) });
        let prev = if g == 0 {
            ptr::null()
        } else {
            // SAFETY: `g - 1 < ng`.
            rec_key(unsafe { dim_rec(&a.shape, d, g - 1) })
        };
        for j in 0..(nk as usize) {
            // SAFETY: `j < nk`.
            let kv = unsafe { *k.add(j) };
            let enc = if nk == 1 {
                if prev.is_null() {
                    wire_zig(kv)
                } else {
                    // SAFETY: `j < nk`.
                    let pv = unsafe { *prev.add(j) };
                    (kv as u64).wrapping_sub(pv as u64)
                }
            } else {
                let pv = if prev.is_null() {
                    0u64
                } else {
                    // SAFETY: `j < nk`.
                    unsafe { *prev.add(j) as u64 }
                };
                wire_zig((kv as u64).wrapping_sub(pv) as i64)
            };
            put_var(out, enc);
        }
    }
    for g in 0..ng {
        // SAFETY: `g < ng`.
        let cnt = unsafe { *rec_cnt_mut(dim_rec(&a.shape, d, g), nk) };
        put_var(out, cnt);
    }
    for m in 0..u32::from(a.shape.nmeas) {
        let mi = m as usize;
        let mut nn_cnt = 0u32;
        nn_bits.fill(0);
        for g in 0..ng {
            // SAFETY: `g < ng` and `mi < nmeas`.
            let nn = unsafe { (*rec_m_mut(dim_rec(&a.shape, d, g), nk).add(mi)).nn };
            if nn > 0 {
                nn_bits[(g >> 3) as usize] |= 1u8 << (g & 7);
                nn_cnt += 1;
            }
        }
        if nn_cnt == 0 {
            put_u8(out, 0);
            continue;
        }
        if nn_cnt == ng {
            put_u8(out, 1);
        } else {
            put_u8(out, 2);
            out.extend_from_slice(&nn_bits);
        }
        for g in 0..ng {
            // SAFETY: `g < ng` and `mi < nmeas`.
            let nn = unsafe { (*rec_m_mut(dim_rec(&a.shape, d, g), nk).add(mi)).nn };
            if nn > 0 {
                put_var(out, nn - 1);
            }
        }
        let is_flt = mm_test(a.shape.float_meas, m);
        for g in 0..ng {
            // SAFETY: `g < ng` and `mi < nmeas`.
            let gm = unsafe { &*rec_m_mut(dim_rec(&a.shape, d, g), nk).add(mi) };
            if gm.nn == 0 {
                continue;
            }
            if is_flt {
                // SAFETY: float measure uses `sum_f`.
                let sf = unsafe { gm.val.sum_f };
                out.extend_from_slice(&sf.to_ne_bytes());
            } else {
                // SAFETY: int measure uses `sum`.
                let sum = unsafe { i128_from_a8(gm.val.sum) };
                put_var128(out, wire_zig128(sum));
            }
        }
        if a.shape.minmax {
            for g in 0..ng {
                // SAFETY: `g < ng`.
                let rec = unsafe { dim_rec(&a.shape, d, g) };
                // SAFETY: `mi < nmeas`.
                if unsafe { (*rec_m_mut(rec, nk).add(mi)).nn } == 0 {
                    continue;
                }
                // SAFETY: `a.shape.minmax` is true.
                let ext = unsafe { *rec_ext_mut(&a.shape, rec, nk).add(mi) };
                if float_bits && is_flt {
                    out.extend_from_slice(&ext.min.to_ne_bytes());
                    out.extend_from_slice(&ext.max.to_ne_bytes());
                } else {
                    put_var(out, wire_zig(ext.min));
                    put_var(out, wire_zig(ext.max));
                }
            }
            if (ext_mode & SIFT_EXT_WIRE_COUNTS) != 0 {
                put_dim_ext_counts(out, a, d, m);
            }
            if (ext_mode & SIFT_EXT_WIRE_TOP2) != 0 {
                put_dim_ext_top2(out, a, d, m, ext_top2_min_rows(ext_mode));
            }
        }
        if mm_test(wire_bin_meas, m) {
            let ord = shape_bin_ord(&a.shape, m) as usize;
            for b in 0..5 {
                for g in 0..ng {
                    // SAFETY: `g < ng`.
                    let rec = unsafe { dim_rec(&a.shape, d, g) };
                    // SAFETY: `mi < nmeas`.
                    if unsafe { (*rec_m_mut(rec, nk).add(mi)).nn } > 0 {
                        // SAFETY: `ord < shape_nbins`.
                        let bv = unsafe { (*rec_bins_mut(&a.shape, rec, nk).add(ord)).bin_n[b] };
                        put_var(out, bv);
                    }
                }
            }
        }
    }
}
