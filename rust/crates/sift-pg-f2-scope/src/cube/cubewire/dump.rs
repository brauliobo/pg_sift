use super::*;
use core::ffi::c_void;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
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
    unsafe {
        scube_read_ext_inner(
            ptr::null(),
            ptr::from_ref(&sec),
            0,
            bytes.len() as u32,
            need,
            a,
            err,
        )
    }
}
#[derive(Debug)]
pub struct SiftRsF2aScubeReadNeedsArgs {
    pub s: *const crate::cube::abi::SiftScopeSectionC,
    pub off: u64,
    pub len: u32,
    pub distinct: bool,
    pub dim_bins: bool,
    pub a: *mut SiftScopeCubeAccC,
    pub ok_out: *mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_scube_read_needs(
    SiftRsF2aScubeReadNeedsArgs {
        s,
        off,
        len,
        distinct,
        dim_bins,
        a,
        ok_out,
        err,
    }: SiftRsF2aScubeReadNeedsArgs,
) -> SiftStatus {
    let need = need_with_flags(distinct, dim_bins);
    unsafe {
        sift_rs_f2a_scube_read_ext(SiftRsF2aScubeReadExtArgs {
            m: ptr::null(),
            s,
            off,
            len,
            need,
            a,
            ok_out,
            err,
        })
    }
}
#[cfg(feature = "host-pg")]
pub unsafe extern "C" fn sift_scube_read(
    p: *const c_char,
    len: u32,
    a: *mut SiftScopeCubeAccC,
) -> bool {
    unsafe {
        pg_global::call_out(false, |out, eb| {
            sift_rs_f2a_scube_read_bytes(p, len, a, true, true, out, eb)
        })
    }
}
pub unsafe fn sift_rs_f2a_scube_read_bytes(
    p: *const c_char,
    len: u32,
    a: *mut SiftScopeCubeAccC,
    distinct: bool,
    dim_bins: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sl = if len == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(p.cast::<u8>(), len as usize)
        };
        match scube_read_slice(sl, distinct, dim_bins, a, err) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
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
    unsafe {
        let mut c = WireCurC::from_raw(p, len as usize);
        let (mut shape, mut rem) = (SiftScopeShapeC::default(), meas_mask);
        let mut tmp: SiftScopeCubeAccC = FromZeros::new_zeroed();
        let tmp = {
            (*&raw mut tmp).row_count = h.row_count;
            &mut tmp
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
            *zflags_out.add(m as usize) = l.zflags;
            *nnull_out.add(m as usize) = l.nnull;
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
}
#[derive(Debug)]
pub struct SiftRsF2aScubeReadLeafNnArgs<'a0, 'a1, 'a2, 'a3> {
    pub p: *const c_char,
    pub len: u32,
    pub meas_mask: SiftMeasMaskC,
    pub row_count_out: &'a0 mut u64,
    pub nnull_out: *mut u64,
    pub zflags_out: *mut u16,
    pub nmeas_out: &'a1 mut u16,
    pub ok_out: &'a2 mut bool,
    pub err: &'a3 mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_scube_read_leaf_nn(
    SiftRsF2aScubeReadLeafNnArgs {
        p,
        len,
        meas_mask,
        row_count_out,
        nnull_out,
        zflags_out,
        nmeas_out,
        ok_out,
        err,
    }: SiftRsF2aScubeReadLeafNnArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let sec = SiftScopeSectionC {
            p,
            len: u64::from(len),
            off: 0,
            read: ptr::null(),
            arg: ptr::null_mut(),
        };
        let (mut h, mut hlen) = (SiftScopeCubeHeaderC::default(), 0u32);
        let hdr_ok =
            match scube_read_header_inner(ptr::from_ref(&sec), 0, len, &mut h, &mut hlen, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
        if !hdr_ok {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        *row_count_out = h.row_count;
        *nmeas_out = h.nleaf_aggs;
        if (h.flags & SIFT_SCUBE_LZ4) == 0 {
            let ok = h.comp_len == h.raw_len
                && get_leaf_nn(
                    p.add(hlen as usize),
                    h.raw_len,
                    &h,
                    meas_mask,
                    nnull_out,
                    zflags_out,
                );
            *ok_out = ok;
            return SiftStatus::Ok;
        }
        if h.comp_len == 0 || h.comp_len >= h.raw_len || h.raw_len / 255 > h.comp_len {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        crate::try_status!(require_lz4(err));
        let mut raw = vec![0u8; h.raw_len as usize];
        let src = slice::from_raw_parts(p.add(hlen as usize).cast::<u8>(), h.comp_len as usize);
        let ok = lz4_decompress_exact(src, &mut raw)
            && get_leaf_nn(
                raw.as_ptr().cast::<c_char>(),
                h.raw_len,
                &h,
                meas_mask,
                nnull_out,
                zflags_out,
            );
        *ok_out = ok;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_f2a_scube_dump(
    out: *mut c_void,
    a: *const SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ar = &*a;
        if ar.partial {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope cube: refusing to dump partially loaded cube",
            );
        }
        sift_scube_sort(a);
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
                let lbytes = slice::from_raw_parts(
                    ar.leaf.cast::<u8>(),
                    live * size_of::<SiftScopeLeafAggC>(),
                );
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
                let gsl = slice::from_raw_parts(d.groups.cast::<u8>(), gbytes);
                buf.extend_from_slice(gsl);
            }
        }
        for s in 0..u32::from(ar.shape.ndsets) {
            let ds = ar.dset[s as usize];
            let ovf = if ds.is_null() { false } else { (*ds).overflow };
            let mut n = 0u32;
            let ids = if ovf {
                ptr::null()
            } else {
                sift_scube_dset_ids(a, s, &mut n)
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
                let isl = slice::from_raw_parts(ids.cast::<u8>(), (wn as usize) * 8);
                buf.extend_from_slice(isl);
            }
        }
        si_append(out, &buf, err)
    }
}
fn raw_take<'a>(c: &mut WireCurC, n: usize) -> Option<&'a [u8]> {
    unsafe {
        if c.avail() < n {
            return None;
        }
        let sl = slice::from_raw_parts(c.p.cast::<u8>(), n);
        c.p = c.p.add(n);
        Some(sl)
    }
}
fn raw_take_pod<T: Copy>(c: &mut WireCurC, dst: &mut T) -> bool {
    let Some(sl) = raw_take(c, size_of::<T>()) else {
        return false;
    };
    unsafe { sift_pg_base::guard::write_slice(ptr::from_mut(dst).cast::<u8>(), sl.as_ref()) };
    true
}
pub unsafe fn sift_rs_f2a_scube_undump(
    p: *const c_char,
    len: u32,
    a: *mut SiftScopeCubeAccC,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut c = WireCurC::from_raw(p, len as usize);
        let mut shape = SiftScopeShapeC::default();
        if !raw_take_pod(&mut c, &mut shape) {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        crate::try_status!(scube_init_group_inner(a, shape, err));
        let ar = &mut *a;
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
            ar.leaf = palloc(bytes, false).cast::<SiftScopeLeafAggC>();
            if let Some(sl) = raw_take(&mut c, bytes) {
                if bytes > 0 {
                    ptr::copy_nonoverlapping(sl.as_ptr(), ar.leaf.cast::<u8>(), bytes);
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
            let (mut ng, mut ovf) = (0u32, false);
            if !raw_take_pod(&mut c, &mut ng) || !raw_take_pod(&mut c, &mut ovf) {
                ok = false;
                break;
            }
            let nk = {
                (*d_ptr).overflow = ovf;
                u32::from((*d_ptr).nk)
            };
            let gbytes = (ng as usize) * rec_size(&shape, nk);
            let Some(gsl) = raw_take(&mut c, gbytes) else {
                ok = false;
                break;
            };
            if ng > 0 {
                sift_dim_size(a, &mut *d_ptr, ng);
                ptr::copy_nonoverlapping(gsl.as_ptr(), (*d_ptr).groups.cast::<u8>(), gbytes);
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
                sift_scube_dset_append(a, s, ptr::null(), 1);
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
                        *slot =
                            i64::from_ne_bytes(isl[base..base + 8].try_into().unwrap_or([0; 8]));
                    }
                    sift_scube_dset_append(a, s, buf.as_ptr(), take as u32);
                    off += take;
                }
            }
        }
        *ok_out = ok && c.p == c.end;
        SiftStatus::Ok
    }
}
