use super::frames::read_sub_lens;
use super::*;
use sift_pg_base::zero::FromZeros;
pub fn sift_opt_get_extrema(cr: &mut WireCurC, mn: &mut i64, mx: &mut i64, float_bits: bool) {
    if float_bits {
        let mut b1 = [0u8; 8];
        let mut b2 = [0u8; 8];
        cr.get_bytes(&mut b1);
        cr.get_bytes(&mut b2);
        *mn = i64::from_ne_bytes(b1);
        *mx = i64::from_ne_bytes(b2);
    } else {
        let v1 = wire_unzig(cr.get_var());
        let v2 = wire_unzig(cr.get_var());
        *mn = v1;
        *mx = v2;
    }
}
pub unsafe fn sift_opt_get_dim_head(
    c: &mut WireCurC,
    a: *mut SiftScopeCubeAccC,
    i: u32,
) -> *mut SiftScopeDimC {
    unsafe {
        let (cr, ar) = (c, &mut *a);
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
            (*d_ptr).nk = def.nd;
        }
        let nk = u32::from((*d_ptr).nk);
        let ng = cr.get_var();
        let ovf = cr.get_u8() != 0;
        (*d_ptr).overflow = ovf;
        if cr.bad || ng > u64::from(sift_dim_limit(&*d_ptr)) {
            cr.bad = true;
            return ptr::null_mut();
        }
        if ng > 0 {
            sift_dim_size(a, &mut *d_ptr, ng as u32);
        }
        let (sh, dref) = (&(*a).shape, &*d_ptr);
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
                    let delta = cr.get_var();
                    *key = prev.wrapping_add(if nk == 1 {
                        delta as i64
                    } else {
                        wire_unzig(delta)
                    });
                }
            }
            previous = keys;
        }
        for g in 0..(ng as u32) {
            let cnt = cr.get_var();
            *rec_cnt_mut(dim_rec(sh, dref, g), nk) = cnt;
        }
        d_ptr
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
        for g in 0..dr.ngroups {
            if cr.bad {
                break;
            }
            let gm = &mut *rec_m_mut(dim_rec(&ar.shape, dr, g), nk).add(mi);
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
                let rec = dim_rec(&ar.shape, dr, g);
                if (*rec_m_mut(rec, nk).add(mi)).nn == 0 {
                    continue;
                }
                let ext = &mut *rec_ext_mut(&ar.shape, rec, nk).add(mi);
                sift_opt_get_extrema(&mut *cr, &mut ext.min, &mut ext.max, float_bits && is_flt);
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
                    let rec = dim_rec(&ar.shape, dr, g);
                    let nn = (*rec_m_mut(rec, nk).add(mi)).nn;
                    if nn == 0 {
                        continue;
                    }
                    let v = cr.get_var();
                    if v > nn {
                        cr.bad = true;
                    }
                    if ar.shape.dim_bins {
                        (*rec_bins_mut(&ar.shape, rec, nk).add(ord)).bin_n[b] = v;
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
) {
    unsafe {
        let d = sift_opt_get_dim_head(&mut *c, a, i);
        if d.is_null() {
            return;
        }
        let (cr, ar, dr) = (&mut *c, &*a, &*d);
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
                let rec = dim_rec(&ar.shape, dr, g);
                let cnt = *rec_cnt_mut(rec, nk);
                let nn = cr.get_var().wrapping_add(1);
                if nn == 0 || nn > cnt {
                    cr.bad = true;
                }
                (*rec_m_mut(rec, nk).add(m as usize)).nn = nn;
            }
            sift_opt_get_dim_meas_tail(cr, a, d, m, wire_dim_bins, float_bits, ext_mode);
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
            sift_opt_get_dim_sparse(sub, a, i, has_wbm, true, ext_mode);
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut h, mut hlen) = (SiftScopeCubeHeaderC::default(), 0u32);
        let hdr_ok = sift_pg_base::try_status!(
            value,
            scube_read_header_inner(sec, off, len, &mut h, &mut hlen, err)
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
            crate::f2::cube::bytes_view(sec, off, u64::from(len), err)
        );
        let mut status = SiftStatus::Ok;
        let all_need = crate::f2::cube::delta::need_all_mask();
        if (h.flags & (SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)) == 0 {
            if dst_opt.is_null() {
                let sl = slice::from_raw_parts(bytes.cast::<u8>(), len as usize);
                out.extend_from_slice(sl);
            } else {
                let mut c: SiftScopeCubeAccC = FromZeros::new_zeroed();
                match scube_read_ext_inner(src, sec, off, len, all_need, &raw mut c, err) {
                    Ok(true) => {
                        status = scube_write_ex_vec(out, &c, dst_opt, SIFT_EXT_TOP2_MIN_ROWS, err);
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
                    status = scube_write_ex_vec(out, &c, ptr::null_mut(), 2, err);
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
                    let body = slice::from_raw_parts(bytes.cast::<u8>(), body_end as usize);
                    out.extend_from_slice(body);
                    put_u8(out, dmask);
                    out.extend_from_slice(&gmask.to_ne_bytes());
                    let dopt = &mut *dst_opt;
                    if (h.flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0 && dmask != 0 {
                        status = rebind_one_opt_frame(RebindOneOptFrameArgs {
                            src,
                            magic: SIFT_OPT_STREAM_MAGIC_DSET,
                            ord: dord as u32,
                            is_dset: true,
                            dst_stream: &mut dopt.dset,
                            out,
                            missing_msg: "scope opt rebind: missing dset frame",
                            err,
                        });
                    }
                    if status.is_ok() && (h.flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0 && gmask != 0 {
                        status = rebind_one_opt_frame(RebindOneOptFrameArgs {
                            src,
                            magic: SIFT_OPT_STREAM_MAGIC_GROUP,
                            ord: gord as u32,
                            is_dset: false,
                            dst_stream: &mut dopt.group,
                            out,
                            missing_msg: "scope opt rebind: missing group frame",
                            err,
                        });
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
    }
}
struct RebindOneOptFrameArgs<'a0, 'a1, 'a2> {
    src: *const crate::cube::abi::SiftScopeMetaC,
    magic: u32,
    ord: u32,
    is_dset: bool,
    dst_stream: &'a0 mut SiftOptStreamWriterC,
    out: &'a1 mut Vec<u8>,
    missing_msg: &'a2 str,
    err: *mut SiftErrBuf,
}
unsafe fn rebind_one_opt_frame(
    RebindOneOptFrameArgs {
        src,
        magic,
        ord,
        is_dset,
        dst_stream,
        out,
        missing_msg,
        err,
    }: RebindOneOptFrameArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let (mut fbuf, mut flen) = (ptr::null_mut(), 0u32);
        match opt_stream_read_frame_inner(OptStreamReadFrameInnerArgs {
            m: src,
            expect_magic: magic,
            ordinal: ord,
            is_dset,
            count_stats: false,
            buf_out: &mut fbuf,
            len_out: &mut flen,
            err,
        }) {
            Ok(true) => {
                let fsl = if flen == 0 {
                    &[][..]
                } else {
                    slice::from_raw_parts(fbuf.cast::<u8>(), flen as usize)
                };
                let app = opt_stream_append_inner(dst_stream, fsl, err);
                pfree(fbuf);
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
}
pub unsafe fn sift_rs_f2a_opt_rebind_cube(
    out: *mut c_void,
    src: *const crate::cube::abi::SiftScopeMetaC,
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    len: u32,
    dst_opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut buf = Vec::new();
        crate::try_status!(opt_rebind_cube_vec(
            &mut buf, src, sec, off, len, dst_opt, err
        ));
        si_append(out, &buf, err)
    }
}
#[derive(Debug)]
pub struct SiftRsF2aOptRebindMonthsArgs<'a0, 'a1> {
    pub src: *const crate::cube::abi::SiftScopeMetaC,
    pub sec: *const crate::cube::abi::SiftScopeSectionC,
    pub dir_abs: u64,
    pub nmonths: u32,
    pub cbase: u64,
    pub orig_all_abs: u64,
    pub orig_all_len: u32,
    pub new_all_rel: u32,
    pub new_all_len: u32,
    pub opt: *mut SiftOptWritersC,
    pub blk: *mut c_void,
    pub mdir_rel_out: &'a0 mut u32,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_rs_f2a_opt_rebind_months(
    SiftRsF2aOptRebindMonthsArgs {
        src,
        sec,
        dir_abs,
        nmonths,
        cbase,
        orig_all_abs,
        orig_all_len,
        new_all_rel,
        new_all_len,
        opt,
        blk,
        mdir_rel_out,
        err,
    }: SiftRsF2aOptRebindMonthsArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let mut cells = vec![SiftScopeMonthCellC::default(); nmonths as usize];
        if nmonths > 0 {
            crate::try_status!(sift_f2a_bytes_read(
                sec,
                dir_abs,
                u64::from(nmonths) * (size_of::<SiftScopeMonthCellC>() as u64),
                cells.as_mut_ptr().cast::<c_void>(),
                err,
            ));
        }
        let mut cur_len = crate::c::sift_host_stringinfo_len(blk) as u32;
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
                crate::try_status!(opt_rebind_cube_vec(
                    &mut out_buf,
                    src,
                    sec,
                    cbase + u64::from(cell.cube_off),
                    cell.cube_len,
                    opt,
                    err,
                ));
            }
            let wrote = (out_buf.len() - before) as u32;
            cell.cube_off = cat;
            cell.cube_len = wrote;
            cur_len += wrote;
        }
        let mdir_rel = cur_len;
        if !cells.is_empty() {
            let cbytes = slice::from_raw_parts(
                cells.as_ptr().cast::<u8>(),
                cells.len() * size_of::<SiftScopeMonthCellC>(),
            );
            out_buf.extend_from_slice(cbytes);
        }
        let st = si_append(blk, &out_buf, err);
        if st.is_ok() {
            *mdir_rel_out = mdir_rel;
        }
        st
    }
}
