use super::frames::read_sub_lens;
use super::*;
use sift_pg_base::zero::FromZeros;
pub fn sift_opt_get_extrema(cr: &mut WireCurC, mn: &mut i64, mx: &mut i64, float_bits: bool) {
    if float_bits {
        let mut b = [0u8; 16];
        cr.get_bytes(&mut b);
        *mn = i64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        *mx = i64::from_ne_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]);
    } else {
        let v1 = wire_unzig(cr.get_var());
        let v2 = wire_unzig(cr.get_var());
        *mn = v1;
        *mx = v2;
    }
}
unsafe fn parse_dim_meta(
    cr: &mut WireCurC,
    ar: &mut SiftScopeCubeAccC,
    i: u32,
) -> Option<(*mut SiftScopeDimC, u64)> {
    unsafe {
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
                return None;
            }
            cr.get_bytes(&mut def.dim[..usize::from(def.nd)]);
            for &dj in &def.dim[..usize::from(def.nd)] {
                if u16::from(dj) >= ar.shape.ndims {
                    cr.bad = true;
                }
            }
            (*d_ptr).nk = def.nd;
        }
        let ng = cr.get_var();
        let ovf = cr.get_u8() != 0;
        (*d_ptr).overflow = ovf;
        if cr.bad || ng > u64::from(sift_dim_limit(&*d_ptr)) {
            cr.bad = true;
            return None;
        }
        Some((d_ptr, ng))
    }
}
pub unsafe fn sift_opt_get_dim_head(
    c: &mut WireCurC,
    a: *mut SiftScopeCubeAccC,
    i: u32,
) -> *mut SiftScopeDimC {
    unsafe {
        let (cr, ar) = (c, &mut *a);
        let Some((d_ptr, ng)) = parse_dim_meta(cr, ar, i) else {
            return ptr::null_mut();
        };
        let nk = u32::from((*d_ptr).nk);
        if ng > 0 {
            sift_dim_size(a, &mut *d_ptr, ng as u32);
        }
        let (sh, dref) = (&(*a).shape, &*d_ptr);
        if nk == 1 {
            let gs = rec_size(sh, 1);
            let mut rec = dref.groups;
            let mut prev = 0i64;
            for g in 0..(ng as u32) {
                let key = if g == 0 {
                    wire_unzig(cr.get_var())
                } else {
                    prev.wrapping_add(cr.get_var() as i64)
                };
                ptr::write_unaligned(rec.cast::<i64>(), key);
                prev = key;
                rec = rec.add(gs);
            }
        } else {
            let mut previous: &[i64] = &[];
            for g in 0..(ng as u32) {
                let keys = {
                    let k = dim_rec(sh, dref, g).cast::<i64>();
                    sift_pg_base::guard::opt_slice_mut(k, nk as usize)
                };
                if g == 0 {
                    for key in keys.iter_mut() {
                        *key = wire_unzig(cr.get_var());
                    }
                } else {
                    for (key, &prev) in keys.iter_mut().zip(previous) {
                        *key = prev.wrapping_add(wire_unzig(cr.get_var()));
                    }
                }
                previous = keys;
            }
        }
        for g in 0..(ng as u32) {
            let cnt = cr.get_var();
            *rec_cnt_mut(dim_rec(sh, dref, g), nk) = cnt;
        }
        d_ptr
    }
}
#[inline]
fn count_nn_bits(bits: &[u8], ngroups: u32) -> u64 {
    let n = ngroups as usize;
    let full = n >> 3;
    let mut cnt = 0u64;
    for &b in &bits[..full] {
        cnt += u64::from(b.count_ones());
    }
    if (n & 7) != 0 {
        let mask = (1u8 << (n & 7)) - 1;
        cnt += u64::from((bits[full] & mask).count_ones());
    }
    cnt
}
fn skip_dim_meas_after_mode(
    cr: &mut WireCurC,
    ar: &SiftScopeCubeAccC,
    ngroups: u32,
    m: u32,
    nn_cnt: u64,
    wire_dim_bins: bool,
    float_bits: bool,
    ext_mode: u8,
) {
    let is_flt = mm_test(ar.shape.float_meas, m);
    cr.skip_vars(nn_cnt);
    if cr.bad {
        return;
    }
    if is_flt {
        cr.skip_bytes((nn_cnt as usize).saturating_mul(8));
    } else {
        cr.skip_vars128(nn_cnt);
    }
    if cr.bad {
        return;
    }
    if ar.shape.minmax {
        let want_counts = (ext_mode & SIFT_EXT_WIRE_COUNTS) != 0;
        let flt_wire = float_bits && is_flt;
        if want_counts {
            let mut nnc = 0u32;
            for _ in 0..nn_cnt {
                if cr.bad {
                    return;
                }
                let (mut mn, mut mx) = (0i64, 0i64);
                sift_opt_get_extrema(cr, &mut mn, &mut mx, flt_wire);
                if meas_cmp_shape(&ar.shape, m, mn, mx) != 0 {
                    nnc += 1;
                }
            }
            if !cr.bad {
                skip_dim_ext_counts(cr, nnc);
            }
        } else if flt_wire {
            cr.skip_bytes((nn_cnt as usize).saturating_mul(16));
        } else {
            cr.skip_vars(nn_cnt.saturating_mul(2));
        }
        if (ext_mode & SIFT_EXT_WIRE_TOP2) != 0 && !cr.bad {
            skip_dim_ext_top2(cr, ngroups);
        }
    }
    if !cr.bad && wire_dim_bins && mm_test(ar.shape.bin_meas, m) {
        cr.skip_vars(nn_cnt.saturating_mul(5));
    }
}
#[inline]
fn next_sparse_mode(cr: &mut WireCurC) -> Option<u8> {
    let mode = cr.get_u8();
    if cr.bad || mode > 2 {
        cr.bad = true;
        return None;
    }
    Some(mode)
}
pub(crate) unsafe fn skip_dim_measures_sparse(
    cr: &mut WireCurC,
    ar: &SiftScopeCubeAccC,
    ng32: u32,
    wire_dim_bins: bool,
    float_bits: bool,
    ext_mode: u8,
) {
    let ng = u64::from(ng32);
    let mask_bytes = (ng32 as usize).div_ceil(8);
    for m in 0..u32::from(ar.shape.nmeas) {
        if cr.bad {
            break;
        }
        let Some(mode) = next_sparse_mode(cr) else {
            return;
        };
        if mode == 0 {
            continue;
        }
        let nn_cnt = if mode == 1 {
            ng
        } else {
            if cr.avail() < mask_bytes {
                cr.bad = true;
                return;
            }
            let bits = unsafe { sift_pg_base::guard::opt_slice(cr.p.cast::<u8>(), mask_bytes) };
            let cnt = count_nn_bits(bits, ng32);
            cr.p = unsafe { cr.p.add(mask_bytes) };
            cnt
        };
        skip_dim_meas_after_mode(cr, ar, ng32, m, nn_cnt, wire_dim_bins, float_bits, ext_mode);
    }
}

