use super::*;

#[inline]
fn need_with_flags(distinct: bool, dim_bins: bool) -> SiftScopeNeedMaskC {
    let mut need = crate::f2::cube::delta::need_all_mask();
    need.dset_mask = if distinct { u8::MAX } else { 0 };
    need.distinct = distinct;
    need.dim_bins = dim_bins;
    need
}

pub(crate) unsafe fn scube_read_slice(
    bytes: &[u8],
    distinct: bool,
    dim_bins: bool,
    a: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let sec = SiftScopeSectionC {
        p: bytes.as_ptr().cast::<c_char>(),
        len: bytes.len() as u64,
        off: 0,
        read: ptr::null(),
        arg: ptr::null_mut(),
    };
    let need = need_with_flags(distinct, dim_bins);
    // SAFETY: reads from in-memory `SiftScopeSectionC`.
    unsafe {
        scube_read_ext_inner(
            ptr::null(),
            ptr::from_ref(&sec).cast::<c_void>(),
            0,
            bytes.len() as u32,
            need,
            a,
            err,
        )
    }
}

/// FFI entrypoint for `sift_scube_read_needs`.
///
/// # Safety
/// `s`, `a`, and `ok_out` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scube_read_needs(
    s: *const c_void,
    off: u64,
    len: u32,
    distinct: bool,
    dim_bins: bool,
    a: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let need = need_with_flags(distinct, dim_bins);
    // SAFETY: delegates to `sift_rs_f2a_scube_read_ext`.
    unsafe { sift_rs_f2a_scube_read_ext(ptr::null(), s, off, len, need, a, ok_out, err) }
}

/// Direct C-ABI export of `sift_scube_read` (`src/col/f2/cube/meta.h`).
///
/// # Safety
/// `p` (for `len` bytes) and `a` must be valid.
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scube_read(
    p: *const c_char,
    len: u32,
    a: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before raising any PG error.
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_f2a_scube_read_bytes(p, len, a, true, true, out, eb)
        })
    }
}

