use super::*;
use crate::cube::abi::Section;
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
) -> Result<Option<crate::cube::cube::CubeGuard>, sift_host::SiftError> {
    let need = need_with_flags(distinct, dim_bins);
    unsafe { scube_read_ext_inner(None, bytes.into(), 0, bytes.len() as u32, need) }
}
pub unsafe fn sift_rs_f2a_scube_read_needs(
    s: Section<'_>,
    off: u64,
    len: u32,
    distinct: bool,
    dim_bins: bool,
    a: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let need = need_with_flags(distinct, dim_bins);
    unsafe { sift_rs_f2a_scube_read_ext(None, s, off, len, need, a, ok_out) }
}
pub unsafe fn sift_rs_f2a_scube_read_bytes(
    p: *const c_char,
    len: u32,
    a: *mut SiftScopeCubeAccC,
    distinct: bool,
    dim_bins: bool,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sl = if len == 0 { &[][..] } else { sift_pg_base::guard::opt_slice(p.cast::<u8>(), len as usize) };
        let cube = scube_read_slice(sl, distinct, dim_bins)?;
        *ok_out = cube.is_some();
        if let Some(cube) = cube {
            a.write(cube.into_inner());
        }
        Ok(())
    }
}
fn get_leaf_nn(
    bytes: &[u8],
    h: &SiftScopeCubeHeaderC,
    meas_mask: SiftMeasMaskC,
    nnull_out_s: &mut [core::mem::MaybeUninit<u64>],
    zflags_out_s: &mut [core::mem::MaybeUninit<u16>],
) -> bool {
    let mut c = WireCursor::new(bytes);
    let (mut shape, mut rem) = (SiftScopeShapeC::default(), meas_mask);
    let mut tmp: SiftScopeCubeAccC = FromZeros::new_zeroed();
    tmp.row_count = h.row_count;
    if (h.flags & SIFT_SCUBE_COMPACT) != 0 {
        get_time_compact(&mut c, &mut tmp.has_time, &mut tmp.time_min, &mut tmp.time_max);
    } else {
        tmp.has_time = c.get_u8() != 0;
        let mut b = [0u8; 16];
        c.get_bytes(&mut b);
        tmp.time_min = i64::from_ne_bytes(b[0..8].try_into().unwrap_or([0; 8]));
        tmp.time_max = i64::from_ne_bytes(b[8..16].try_into().unwrap_or([0; 8]));
    }
    if (h.flags & SIFT_SCUBE_EXTREMA_COUNTS) != 0 {
        get_time_counts(&mut c, &mut tmp);
    }
    let nulls = get_null_leaves(&mut c, h, &mut shape);
    let float_bits = (h.flags & SIFT_SCUBE_FLOAT_BITS) != 0;
    for m in 0..u32::from(h.nleaf_aggs) {
        if c.bad {
            break;
        }
        let mut l = SiftScopeLeafAggC::default();
        get_leaf(&mut c, &mut l, &mut shape, m, nulls, h.row_count, float_bits);
        zflags_out_s[m as usize].write(l.zflags);
        nnull_out_s[m as usize].write(l.nnull);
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
pub unsafe fn sift_rs_f2a_scube_read_leaf_nn(
    p: *const c_char,
    len: u32,
    meas_mask: SiftMeasMaskC,
    row_count_out: &mut u64,
    nnull_out: *mut u64,
    zflags_out: *mut u16,
    nmeas_out: &mut u16,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sec = Section::from(sift_pg_base::guard::opt_slice(p.cast::<u8>(), len as usize));
        let (mut h, mut hlen) = (SiftScopeCubeHeaderC::default(), 0u32);
        let hdr_ok = (scube_read_header_inner(sec, 0, len, &mut h, &mut hlen))?;
        if !hdr_ok {
            *ok_out = false;
            return Ok(());
        }
        *row_count_out = h.row_count;
        *nmeas_out = h.nleaf_aggs;
        let nnull_out = nnull_out.cast::<core::mem::MaybeUninit<u64>>();
        let nnull_out = sift_pg_base::guard::opt_slice_mut(nnull_out, usize::from(h.nleaf_aggs));
        let zflags_out = zflags_out.cast::<core::mem::MaybeUninit<u16>>();
        let zflags_out = sift_pg_base::guard::opt_slice_mut(zflags_out, usize::from(h.nleaf_aggs));
        if (h.flags & SIFT_SCUBE_LZ4) == 0 {
            let ok = h.comp_len == h.raw_len
                && get_leaf_nn(
                    sift_pg_base::guard::opt_slice(p.add(hlen as usize).cast(), h.raw_len as usize),
                    &h,
                    meas_mask,
                    nnull_out,
                    zflags_out,
                );
            *ok_out = ok;
            return Ok(());
        }
        if h.comp_len == 0 || h.comp_len >= h.raw_len || h.raw_len / 255 > h.comp_len {
            *ok_out = false;
            return Ok(());
        }
        require_lz4()?;
        let mut raw = vec![0u8; h.raw_len as usize];
        let src = sift_pg_base::guard::opt_slice(p.add(hlen as usize).cast::<u8>(), h.comp_len as usize);
        let ok = lz4_decompress_exact(src, &mut raw) && get_leaf_nn(&raw, &h, meas_mask, nnull_out, zflags_out);
        *ok_out = ok;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_scube_dump(
    out: &mut dyn ScopeOut,
    ar: &SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if ar.partial {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope cube: refusing to dump partially loaded cube"));
        }
        sift_scube_sort(ar);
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
                let lbytes =
                    sift_pg_base::guard::opt_slice(ar.leaf.cast::<u8>(), live * size_of::<SiftScopeLeafAggC>());
                buf.extend_from_slice(lbytes);
            }
        }
        let ndims = usize::from(ar.shape.ndims);
        let ndim = ndims + usize::from(ar.shape.nrollups);
        for i in 0..ndim {
            let d = if i < ndims { &ar.dim[i] } else { &ar.rollup[i - ndims] };
            put_pod(&mut buf, &d.ngroups);
            put_pod(&mut buf, &d.overflow);
            let gbytes = (d.ngroups as usize) * rec_size(&ar.shape, u32::from(d.nk));
            if gbytes > 0 {
                let gsl = sift_pg_base::guard::opt_slice(d.groups.cast::<u8>(), gbytes);
                buf.extend_from_slice(gsl);
            }
        }
        for s in 0..u32::from(ar.shape.ndsets) {
            if ar.dset[s as usize].as_ref().is_some_and(|set| set.overflow) {
                put_pod(&mut buf, &u32::MAX);
            } else {
                let ids = sift_scube_dset_ids(ar, s);
                put_pod(&mut buf, &(ids.len() as u32));
                buf.extend_from_slice(sift_pg_base::guard::opt_slice(ids.as_ptr().cast::<u8>(), size_of_val(ids)));
            }
        }
        out.append(&buf)
    }
}
fn raw_take_pod<T: Copy>(c: &mut WireCursor<'_>, dst: &mut T) -> bool {
    let Some(sl) = c.take(size_of::<T>()) else {
        return false;
    };
    unsafe { sift_pg_base::guard::write_slice(ptr::from_mut(dst).cast::<u8>(), sl.as_ref()) };
    true
}
pub unsafe fn sift_rs_f2a_scube_undump(
    p: *const c_char,
    len: u32,
    ar: &mut SiftScopeCubeAccC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut c = WireCursor::new(sift_pg_base::guard::opt_slice(p.cast(), len as usize));
        let mut shape = SiftScopeShapeC::default();
        if !raw_take_pod(&mut c, &mut shape) {
            return Ok(false);
        }
        scube_init_group_inner(ar, shape)?;
        let mut ok = raw_take_pod(&mut c, &mut ar.row_count)
            && raw_take_pod(&mut c, &mut ar.time_min)
            && raw_take_pod(&mut c, &mut ar.time_max)
            && raw_take_pod(&mut c, &mut ar.time_nn)
            && raw_take_pod(&mut c, &mut ar.time_min_cnt)
            && raw_take_pod(&mut c, &mut ar.time_max_cnt)
            && raw_take_pod(&mut c, &mut ar.has_time)
            && raw_take_pod(&mut c, &mut ar.null_leaves)
            && !mm_any(mm_andnot(ar.null_leaves, mm_low_bits(u32::from(shape.nmeas))));
        if ok {
            let bytes =
                (u32::from(shape.nmeas) - mm_popcount(ar.null_leaves)) as usize * size_of::<SiftScopeLeafAggC>();
            ar.leaf = sift_pg_base::pg::palloc_checked(bytes)?.cast::<SiftScopeLeafAggC>();
            if let Some(sl) = c.take(bytes) {
                if bytes > 0 {
                    sift_pg_base::guard::copy_opt(sl.as_ptr(), ar.leaf.cast::<u8>(), bytes);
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
            let dim = if i < ndims { &mut ar.dim[i] } else { &mut ar.rollup[i - ndims] };
            let (mut ng, mut ovf) = (0u32, false);
            if !raw_take_pod(&mut c, &mut ng) || !raw_take_pod(&mut c, &mut ovf) {
                ok = false;
                break;
            }
            let nk = {
                dim.overflow = ovf;
                u32::from(dim.nk)
            };
            let gbytes = (ng as usize) * rec_size(&shape, nk);
            let Some(gsl) = c.take(gbytes) else {
                ok = false;
                break;
            };
            if ng > 0 {
                sift_dim_size(&shape, dim, ng)?;
                sift_pg_base::guard::copy_opt(gsl.as_ptr(), dim.groups.cast::<u8>(), gbytes);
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
                ar.append_dset(s as usize, None)?;
            } else if n > 0 {
                let Some(isl) = c.take((n as usize) * 8) else {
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
                    ar.append_dset(s as usize, Some(&buf[..take]))?;
                    off += take;
                }
            }
        }
        Ok(ok && c.is_empty())
    }
}