pub unsafe fn sift_opt_skip_dim_sparse(
    c: *mut WireCurC,
    a: *mut SiftScopeCubeAccC,
    i: u32,
    wire_dim_bins: bool,
    float_bits: bool,
    ext_mode: u8,
) {
    unsafe {
        let (cr, ar) = (&mut *c, &mut *a);
        let Some((d_ptr, ng)) = parse_dim_meta(cr, ar, i) else {
            return;
        };
        let nk = u32::from((*d_ptr).nk);
        cr.skip_vars(ng.saturating_mul(u64::from(nk) + 1));
        if cr.bad {
            return;
        }
        skip_dim_measures_sparse(cr, ar, ng as u32, wire_dim_bins, float_bits, ext_mode);
    }
}
#[inline]
unsafe fn rec_group_nn(rec: *mut c_char, m_off: usize) -> u64 {
    unsafe {
        (*rec
            .add(m_off)
            .cast::<crate::f2::cube::abi::SiftScopeGroupMC>())
        .nn
    }
}
pub unsafe fn sift_opt_get_dim_meas_tail(
    c: *mut WireCurC,
    a: *mut SiftScopeCubeAccC,
    d: *mut SiftScopeDimC,
    m: u32,
    wire_dim_bins: bool,
    float_bits: bool,
    ext_mode: u8,
) {
    unsafe {
        let (cr, ar, dr) = (&mut *c, &*a, &*d);
        let (nk, mi) = (u32::from(dr.nk), m as usize);
        let is_flt = mm_test(ar.shape.float_meas, m);
        let gs = rec_size(&ar.shape, nk);
        let base_off = (nk as usize + 1) * size_of::<i64>();
        let m_off = base_off + mi * size_of::<crate::f2::cube::abi::SiftScopeGroupMC>();
        let mut nn_cnt = 0u64;
        let mut rec = dr.groups;
        for _ in 0..dr.ngroups {
            if cr.bad {
                break;
            }
            let gm = &mut *rec
                .add(m_off)
                .cast::<crate::f2::cube::abi::SiftScopeGroupMC>();
            rec = rec.add(gs);
            if gm.nn == 0 {
                continue;
            }
            nn_cnt += 1;
            if is_flt {
                let mut b = [0u8; 8];
                cr.get_bytes(&mut b);
                gm.val.sum_f = f64::from_ne_bytes(b);
            } else {
                gm.val.sum = i128_to_a8(wire_unzig128(cr.get_var128()));
            }
        }
        if ar.shape.minmax {
            let e_off = base_off
                + usize::from(ar.shape.nmeas) * size_of::<crate::f2::cube::abi::SiftScopeGroupMC>()
                + mi * size_of::<crate::f2::cube::abi::SiftScopeGroupExtC>();
            let want_counts = (ext_mode & SIFT_EXT_WIRE_COUNTS) != 0;
            let flt_wire = float_bits && is_flt;
            let mut nnc = 0u32;
            let mut rec = dr.groups;
            for _ in 0..dr.ngroups {
                if cr.bad {
                    break;
                }
                let nn = rec_group_nn(rec, m_off);
                let ext = &mut *rec
                    .add(e_off)
                    .cast::<crate::f2::cube::abi::SiftScopeGroupExtC>();
                rec = rec.add(gs);
                if nn == 0 {
                    continue;
                }
                sift_opt_get_extrema(cr, &mut ext.min, &mut ext.max, flt_wire);
                if want_counts {
                    if ext.min == ext.max || meas_cmp_shape(&ar.shape, m, ext.min, ext.max) == 0 {
                        let v = if nn <= u64::from(u32::MAX) {
                            nn as u32
                        } else {
                            0
                        };
                        ext.min_cnt = v;
                        ext.max_cnt = v;
                    } else {
                        nnc += 1;
                    }
                }
            }
            if want_counts && !cr.bad {
                get_dim_ext_counts_nnc(cr, ar, dr, m, nnc);
            }
            if (ext_mode & SIFT_EXT_WIRE_TOP2) != 0 && !cr.bad {
                get_dim_ext_top2(cr, ar, dr, m);
            }
        }
        if wire_dim_bins && mm_test(ar.shape.bin_meas, m) {
            if !ar.shape.dim_bins {
                cr.skip_vars(nn_cnt.saturating_mul(5));
            } else {
                let lay = crate::f2::cube::cubewire::fold::DimRecLayout::new(&ar.shape, nk);
                let b_off = lay.b_base
                    + (shape_bin_ord(&ar.shape, m) as usize)
                        * size_of::<crate::f2::cube::abi::SiftScopeGroupBinsC>();
                for b in 0..5 {
                    if cr.bad {
                        break;
                    }
                    let mut rec = dr.groups;
                    for _ in 0..dr.ngroups {
                        if cr.bad {
                            break;
                        }
                        let nn = rec_group_nn(rec, m_off);
                        let bp = rec
                            .add(b_off)
                            .cast::<crate::f2::cube::abi::SiftScopeGroupBinsC>();
                        rec = rec.add(gs);
                        if nn == 0 {
                            continue;
                        }
                        let v = cr.get_var();
                        if v > nn {
                            cr.bad = true;
                        }
                        (*bp).bin_n[b] = v;
                    }
                }
            }
        }
    }
}
pub unsafe fn sift_opt_get_dim_sparse(
    c: *mut WireCurC,
    a: *mut SiftScopeCubeAccC,
    i: u32,
    wire_dim_bins: bool,
    float_bits: bool,
    ext_mode: u8,
    want_meas: SiftMeasMaskC,
) {
    unsafe {
        use crate::f2::cube::abi::{SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC};
        use crate::f2::cube::cubewire::fold::{
            DimRecLayout, fast_get_extrema, fast_get_f64, init_ext_entry, read_dim_bins_buf,
            read_ext_counts_for_diff, read_sparse_nns, slice_or_vec,
        };
        let d = sift_opt_get_dim_head(&mut *c, a, i);
        if d.is_null() {
            return;
        }
        let (cr, ar, dr) = (&mut *c, &*a, &*d);
        let nk = u32::from(dr.nk);
        let ng_u = dr.ngroups as usize;
        let lay = DimRecLayout::new(&ar.shape, nk);
        let (gs, m_base, e_base, b_base) = (lay.gs, lay.m_base, lay.e_base, lay.b_base);
        let mask_bytes = ng_u.div_ceil(8);
        let mut stack_bits = [0u8; 256];
        let mut heap_bits = Vec::new();
        let nn_bits = slice_or_vec(&mut stack_bits, &mut heap_bits, mask_bytes, 0u8);
        let mut stack_nns = [0u64; 256];
        let mut heap_nns = Vec::new();
        let nns = slice_or_vec(&mut stack_nns, &mut heap_nns, ng_u, 0u64);
        let mut stack_diff = [0u32; 256];
        let mut heap_diff = Vec::new();
        let diff_g = if ar.shape.minmax {
            slice_or_vec(&mut stack_diff, &mut heap_diff, ng_u, 0u32)
        } else {
            &mut []
        };
        let mut stack_bins = [[0u64; 5]; 256];
        let mut heap_bins = Vec::new();
        let want_counts = (ext_mode & SIFT_EXT_WIRE_COUNTS) != 0;
        let base = dr.groups;
        for m in 0..u32::from(ar.shape.nmeas) {
            if cr.bad {
                break;
            }
            let Some(mode) = next_sparse_mode(cr) else {
                return;
            };
            if mode == 0 {
                continue;
            }
            if mode == 2 {
                cr.get_bytes(nn_bits);
                if cr.bad {
                    return;
                }
            }
            if !mm_test(want_meas, m) {
                let nn_cnt = if mode == 1 {
                    u64::from(dr.ngroups)
                } else {
                    count_nn_bits(nn_bits, dr.ngroups)
                };
                skip_dim_meas_after_mode(
                    cr,
                    ar,
                    dr.ngroups,
                    m,
                    nn_cnt,
                    wire_dim_bins,
                    float_bits,
                    ext_mode,
                );
                continue;
            }
            let Some(nn_cnt) = read_sparse_nns(cr, mode, nn_bits, nns) else {
                return;
            };
            let mi = m as usize;
            let is_flt = mm_test(ar.shape.float_meas, m);
            let m_off = m_base + mi * size_of::<SiftScopeGroupMC>();
            let mut rec = base;
            for &nn in nns.iter() {
                if nn != 0 {
                    let cnt = *rec_cnt_mut(rec, nk);
                    if nn > cnt {
                        cr.bad = true;
                    }
                    let gm = &mut *rec.add(m_off).cast::<SiftScopeGroupMC>();
                    gm.nn = nn;
                    if is_flt {
                        gm.val.sum_f = fast_get_f64(cr);
                    } else {
                        gm.val.sum = i128_to_a8(wire_unzig128(cr.get_var128()));
                    }
                }
                rec = rec.add(gs);
            }
            if cr.bad {
                return;
            }
            if ar.shape.minmax {
                let e_off = e_base + mi * size_of::<SiftScopeGroupExtC>();
                let flt_wire = float_bits && is_flt;
                let mut nnc = 0usize;
                let mut rec = base;
                for (g, &nn) in nns.iter().enumerate() {
                    if nn != 0 {
                        let (mn, mx) = fast_get_extrema(cr, flt_wire);
                        let ext = &mut *rec.add(e_off).cast::<SiftScopeGroupExtC>();
                        init_ext_entry(
                            &ar.shape,
                            m,
                            g,
                            nn,
                            mn,
                            mx,
                            want_counts,
                            ext,
                            diff_g,
                            &mut nnc,
                        );
                    }
                    rec = rec.add(gs);
                }
                if cr.bad {
                    return;
                }
                if want_counts
                    && !read_ext_counts_for_diff(cr, nns, &diff_g[..nnc], |g, lo, hi| {
                        let ext = &mut *base.add(g * gs + e_off).cast::<SiftScopeGroupExtC>();
                        ext.min_cnt = lo;
                        ext.max_cnt = hi;
                    })
                {
                    return;
                }
                if (ext_mode & SIFT_EXT_WIRE_TOP2) != 0 && !cr.bad {
                    get_dim_ext_top2(cr, ar, dr, m);
                }
            }
            if wire_dim_bins && mm_test(ar.shape.bin_meas, m) {
                if !ar.shape.dim_bins {
                    cr.skip_vars(nn_cnt.saturating_mul(5));
                } else {
                    let ord = shape_bin_ord(&ar.shape, m) as usize;
                    let b_off = b_base + ord * size_of::<SiftScopeGroupBinsC>();
                    let bins_buf = slice_or_vec(&mut stack_bins, &mut heap_bins, ng_u, [0u64; 5]);
                    if !read_dim_bins_buf(cr, mode, nns, bins_buf) {
                        return;
                    }
                    let mut rec = base;
                    for (g, &nn) in nns.iter().enumerate() {
                        if nn != 0 {
                            let bp = &mut *rec.add(b_off).cast::<SiftScopeGroupBinsC>();
                            bp.bin_n = bins_buf[g];
                        }
                        rec = rec.add(gs);
                    }
                }
            }
        }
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
pub unsafe fn sift_opt_get_group_frame(
    p: *const c_char,
    len: u32,
    a: *mut SiftScopeCubeAccC,
    expect_mask: u16,
    want_mask: u16,
    want_dim_bins: bool,
    ext_mode: u8,
    want_meas: SiftMeasMaskC,
) -> bool {
    unsafe {
        let ar = &mut *a;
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
            sift_opt_get_dim_sparse(sub, a, i, has_wbm, true, ext_mode, want_meas);
            true
        })
    }
}
pub(crate) unsafe fn opt_rebind_cube_vec(
    out: &mut Vec<u8>,
    src: *const crate::cube::abi::SiftScopeMetaC,
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    len: u32,
    dst_opt: *mut SiftOptWritersC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (mut h, mut hlen) = (SiftScopeCubeHeaderC::default(), 0u32);
        let hdr_ok = sift_pg_base::try_status!(
            value,
            scube_read_header_inner(sec, off, len, &mut h, &mut hlen)
                .map_err(|e| crate::status_of(err, Err(e)))
        );
        if !hdr_ok {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope opt rebind: truncated or invalid cube",
            );
        }
        let (owned, bytes) = sift_pg_base::try_status!(
            value,
            crate::f2::cube::bytes_view(sec, off, u64::from(len))
                .map_err(|e| crate::status_of(err, Err(e)))
        );
        let mut status = SiftStatus::Ok;
        let all_need = crate::f2::cube::delta::need_all_mask();
        if (h.flags & (SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)) == 0 {
            if dst_opt.is_null() {
                let sl = sift_pg_base::guard::opt_slice(bytes.cast::<u8>(), len as usize);
                out.extend_from_slice(sl);
            } else {
                let mut c: SiftScopeCubeAccC = FromZeros::new_zeroed();
                match scube_read_ext_inner(src, sec, off, len, all_need, &raw mut c, err) {
                    Ok(true) => {
                        status = crate::status_of(
                            err,
                            scube_write_ex_vec(out, &c, dst_opt, SIFT_EXT_TOP2_MIN_ROWS),
                        );
                        sift_scube_free(&mut c);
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
            let mut c: SiftScopeCubeAccC = FromZeros::new_zeroed();
            match scube_read_ext_inner(src, sec, off, len, all_need, &raw mut c, err) {
                Ok(true) => {
                    status = crate::status_of(err, scube_write_ex_vec(out, &c, ptr::null_mut(), 2));
                    sift_scube_free(&mut c);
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
                let (mut ds, mut gs, mut od) = (ptr::null(), ptr::null(), ptr::null());
                let (mut c0, mut c1) = (ptr::null_mut(), ptr::null_mut());
                sift_f2a_meta_opt_info(src, &mut ds, &mut gs, &mut od, &mut c0, &mut c1);
                src_ext = (*ds).len > 0 || (*gs).len > 0;
            }
            let body_end = hlen + h.comp_len;
            if !src_ext || body_end > len {
                status = set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope opt rebind: invalid external cube framing",
                );
            } else {
                if let Some((dmask, gmask, dord, gord)) =
                    crate::f2::cube::cubewire::read::decode_ext_tail(
                        bytes.add(body_end as usize),
                        len - body_end,
                        h.flags,
                    )
                {
                    let body =
                        sift_pg_base::guard::opt_slice(bytes.cast::<u8>(), body_end as usize);
                    out.extend_from_slice(body);
                    put_u8(out, dmask);
                    out.extend_from_slice(&gmask.to_ne_bytes());
                    let dopt = &mut *dst_opt;
                    if (h.flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0 && dmask != 0 {
                        status = crate::status_of(
                            err,
                            rebind_one_opt_frame(
                                src,
                                SIFT_OPT_STREAM_MAGIC_DSET,
                                dord as u32,
                                true,
                                &mut dopt.dset,
                                out,
                                "scope opt rebind: missing dset frame",
                            ),
                        );
                    }
                    if status.is_ok() && (h.flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0 && gmask != 0 {
                        status = crate::status_of(
                            err,
                            rebind_one_opt_frame(
                                src,
                                SIFT_OPT_STREAM_MAGIC_GROUP,
                                gord as u32,
                                false,
                                &mut dopt.group,
                                out,
                                "scope opt rebind: missing group frame",
                            ),
                        );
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
            pfree(owned);
        }
        status
    })
}
unsafe fn rebind_one_opt_frame(
    src: *const crate::cube::abi::SiftScopeMetaC,
    magic: u32,
    ord: u32,
    is_dset: bool,
    dst_stream: &mut SiftOptStreamWriterC,
    out: &mut Vec<u8>,
    missing_msg: &str,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut fbuf, mut flen) = (ptr::null_mut(), 0u32);
        match opt_stream_read_frame_inner(src, magic, ord, is_dset, false, &mut fbuf, &mut flen) {
            Ok(true) => {
                let fsl = if flen == 0 {
                    &[][..]
                } else {
                    sift_pg_base::guard::opt_slice(fbuf.cast::<u8>(), flen as usize)
                };
                let app = opt_stream_append_inner(dst_stream, fsl);
                pfree(fbuf);
                match app {
                    Ok(new_ord) => {
                        put_var(out, u64::from(new_ord));
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            }
            Ok(false) => Err(crate::err_of(SiftStatus::ErrInvariant, missing_msg)),
            Err(e) => Err(e),
        }
    }
}
pub unsafe fn sift_rs_f2a_opt_rebind_cube(
    out: *mut c_void,
    src: *const crate::cube::abi::SiftScopeMetaC,
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    len: u32,
    dst_opt: *mut SiftOptWritersC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut buf = Vec::new();
        opt_rebind_cube_vec(&mut buf, src, sec, off, len, dst_opt)?;
        si_append(out, &buf)
    }
}
pub unsafe fn sift_rs_f2a_opt_rebind_months(
    src: *const crate::cube::abi::SiftScopeMetaC,
    sec: *const crate::cube::abi::SiftScopeSectionC,
    dir_abs: u64,
    nmonths: u32,
    cbase: u64,
    orig_all_abs: u64,
    orig_all_len: u32,
    new_all_rel: u32,
    new_all_len: u32,
    opt: *mut SiftOptWritersC,
    blk: *mut c_void,
    mdir_rel_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut cells = vec![SiftScopeMonthCellC::default(); nmonths as usize];
        if nmonths > 0 {
            sift_f2a_bytes_read(
                sec,
                dir_abs,
                u64::from(nmonths) * (size_of::<SiftScopeMonthCellC>() as u64),
                cells.as_mut_ptr().cast(),
            )?;
        }
        let mut cur_len = crate::c::sift_host_stringinfo_len(blk.cast()) as u32;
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
                opt_rebind_cube_vec(
                    &mut out_buf,
                    src,
                    sec,
                    cbase + u64::from(cell.cube_off),
                    cell.cube_len,
                    opt,
                )?;
            }
            let wrote = (out_buf.len() - before) as u32;
            cell.cube_off = cat;
            cell.cube_len = wrote;
            cur_len += wrote;
        }
        let mdir_rel = cur_len;
        if !cells.is_empty() {
            let cbytes = sift_pg_base::guard::opt_slice(
                cells.as_ptr().cast::<u8>(),
                cells.len() * size_of::<SiftScopeMonthCellC>(),
            );
            out_buf.extend_from_slice(cbytes);
        }
        let st = si_append(blk, &out_buf);
        if st.is_ok() {
            *mdir_rel_out = mdir_rel;
        }
        st
    }
}
