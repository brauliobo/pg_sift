pub(crate) fn decode_ext_tail(
    tail: *const c_char,
    tail_len: u32,
    flags: u16,
) -> Option<(u8, u16, u64, u64)> {
    let mut c = WireCurC::from_raw(tail, tail_len as usize);
    let dmask = c.get_u8();
    let mut gmb = [0u8; 2];
    c.get_bytes(&mut gmb);
    let gmask = u16::from_ne_bytes(gmb);
    let dord = if (flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0 && dmask != 0 {
        c.get_var()
    } else {
        0
    };
    let gord = if (flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0 && gmask != 0 {
        c.get_var()
    } else {
        0
    };
    if c.bad || c.p != c.end {
        None
    } else {
        Some((dmask, gmask, dord, gord))
    }
}
use super::*;
use core::cell::RefCell;

sift_pg_base::pg_backend_local! {
    static SCUBE_READ_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}
unsafe fn get_columns(
    c: &mut WireCurC,
    a: *mut SiftScopeCubeAccC,
    d: *mut SiftScopeDimC,
    wire_dim_bins: bool,
    ext_mode: u8,
) {
    unsafe {
        let (ar, dr) = (&*a, &*d);
        let nk = u32::from(dr.nk);
        for m in 0..u32::from(ar.shape.nmeas) {
            if c.bad {
                break;
            }
            for g in 0..dr.ngroups {
                let rec = dim_rec(&ar.shape, dr, g);
                let count = *rec_cnt_mut(rec, nk);
                let nn = c.get_var();
                if nn > count {
                    c.bad = true;
                }
                (*rec_m_mut(rec, nk).add(m as usize)).nn = nn;
            }
            sift_opt_get_dim_meas_tail(c, a, d, m, wire_dim_bins, false, ext_mode);
        }
    }
}
unsafe fn get_dim(
    c: &mut WireCurC,
    a: *mut SiftScopeCubeAccC,
    i: u32,
    flags: u16,
    wire_dim_bins: bool,
) {
    unsafe {
        let d = sift_opt_get_dim_head(c, a, i);
        if d.is_null() {
            return;
        }
        if (flags & SIFT_SCUBE_COLUMNS) != 0 {
            get_columns(c, a, d, wire_dim_bins, ext_wire_mode(flags));
            return;
        }
        let (ar, dr) = (&*a, &*d);
        let (nk, ng, nmeas) = (u32::from(dr.nk), dr.ngroups, u32::from(ar.shape.nmeas));
        for g in 0..ng {
            let rec = dim_rec(&ar.shape, dr, g);
            let gm = rec_m_mut(rec, nk);
            let ext = if ar.shape.minmax {
                rec_ext_mut(&ar.shape, rec, nk)
            } else {
                ptr::null_mut()
            };
            let bins = if ar.shape.dim_bins {
                rec_bins_mut(&ar.shape, rec, nk)
            } else {
                ptr::null_mut()
            };
            if (flags & SIFT_SCUBE_SPARSE_DIM) != 0 {
                let nn_mask = c.get_var();
                if c.bad || (nmeas < 64 && nn_mask >= (1u64 << nmeas)) {
                    c.bad = true;
                    return;
                }
                for m in 0..nmeas {
                    if (nn_mask & (1u64 << m)) == 0 {
                        continue;
                    }
                    let mi = m as usize;
                    let nn = c.get_var();
                    if nn == 0 {
                        c.bad = true;
                        return;
                    }
                    let gmp = &mut *gm.add(mi);
                    gmp.nn = nn;
                    if mm_test(ar.shape.float_meas, m) {
                        let mut b = [0u8; 8];
                        c.get_bytes(&mut b);
                        gmp.val.sum_f = f64::from_ne_bytes(b);
                    } else {
                        gmp.val.sum = i128_to_a8(wire_unzig128(c.get_var128()));
                    }
                    if !ext.is_null() {
                        let ep = &mut *ext.add(mi);
                        ep.min = wire_unzig(c.get_var());
                        ep.max = wire_unzig(c.get_var());
                    }
                    if wire_dim_bins && mm_test(ar.shape.bin_meas, m) {
                        let gb = if !bins.is_null() {
                            bins.add(shape_bin_ord(&ar.shape, m) as usize)
                        } else {
                            ptr::null_mut()
                        };
                        for b in 0..5 {
                            let bv = c.get_var();
                            if c.bad || bv > gmp.nn {
                                c.bad = true;
                                return;
                            }
                            if !gb.is_null() {
                                (*gb).bin_n[b] = bv;
                            }
                        }
                    }
                }
            } else {
                for m in 0..nmeas {
                    let mi = m as usize;
                    let nn = c.get_var();
                    let s128 = wire_unzig128(c.get_var128());
                    let gmp = &mut *gm.add(mi);
                    gmp.nn = nn;
                    if mm_test(ar.shape.float_meas, m) {
                        let mut b = [0u8; 8];
                        c.get_bytes(&mut b);
                        gmp.val.sum_f = f64::from_ne_bytes(b);
                    } else {
                        gmp.val.sum = i128_to_a8(s128);
                    }
                    if !ext.is_null() {
                        let ep = &mut *ext.add(mi);
                        ep.min = wire_unzig(c.get_var());
                        ep.max = wire_unzig(c.get_var());
                    }
                }
            }
            if c.bad {
                return;
            }
        }
    }
}
unsafe fn get_dsets(c: &mut WireCurC, a: *mut SiftScopeCubeAccC, signed64: bool) {
    unsafe {
        let ndsets = u32::from((*a).shape.ndsets);
        for d in 0..ndsets {
            if !sift_opt_get_one_dset(c, a, d, signed64) {
                c.bad = true;
                return;
            }
        }
    }
}
unsafe fn get_payload(
    p: *const c_char,
    len: u32,
    h: &SiftScopeCubeHeaderC,
    a: *mut SiftScopeCubeAccC,
    m: *const crate::cube::abi::SiftScopeMetaC,
    want_dsets: u8,
    need: SiftScopeNeedMaskC,
) -> bool {
    unsafe {
        let mut c = WireCurC::from_raw(p, len as usize);
        let wire_dim_bins = (h.flags & SIFT_SCUBE_DIM_BINS) != 0;
        let float_bits = (h.flags & SIFT_SCUBE_FLOAT_BITS) != 0;
        let ext_groups = (h.flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0;
        let ext_dsets = (h.flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0;
        let inline_dsets = (h.flags & SIFT_SCUBE_HAS_DSETS) != 0
            && !ext_dsets
            && (h.flags & SIFT_SCUBE_DSET_FRAME) == 0;
        let s = SiftScopeShapeC {
            nmeas: h.nleaf_aggs,
            ndims: h.ndims,
            nrollups: h.nrollups as u8,
            minmax: (h.flags & SIFT_SCUBE_MINMAX) != 0,
            ..SiftScopeShapeC::default()
        };
        *a = sift_pg_base::zero::FromZeros::new_zeroed();
        (*a).shape = s;
        (*a).leaf = palloc(usize::from(s.nmeas) * size_of::<SiftScopeLeafAggC>(), true)
            .cast::<SiftScopeLeafAggC>();
        (*a).row_count = h.row_count;
        let ar = &mut *a;
        if (h.flags & SIFT_SCUBE_COMPACT) != 0 {
            get_time_compact(&mut c, &mut ar.has_time, &mut ar.time_min, &mut ar.time_max);
        } else {
            ar.has_time = c.get_u8() != 0;
            let mut b = [0u8; 16];
            c.get_bytes(&mut b);
            ar.time_min = i64::from_ne_bytes(b[0..8].try_into().unwrap_or([0; 8]));
            ar.time_max = i64::from_ne_bytes(b[8..16].try_into().unwrap_or([0; 8]));
        }
        if (h.flags & SIFT_SCUBE_EXTREMA_COUNTS) != 0 {
            get_time_counts(&mut c, ar);
        }
        for d in 0..usize::from(s.ndims) {
            ar.dim[d].nk = 1;
        }
        let mut rollups_known = s.nrollups == 0;
        if s.nrollups > 0 && !m.is_null() {
            let mut nrollups_meta = 0u8;
            let mut rdefs = [SiftScopeRollupDefC::default(); SIFT_SCOPE_ROLLUPS_CAP];
            sift_f2a_meta_rollups_info(m, &mut nrollups_meta, rdefs.as_mut_ptr());
            if nrollups_meta == s.nrollups {
                for (r, def) in rdefs.iter().enumerate().take(usize::from(s.nrollups)) {
                    ar.shape.rollup[r] = *def;
                    ar.rollup[r].nk = def.nd;
                }
                rollups_known = true;
            }
        }
        let nulls = get_null_leaves(&mut c, h, &mut ar.shape);
        for mi in 0..u32::from(s.nmeas) {
            if c.bad {
                break;
            }
            let l = &mut *ar.leaf.add(mi as usize);
            get_leaf(&mut c, l, &mut ar.shape, mi, nulls, h.row_count, float_bits);
        }
        if !c.bad && (h.flags & SIFT_SCUBE_EXTREMA_COUNTS) != 0 {
            get_leaf_ext_counts(&mut c, ar);
        }
        if !c.bad && (h.flags & SIFT_SCUBE_EXTREMA_TOP2) != 0 {
            get_leaf_ext_top2(&mut c, ar);
        }
        if wire_dim_bins && !mm_any(ar.shape.bin_meas) {
            c.bad = true;
        }
        ar.shape.dim_bins = wire_dim_bins && need.dim_bins && mm_any(ar.shape.bin_meas);
        let mut skipped_tail = false;
        if !ext_groups {
            let ndall = u32::from(s.ndims) + u32::from(s.nrollups);
            let want_g = crate::f2::cube::extrema::need_group_mask(
                need,
                u32::from(s.ndims),
                u32::from(s.nrollups),
            );
            let want_meas = mm_or(need.meas_mask, need.map_mask);
            let all_g = if ndall >= 16 {
                u16::MAX
            } else {
                (1u16 << ndall) - 1
            };
            if (want_g & all_g) != all_g
                || (want_g != 0 && mm_any(mm_andnot(mm_low_bits(u32::from(s.nmeas)), want_meas)))
                || (wire_dim_bins && !need.dim_bins)
            {
                ar.partial = true;
            }
            let can_break = !inline_dsets && rollups_known;
            for i in 0..ndall {
                if c.bad {
                    break;
                }
                if can_break && (want_g >> i) == 0 {
                    skipped_tail = true;
                    break;
                }
                let want_i = ((want_g >> i) & 1) != 0;
                if float_bits && (h.flags & SIFT_SCUBE_COLUMNS) != 0 {
                    if want_i {
                        sift_opt_get_dim_sparse(
                            &mut c,
                            a,
                            i,
                            wire_dim_bins,
                            true,
                            ext_wire_mode(h.flags),
                            want_meas,
                        );
                    } else {
                        sift_opt_skip_dim_sparse(
                            &mut c,
                            a,
                            i,
                            wire_dim_bins,
                            true,
                            ext_wire_mode(h.flags),
                        );
                    }
                } else {
                    get_dim(&mut c, a, i, h.flags, wire_dim_bins);
                }
            }
        }
        if !c.bad && (h.flags & SIFT_SCUBE_HAS_DSETS) != 0 {
            if skipped_tail {
                if len == 0 || c.p >= c.end {
                    c.bad = true;
                } else {
                    ar.shape.ndsets = *p.add(len as usize - 1) as u8;
                    if ar.shape.ndsets == 0 || usize::from(ar.shape.ndsets) > SIFT_SCOPE_DSETS_CAP {
                        c.bad = true;
                    }
                }
            } else {
                ar.shape.ndsets = c.get_u8();
                if ar.shape.ndsets == 0 || usize::from(ar.shape.ndsets) > SIFT_SCOPE_DSETS_CAP {
                    c.bad = true;
                } else if inline_dsets {
                    if want_dsets != 0 {
                        get_dsets(&mut c, a, float_bits);
                    } else {
                        ar.partial = true;
                    }
                }
            }
        }
        if c.bad || (!skipped_tail && (!inline_dsets || want_dsets != 0) && c.p != c.end) {
            sift_scube_free(a);
            return false;
        }
        true
    }
}
pub(crate) unsafe fn scube_read_header_inner(
    s: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    len: u32,
    h: &mut SiftScopeCubeHeaderC,
    hdr_len: &mut u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let slen = sift_f2a_section_len(s);
        if (len as usize) < size_of::<u16>() || off > slen || u64::from(len) > slen - off {
            return Ok(false);
        }
        let mut hbuf = [0u8; 32];
        let take = (len as usize).min(hbuf.len());
        sift_f2a_bytes_read(s, off, take as u64, hbuf.as_mut_ptr().cast())?;
        let flags = u16::from_ne_bytes([hbuf[0], hbuf[1]]);
        if (flags & SIFT_SCUBE_COMPACT) != 0 {
            if (flags & !SIFT_SCUBE_KNOWN) != 0 || (flags & SIFT_SCUBE_LZ4) != 0 {
                return Ok(false);
            }
            let mut c = WireCurC::from_raw(hbuf.as_ptr().add(2).cast::<c_char>(), take - 2);
            *h = SiftScopeCubeHeaderC::default();
            h.flags = flags;
            h.nleaf_aggs = u16::from(c.get_u8());
            let dr = c.get_u8();
            h.ndims = u16::from(dr >> 4);
            h.nrollups = u16::from(dr & 0x0F);
            let rc = c.get_var();
            let mut cl = if (flags
                & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS))
                != 0
            {
                c.get_var()
            } else {
                0
            };
            if c.bad {
                return Ok(false);
            }
            let hlen = c.p.offset_from(hbuf.as_ptr().cast::<c_char>()) as u32;
            if hlen > len {
                return Ok(false);
            }
            h.row_count = rc;
            if (flags
                & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS))
                == 0
            {
                cl = u64::from(len - hlen);
            }
            if cl > u64::from(u32::MAX) {
                return Ok(false);
            }
            h.comp_len = cl as u32;
            h.raw_len = cl as u32;
            *hdr_len = hlen;
        } else {
            let hsz = size_of::<SiftScopeCubeHeaderC>() as u32;
            if len < hsz {
                return Ok(false);
            }
            if (hsz as usize) <= take {
                sift_pg_base::guard::copy_opt(
                    hbuf.as_ptr(),
                    ptr::from_mut(h).cast::<u8>(),
                    hsz as usize,
                );
            } else {
                sift_f2a_bytes_read(s, off, u64::from(hsz), ptr::from_mut(h).cast())?;
            }
            *hdr_len = hsz;
        }
        if (h.flags & !SIFT_SCUBE_KNOWN) != 0
            || u32::from(h.nleaf_aggs) > SIFT_SCOPE_MEAS_CAP
            || usize::from(h.ndims) > SIFT_SCOPE_DIMS_CAP
            || usize::from(h.nrollups) > SIFT_SCOPE_ROLLUPS_CAP
            || ((h.flags & SIFT_SCUBE_HAS_ROLLUP) != 0) != (h.nrollups > 0)
        {
            return Ok(false);
        }
        if (h.flags & SIFT_SCUBE_DSET_FRAME) != 0 && (h.flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0 {
            return Ok(false);
        }
        if (h.flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0 && (h.flags & SIFT_SCUBE_HAS_DSETS) == 0 {
            return Ok(false);
        }
        if (h.flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0 && h.ndims == 0 && h.nrollups == 0 {
            return Ok(false);
        }
        if (h.flags & (SIFT_SCUBE_DIM_BINS | SIFT_SCUBE_COLUMNS)) != 0
            && ((h.flags & SIFT_SCUBE_SPARSE_DIM) == 0 || (h.ndims == 0 && h.nrollups == 0))
        {
            return Ok(false);
        }
        if (h.flags
            & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS))
            != 0
        {
            return Ok(h.comp_len < len - *hdr_len);
        }
        Ok(h.comp_len == len - *hdr_len)
    }
}
unsafe fn read_ext_kind(
    m: *const crate::cube::abi::SiftScopeMetaC,
    magic: u32,
    ord: u32,
    is_dset: bool,
    a: *mut SiftScopeCubeAccC,
    pmask: u16,
    wmask: u16,
    dim_bins: bool,
    ext_mode: u8,
    want_meas: SiftMeasMaskC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if (pmask & wmask) == 0 {
            (*a).partial = true;
            return Ok(true);
        }
        if m.is_null() {
            return Ok(false);
        }
        let (mut fbuf, mut flen) = (ptr::null_mut(), 0u32);
        let got = opt_stream_read_frame_inner(m, magic, ord, is_dset, true, &mut fbuf, &mut flen)?;
        if !got {
            return Ok(false);
        }
        let ok = if is_dset {
            sift_opt_get_dset_frame(fbuf, flen, a, pmask as u8, wmask as u8)
        } else {
            sift_opt_get_group_frame(fbuf, flen, a, pmask, wmask, dim_bins, ext_mode, want_meas)
        };
        pfree(fbuf);
        if !ok {
            return Ok(false);
        }
        if (pmask & !wmask) != 0
            || (!is_dset
                && (mm_any(mm_andnot(
                    mm_low_bits(u32::from((*a).shape.nmeas)),
                    want_meas,
                )) || (!dim_bins && mm_any((*a).shape.bin_meas))))
        {
            (*a).partial = true;
        }
        Ok(true)
    }
}
unsafe fn load_ext_streams(
    m: *const crate::cube::abi::SiftScopeMetaC,
    h: &SiftScopeCubeHeaderC,
    tail: *const c_char,
    tail_len: u32,
    need: SiftScopeNeedMaskC,
    a: *mut SiftScopeCubeAccC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let Some((dmask, gmask, dord, gord)) = decode_ext_tail(tail, tail_len, h.flags) else {
            return Ok(false);
        };
        let want_d = need_dset_mask(need);
        let (ndims, nrollups) = (u32::from((*a).shape.ndims), u32::from((*a).shape.nrollups));
        let want_g = crate::f2::cube::extrema::need_group_mask(need, ndims, nrollups);
        let want_meas = mm_or(need.meas_mask, need.map_mask);
        if (h.flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0 && dmask != 0 {
            if !read_ext_kind(
                m,
                SIFT_OPT_STREAM_MAGIC_DSET,
                dord as u32,
                true,
                a,
                u16::from(dmask),
                u16::from(want_d),
                false,
                0,
                want_meas,
            )? {
                return Ok(false);
            }
        }
        if (h.flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0 && gmask != 0 {
            if !read_ext_kind(
                m,
                SIFT_OPT_STREAM_MAGIC_GROUP,
                gord as u32,
                false,
                a,
                gmask,
                want_g,
                need.dim_bins,
                ext_wire_mode(h.flags),
                want_meas,
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub(crate) unsafe fn scube_read_ext_inner(
    m: *const crate::cube::abi::SiftScopeMetaC,
    s: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    mut len: u32,
    need: SiftScopeNeedMaskC,
    a: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let (mut h, mut hlen) = (SiftScopeCubeHeaderC::default(), 0u32);
        if !scube_read_header_inner(s, off, len, &mut h, &mut hlen)
            .map_err(|e| crate::status_of(err, Err(e)))?
        {
            return Ok(false);
        }
        len -= hlen;
        let want_d = need_dset_mask(need);
        let read_tail = (h.flags & (SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)) != 0
            || (want_d != 0 && (h.flags & SIFT_SCUBE_DSET_FRAME) != 0);
        let view_len = if read_tail { len } else { h.comp_len };
        let pay_off = off + u64::from(hlen);
        // Fast prefix-read path for non-in-memory inline uncompressed cubes when
        // only leaves or dim0 are needed: avoids reading/decompressing the unused
        // tail of multi-dim cubes from chunked storage and avoids palloc/pfree.
        if (*s).p.is_null()
            && !read_tail
            && (h.flags & (SIFT_SCUBE_LZ4 | SIFT_SCUBE_HAS_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS))
                == 0
            && h.comp_len == h.raw_len
            && (h.nrollups == 0 || !m.is_null())
        {
            let ndall = u32::from(h.ndims) + u32::from(h.nrollups);
            let want_g = crate::f2::cube::extrema::need_group_mask(
                need,
                u32::from(h.ndims),
                u32::from(h.nrollups),
            );
            let prefix_len = if want_g == 0 && h.raw_len > 4096 {
                4096u32
            } else if want_g == 1 && ndall > 1 && h.raw_len > 8192 {
                8192u32
            } else {
                h.raw_len
            };
            let mut scratch = Vec::new();
            let got = SCUBE_READ_SCRATCH.with(|cell| {
                let mut guard = cell.try_borrow_mut();
                let buf: &mut Vec<u8> = match guard.as_deref_mut() {
                    Ok(v) => v,
                    Err(_) => &mut scratch,
                };
                buf.resize(prefix_len as usize, 0);
                sift_f2a_bytes_read(s, pay_off, u64::from(prefix_len), buf.as_mut_ptr())
                    .map_err(|e| crate::status_of(err, Err(e)))?;
                if get_payload(
                    buf.as_ptr().cast::<c_char>(),
                    prefix_len,
                    &h,
                    a,
                    m,
                    want_d,
                    need,
                ) {
                    return Ok(true);
                }
                if prefix_len < h.raw_len {
                    buf.resize(h.raw_len as usize, 0);
                    sift_f2a_bytes_read(
                        s,
                        pay_off + u64::from(prefix_len),
                        u64::from(h.raw_len - prefix_len),
                        buf.as_mut_ptr().add(prefix_len as usize),
                    )
                    .map_err(|e| crate::status_of(err, Err(e)))?;
                    return Ok(get_payload(
                        buf.as_ptr().cast::<c_char>(),
                        h.raw_len,
                        &h,
                        a,
                        m,
                        want_d,
                        need,
                    ));
                }
                Ok(false)
            })?;
            return Ok(got);
        }
        let (owned, p) = crate::f2::cube::bytes_view(s, pay_off, u64::from(view_len))
            .map_err(|e| crate::status_of(err, Err(e)))?;
        let mut ok = if (h.flags & SIFT_SCUBE_LZ4) == 0 {
            if h.comp_len == h.raw_len {
                get_payload(p, h.raw_len, &h, a, m, want_d, need)
            } else {
                false
            }
        } else if h.comp_len == 0 || h.comp_len >= h.raw_len || h.raw_len / 255 > h.comp_len {
            false
        } else {
            let rst = crate::status_of(err, require_lz4());
            if !rst.is_ok() {
                if !owned.is_null() {
                    pfree(owned);
                }
                return Err(rst);
            }
            let mut raw = vec![0u8; h.raw_len as usize];
            let src = sift_pg_base::guard::opt_slice(p.cast::<u8>(), h.comp_len as usize);
            if lz4_decompress_exact(src, &mut raw) {
                get_payload(
                    raw.as_ptr().cast::<c_char>(),
                    h.raw_len,
                    &h,
                    a,
                    m,
                    want_d,
                    need,
                )
            } else {
                false
            }
        };
        let mut res = Ok(ok);
        if ok && (h.flags & (SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)) != 0 {
            let tail = p.add(h.comp_len as usize);
            match load_ext_streams(m, &h, tail, len - h.comp_len, need, a)
                .map_err(|e| crate::status_of(err, Err(e)))
            {
                Ok(v) => {
                    ok = v;
                    if !ok {
                        sift_scube_free(a);
                    }
                    res = Ok(ok);
                }
                Err(st) => {
                    sift_scube_free(a);
                    res = Err(st);
                }
            }
        } else if ok && (h.flags & SIFT_SCUBE_DSET_FRAME) != 0 {
            if want_d != 0 {
                let mut cur =
                    WireCurC::from_raw(p.add(h.comp_len as usize), (len - h.comp_len) as usize);
                get_dsets(&mut cur, a, (h.flags & SIFT_SCUBE_FLOAT_BITS) != 0);
                ok = !cur.bad && cur.p == cur.end;
                if !ok {
                    sift_scube_free(a);
                }
                res = Ok(ok);
            } else {
                (*a).partial = true;
            }
        }
        if !owned.is_null() {
            pfree(owned);
        }
        res
    }
}
pub unsafe fn sift_rs_f2a_scube_read_ext(
    m: *const crate::cube::abi::SiftScopeMetaC,
    s: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    len: u32,
    need: SiftScopeNeedMaskC,
    a: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        match scube_read_ext_inner(m, s, off, len, need, a, err) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