/// FFI entrypoint for `sift_scube_read_bytes`.
///
/// # Safety
/// `p` (for `len` bytes), `a`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scube_read_bytes(
    p: *const c_char,
    len: u32,
    a: *mut SiftScopeCubeAccC,
    distinct: bool,
    dim_bins: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sl = if len == 0 {
        &[][..]
    } else {
        // SAFETY: `p` spans `len` bytes.
        unsafe { slice::from_raw_parts(p.cast::<u8>(), len as usize) }
    };
    // SAFETY: delegates to `scube_read_slice`.
    match unsafe { scube_read_slice(sl, distinct, dim_bins, a, err) } {
        Ok(ok) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

fn get_leaf_nn(
    p: *const c_char,
    len: u32,
    h: &SiftScopeCubeHeaderC,
    meas_mask: SiftMeasMaskC,
    nnull_out: *mut u64,
    zflags_out: *mut u16,
) -> bool {
    let mut c = WireCurC::from_raw(p, len as usize);
    let mut shape = SiftScopeShapeC::default();
    let mut rem = meas_mask;
    let mut tmp = core::mem::MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    // SAFETY: zero-initializes `tmp` and sets `row_count`.
    let tmp = unsafe {
        (*tmp.as_mut_ptr()).row_count = h.row_count;
        tmp.assume_init_mut()
    };
    if (h.flags & SIFT_SCUBE_COMPACT) != 0 {
        get_time_compact(
            &mut c,
            &mut tmp.has_time,
            &mut tmp.time_min,
            &mut tmp.time_max,
        );
    } else {
        tmp.has_time = c.get_u8() != 0;
        let mut b = [0u8; 16];
        c.get_bytes(&mut b);
        tmp.time_min = i64::from_ne_bytes(b[0..8].try_into().unwrap_or([0; 8]));
        tmp.time_max = i64::from_ne_bytes(b[8..16].try_into().unwrap_or([0; 8]));
    }
    if (h.flags & SIFT_SCUBE_EXTREMA_COUNTS) != 0 {
        get_time_counts(&mut c, tmp);
    }
    let nulls = get_null_leaves(&mut c, h, &mut shape);
    let float_bits = (h.flags & SIFT_SCUBE_FLOAT_BITS) != 0;
    for m in 0..u32::from(h.nleaf_aggs) {
        if c.bad {
            break;
        }
        let mut l = SiftScopeLeafAggC::default();
        get_leaf(
            &mut c,
            &mut l,
            &mut shape,
            m,
            nulls,
            h.row_count,
            float_bits,
        );
        // SAFETY: `zflags_out` and `nnull_out` have space for `h.nleaf_aggs` entries.
        unsafe {
            *zflags_out.add(m as usize) = l.zflags;
            *nnull_out.add(m as usize) = l.nnull;
        }
        if mm_any(meas_mask) {
            let mut rw = rem.to_wire();
            rw.clear(m);
            rem = SiftMeasMaskC::from_wire(rw);
            if !mm_any(rem) {
                break;
            }
        }
    }
    !c.bad
}

/// FFI entrypoint for `sift_scube_read_leaf_nn`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scube_read_leaf_nn(
    p: *const c_char,
    len: u32,
    meas_mask: SiftMeasMaskC,
    row_count_out: *mut u64,
    nnull_out: *mut u64,
    zflags_out: *mut u16,
    nmeas_out: *mut u16,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sec = SiftScopeSectionC {
        p,
        len: u64::from(len),
        off: 0,
        read: ptr::null(),
        arg: ptr::null_mut(),
    };
    let mut h = SiftScopeCubeHeaderC::default();
    let mut hlen = 0u32;
    // SAFETY: reads cube header from in-memory slice.
    let hdr_ok = match unsafe {
        scube_read_header_inner(
            ptr::from_ref(&sec).cast::<c_void>(),
            0,
            len,
            &mut h,
            &mut hlen,
            err,
        )
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if !hdr_ok {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: output pointers are valid.
    unsafe {
        *row_count_out = h.row_count;
        *nmeas_out = h.nleaf_aggs;
    }
    if (h.flags & SIFT_SCUBE_LZ4) == 0 {
        let ok = h.comp_len == h.raw_len
            && get_leaf_nn(
                // SAFETY: `hlen <= len`.
                unsafe { p.add(hlen as usize) },
                h.raw_len,
                &h,
                meas_mask,
                nnull_out,
                zflags_out,
            );
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = ok };
        return SiftStatus::Ok;
    }
    if h.comp_len == 0 || h.comp_len >= h.raw_len || h.raw_len / 255 > h.comp_len {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    crate::try_status!(require_lz4(err));
    let mut raw = vec![0u8; h.raw_len as usize];
    // SAFETY: `p + hlen` spans `h.comp_len` bytes.
    let src =
        unsafe { slice::from_raw_parts(p.add(hlen as usize).cast::<u8>(), h.comp_len as usize) };
    let ok = lz4_decompress_exact(src, &mut raw)
        && get_leaf_nn(
            raw.as_ptr().cast::<c_char>(),
            h.raw_len,
            &h,
            meas_mask,
            nnull_out,
            zflags_out,
        );
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scube_dump`.
///
/// # Safety
/// `out` and `a` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scube_dump(
    out: *mut c_void,
    a: *const SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` is valid.
    let ar = unsafe { &*a };
    if ar.partial {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope cube: refusing to dump partially loaded cube",
        );
    }
    // SAFETY: sorts dims before raw dump.
    unsafe { sift_scube_sort(a) };
    let mut buf = Vec::new();
    put_pod(&mut buf, &ar.shape);
    put_pod(&mut buf, &ar.row_count);
    put_pod(&mut buf, &ar.time_min);
    put_pod(&mut buf, &ar.time_max);
    put_pod(&mut buf, &ar.time_nn);
    put_pod(&mut buf, &ar.time_min_cnt);
    put_pod(&mut buf, &ar.time_max_cnt);
    put_pod(&mut buf, &ar.has_time);
    put_pod(&mut buf, &ar.null_leaves);
    if !ar.leaf.is_null() {
        let live = (u32::from(ar.shape.nmeas) - mm_popcount(ar.null_leaves)) as usize;
        if live > 0 {
            // SAFETY: `ar.leaf` has `live` initialized elements.
            let lbytes = unsafe {
                slice::from_raw_parts(ar.leaf.cast::<u8>(), live * size_of::<SiftScopeLeafAggC>())
            };
            buf.extend_from_slice(lbytes);
        }
    }
    let ndims = usize::from(ar.shape.ndims);
    let ndim = ndims + usize::from(ar.shape.nrollups);
    for i in 0..ndim {
        let d = if i < ndims {
            &ar.dim[i]
        } else {
            &ar.rollup[i - ndims]
        };
        put_pod(&mut buf, &d.ngroups);
        put_pod(&mut buf, &d.overflow);
        let gbytes = (d.ngroups as usize) * rec_size(&ar.shape, u32::from(d.nk));
        if gbytes > 0 {
            // SAFETY: `d.groups` has `gbytes` bytes.
            let gsl = unsafe { slice::from_raw_parts(d.groups.cast::<u8>(), gbytes) };
            buf.extend_from_slice(gsl);
        }
    }
    for s in 0..u32::from(ar.shape.ndsets) {
        let ds = ar.dset[s as usize];
        let ovf = if ds.is_null() {
            false
        } else {
            // SAFETY: `ds` is non-null.
            unsafe { (*ds).overflow }
        };
        let mut n = 0u32;
        let ids = if ovf {
            ptr::null()
        } else {
            // SAFETY: reads sorted dset ids.
            unsafe { sift_scube_dset_ids(a, s, &mut n) }
        };
        let wn = if ovf {
            u32::MAX
        } else if ids.is_null() {
            0
        } else {
            n
        };
        put_pod(&mut buf, &wn);
        if !ovf && wn > 0 {
            // SAFETY: `ids` has `wn` i64 values.
            let isl = unsafe { slice::from_raw_parts(ids.cast::<u8>(), (wn as usize) * 8) };
            buf.extend_from_slice(isl);
        }
    }
    // SAFETY: appends to `StringInfo`.
    unsafe { si_append(out, &buf, err) }
}

fn raw_take<'a>(c: &mut WireCurC, n: usize) -> Option<&'a [u8]> {
    if c.avail() < n {
        return None;
    }
    // SAFETY: `c.avail() >= n`.
    let sl = unsafe { slice::from_raw_parts(c.p.cast::<u8>(), n) };
    // SAFETY: advances by `n`.
    c.p = unsafe { c.p.add(n) };
    Some(sl)
}

fn raw_take_pod<T: Copy>(c: &mut WireCurC, dst: &mut T) -> bool {
    let Some(sl) = raw_take(c, size_of::<T>()) else {
        return false;
    };
    // SAFETY: `sl.len() == size_of::<T>()`.
    unsafe {
        ptr::copy_nonoverlapping(sl.as_ptr(), ptr::from_mut(dst).cast::<u8>(), sl.len());
    }
    true
}

/// FFI entrypoint for `sift_scube_undump`.
///
/// # Safety
/// `p` (for `len` bytes), `a`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scube_undump(
    p: *const c_char,
    len: u32,
    a: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = WireCurC::from_raw(p, len as usize);
    let mut shape = SiftScopeShapeC::default();
    if !raw_take_pod(&mut c, &mut shape) {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: initializes cube group state.
    crate::try_status!(unsafe { scube_init_group_inner(a, shape, err) });
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    let mut ok = raw_take_pod(&mut c, &mut ar.row_count)
        && raw_take_pod(&mut c, &mut ar.time_min)
        && raw_take_pod(&mut c, &mut ar.time_max)
        && raw_take_pod(&mut c, &mut ar.time_nn)
        && raw_take_pod(&mut c, &mut ar.time_min_cnt)
        && raw_take_pod(&mut c, &mut ar.time_max_cnt)
        && raw_take_pod(&mut c, &mut ar.has_time)
        && raw_take_pod(&mut c, &mut ar.null_leaves)
        && !mm_any(mm_andnot(
            ar.null_leaves,
            mm_low_bits(u32::from(shape.nmeas)),
        ));
    if ok {
        let bytes = (u32::from(shape.nmeas) - mm_popcount(ar.null_leaves)) as usize
            * size_of::<SiftScopeLeafAggC>();
        // SAFETY: allocates leaf buffer.
        ar.leaf = unsafe { palloc(bytes, false) }.cast::<SiftScopeLeafAggC>();
        if let Some(sl) = raw_take(&mut c, bytes) {
            if bytes > 0 {
                // SAFETY: copies leaf bytes.
                unsafe { ptr::copy_nonoverlapping(sl.as_ptr(), ar.leaf.cast::<u8>(), bytes) };
            }
        } else {
            ok = false;
        }
    }
    let ndims = usize::from(shape.ndims);
    let ndim = ndims + usize::from(shape.nrollups);
    for i in 0..ndim {
        if !ok {
            break;
        }
        let d_ptr: *mut SiftScopeDimC = if i < ndims {
            &mut ar.dim[i]
        } else {
            &mut ar.rollup[i - ndims]
        };
        let mut ng = 0u32;
        let mut ovf = false;
        if !raw_take_pod(&mut c, &mut ng) || !raw_take_pod(&mut c, &mut ovf) {
            ok = false;
            break;
        }
        // SAFETY: `d_ptr` is valid.
        let nk = unsafe {
            (*d_ptr).overflow = ovf;
            u32::from((*d_ptr).nk)
        };
        let gbytes = (ng as usize) * rec_size(&shape, nk);
        let Some(gsl) = raw_take(&mut c, gbytes) else {
            ok = false;
            break;
        };
        if ng > 0 {
            // SAFETY: allocates group array and copies bytes.
            unsafe {
                sift_dim_size(a, d_ptr, ng);
                ptr::copy_nonoverlapping(gsl.as_ptr(), (*d_ptr).groups.cast::<u8>(), gbytes);
            }
        }
    }
    for s in 0..u32::from(shape.ndsets) {
        if !ok {
            break;
        }
        let mut n = 0u32;
        if !raw_take_pod(&mut c, &mut n) {
            ok = false;
            break;
        }
        if n == u32::MAX {
            // SAFETY: marks distinct set overflow.
            unsafe { sift_scube_dset_append(a, s, ptr::null(), 1) };
        } else if n > 0 {
            let Some(isl) = raw_take(&mut c, (n as usize) * 8) else {
                ok = false;
                break;
            };
            let mut buf = [0i64; 64];
            let mut off = 0usize;
            while off < (n as usize) {
                let take = ((n as usize) - off).min(buf.len());
                for (k, slot) in buf[..take].iter_mut().enumerate() {
                    let base = (off + k) * 8;
                    *slot = i64::from_ne_bytes(isl[base..base + 8].try_into().unwrap_or([0; 8]));
                }
                // SAFETY: appends aligned ids.
                unsafe { sift_scube_dset_append(a, s, buf.as_ptr(), take as u32) };
                off += take;
            }
        }
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = ok && c.p == c.end };
    SiftStatus::Ok
}
