/// Decodes external dset/group masks and ordinals from a cube tail.
///
/// # Safety
/// `tail` must be valid for `tail_len` bytes when `tail_len > 0`.
pub(crate) unsafe fn decode_ext_tail(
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

unsafe fn get_columns(
    c: &mut WireCurC,
    a: *mut SiftScopeCubeAccC,
    d: *mut SiftScopeDimC,
    wire_dim_bins: bool,
    ext_mode: u8,
) {
    // SAFETY: `a` and `d` are valid.
    let (ar, dr) = unsafe { (&*a, &*d) };
    let nk = u32::from(dr.nk);
    for m in 0..u32::from(ar.shape.nmeas) {
        if c.bad {
            break;
        }
        for g in 0..dr.ngroups {
            // SAFETY: `g < dr.ngroups`.
            let rec = unsafe { dim_rec(&ar.shape, dr, g) };
            // SAFETY: reads row count.
            let count = unsafe { *rec_cnt_mut(rec, nk) };
            let nn = c.get_var();
            if nn > count {
                c.bad = true;
            }
            // SAFETY: `m < nmeas`.
            unsafe { (*rec_m_mut(rec, nk).add(m as usize)).nn = nn };
        }
        // SAFETY: decodes measure tail.
        unsafe { sift_opt_get_dim_meas_tail(c, a, d, m, wire_dim_bins, false, ext_mode) };
    }
}

unsafe fn get_dim(
    c: &mut WireCurC,
    a: *mut SiftScopeCubeAccC,
    i: u32,
    flags: u16,
    wire_dim_bins: bool,
) {
    // SAFETY: reads dim header.
    let d = unsafe { sift_opt_get_dim_head(c, a, i) };
    if d.is_null() {
        return;
    }
    if (flags & SIFT_SCUBE_COLUMNS) != 0 {
        // SAFETY: reads columnar dim layout.
        unsafe { get_columns(c, a, d, wire_dim_bins, ext_wire_mode(flags)) };
        return;
    }
    // SAFETY: `a` and `d` are valid.
    let (ar, dr) = unsafe { (&*a, &*d) };
    let nk = u32::from(dr.nk);
    let ng = dr.ngroups;
    let nmeas = u32::from(ar.shape.nmeas);
    for g in 0..ng {
        // SAFETY: `g < ng`.
        let rec = unsafe { dim_rec(&ar.shape, dr, g) };
        // SAFETY: record pointers follow `sift_rec_*` layout.
        let gm = unsafe { rec_m_mut(rec, nk) };
        let ext = if ar.shape.minmax {
            // SAFETY: `minmax` is true.
            unsafe { rec_ext_mut(&ar.shape, rec, nk) }
        } else {
            ptr::null_mut()
        };
        let bins = if ar.shape.dim_bins {
            // SAFETY: `dim_bins` is true.
            unsafe { rec_bins_mut(&ar.shape, rec, nk) }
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
                // SAFETY: `mi < nmeas`.
                let gmp = unsafe { &mut *gm.add(mi) };
                gmp.nn = nn;
                if mm_test(ar.shape.float_meas, m) {
                    let mut b = [0u8; 8];
                    c.get_bytes(&mut b);
                    gmp.val.sum_f = f64::from_ne_bytes(b);
                } else {
                    gmp.val.sum = i128_to_a8(wire_unzig128(c.get_var128()));
                }
                if !ext.is_null() {
                    // SAFETY: `mi < nmeas`.
                    let ep = unsafe { &mut *ext.add(mi) };
                    ep.min = wire_unzig(c.get_var());
                    ep.max = wire_unzig(c.get_var());
                }
                if wire_dim_bins && mm_test(ar.shape.bin_meas, m) {
                    let gb = if !bins.is_null() {
                        // SAFETY: `ord < shape_nbins`.
                        unsafe { bins.add(shape_bin_ord(&ar.shape, m) as usize) }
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
                            // SAFETY: `gb` is valid.
                            unsafe { (*gb).bin_n[b] = bv };
                        }
                    }
                }
            }
        } else {
            for m in 0..nmeas {
                let mi = m as usize;
                let nn = c.get_var();
                let s128 = wire_unzig128(c.get_var128());
                // SAFETY: `mi < nmeas`.
                let gmp = unsafe { &mut *gm.add(mi) };
                gmp.nn = nn;
                if mm_test(ar.shape.float_meas, m) {
                    let mut b = [0u8; 8];
                    c.get_bytes(&mut b);
                    gmp.val.sum_f = f64::from_ne_bytes(b);
                } else {
                    gmp.val.sum = i128_to_a8(s128);
                }
                if !ext.is_null() {
                    // SAFETY: `mi < nmeas`.
                    let ep = unsafe { &mut *ext.add(mi) };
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

unsafe fn get_dsets(c: &mut WireCurC, a: *mut SiftScopeCubeAccC, signed64: bool) {
    // SAFETY: `a` is valid.
    let ndsets = unsafe { u32::from((*a).shape.ndsets) };
    for d in 0..ndsets {
        // SAFETY: reads distinct set `d`.
        if !unsafe { sift_opt_get_one_dset(c, a, d, signed64) } {
            c.bad = true;
            return;
        }
    }
}

unsafe fn get_payload(
    p: *const c_char,
    len: u32,
    h: &SiftScopeCubeHeaderC,
    a: *mut SiftScopeCubeAccC,
    m: *const c_void,
    want_dsets: u8,
    want_dim_bins: bool,
) -> bool {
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

    // SAFETY: zeroes `*a` and allocates leaf array.
    unsafe {
        ptr::write_bytes(a, 0, 1);
        (*a).shape = s;
        (*a).leaf = palloc(usize::from(s.nmeas) * size_of::<SiftScopeLeafAggC>(), true)
            .cast::<SiftScopeLeafAggC>();
        (*a).row_count = h.row_count;
    }
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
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
    if ext_groups && !m.is_null() {
        let mut nrollups_meta = 0u8;
        let mut rdefs = [SiftScopeRollupDefC::default(); SIFT_SCOPE_ROLLUPS_CAP];
        // SAFETY: queries rollup definitions from `SiftScopeMeta`.
        unsafe { sift_f2a_meta_rollups_info(m, &mut nrollups_meta, rdefs.as_mut_ptr()) };
        if nrollups_meta == s.nrollups {
            for (r, def) in rdefs.iter().enumerate().take(usize::from(s.nrollups)) {
                ar.shape.rollup[r] = *def;
                ar.rollup[r].nk = def.nd;
            }
        }
    }
    let nulls = get_null_leaves(&mut c, h, &mut ar.shape);
    for mi in 0..u32::from(s.nmeas) {
        if c.bad {
            break;
        }
        // SAFETY: `mi < s.nmeas`.
        let l = unsafe { &mut *ar.leaf.add(mi as usize) };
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
    ar.shape.dim_bins = wire_dim_bins && want_dim_bins && mm_any(ar.shape.bin_meas);
    if !ext_groups {
        let ndall = u32::from(s.ndims) + u32::from(s.nrollups);
        for i in 0..ndall {
            if c.bad {
                break;
            }
            if float_bits && (h.flags & SIFT_SCUBE_COLUMNS) != 0 {
                // SAFETY: reads sparse columnar dim.
                unsafe {
                    sift_opt_get_dim_sparse(
                        &mut c,
                        a,
                        i,
                        wire_dim_bins,
                        true,
                        ext_wire_mode(h.flags),
                    );
                }
            } else {
                // SAFETY: reads legacy dim.
                unsafe { get_dim(&mut c, a, i, h.flags, wire_dim_bins) };
            }
        }
    }
    if !c.bad && (h.flags & SIFT_SCUBE_HAS_DSETS) != 0 {
        ar.shape.ndsets = c.get_u8();
        if ar.shape.ndsets == 0 || usize::from(ar.shape.ndsets) > SIFT_SCOPE_DSETS_CAP {
            c.bad = true;
        } else if inline_dsets {
            if want_dsets != 0 {
                // SAFETY: decodes inline dsets.
                unsafe { get_dsets(&mut c, a, float_bits) };
            } else {
                ar.partial = true;
            }
        }
    }
    if c.bad || ((!inline_dsets || want_dsets != 0) && c.p != c.end) {
        // SAFETY: cleans up on corruption.
        unsafe { sift_scube_free(a) };
        return false;
    }
    true
}

pub(crate) unsafe fn scube_read_header_inner(
    s: *const c_void,
    off: u64,
    len: u32,
    h: &mut SiftScopeCubeHeaderC,
    hdr_len: &mut u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `s` is valid.
    let slen = unsafe { sift_f2a_section_len(s) };
    if (len as usize) < size_of::<u16>() || off > slen || u64::from(len) > slen - off {
        return Ok(false);
    }
    let mut flags = 0u16;
    // SAFETY: reads 2-byte flags via `SIFT_HOST_TRY`.
    let st =
        unsafe { sift_f2a_bytes_read(s, off, 2, ptr::from_mut(&mut flags).cast::<c_void>(), err) };
    if !st.is_ok() {
        return Err(st);
    }
    if (flags & SIFT_SCUBE_COMPACT) != 0 {
        if (flags & !SIFT_SCUBE_KNOWN) != 0 || (flags & SIFT_SCUBE_LZ4) != 0 {
            return Ok(false);
        }
        let mut hbuf = [0u8; 32];
        let take = (len as usize).min(hbuf.len());
        // SAFETY: reads compact header prefix.
        let st = unsafe {
            sift_f2a_bytes_read(s, off, take as u64, hbuf.as_mut_ptr().cast::<c_void>(), err)
        };
        if !st.is_ok() {
            return Err(st);
        }
        // SAFETY: `take >= 2` so `hbuf.as_ptr().add(2)` is in bounds.
        let mut c = WireCurC::from_raw(unsafe { hbuf.as_ptr().add(2).cast::<c_char>() }, take - 2);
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
        // SAFETY: `c.p` lies within `hbuf`.
        let hlen = unsafe { c.p.offset_from(hbuf.as_ptr().cast::<c_char>()) } as u32;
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
        // SAFETY: reads fixed 24-byte header.
        let st = unsafe {
            sift_f2a_bytes_read(
                s,
                off,
                u64::from(hsz),
                ptr::from_mut(h).cast::<c_void>(),
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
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
    if (h.flags & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS))
        != 0
    {
        return Ok(h.comp_len < len - *hdr_len);
    }
    Ok(h.comp_len == len - *hdr_len)
}

/// FFI entrypoint for `sift_scube_read_header`.
///
/// # Safety
/// `s`, `h`, `hdr_len`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scube_read_header(
    s: *const c_void,
    off: u64,
    len: u32,
    h: *mut SiftScopeCubeHeaderC,
    hdr_len: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    match unsafe { scube_read_header_inner(s, off, len, &mut *h, &mut *hdr_len, err) } {
        Ok(ok) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn read_ext_kind(
    m: *const c_void,
    magic: u32,
    ord: u32,
    is_dset: bool,
    a: *mut SiftScopeCubeAccC,
    pmask: u16,
    wmask: u16,
    dim_bins: bool,
    ext_mode: u8,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if (pmask & wmask) == 0 {
        // SAFETY: `a` is valid.
        unsafe { (*a).partial = true };
        return Ok(true);
    }
    if m.is_null() {
        return Ok(false);
    }
    let mut fbuf: *mut c_char = ptr::null_mut();
    let mut flen = 0u32;
    // SAFETY: reads frame from optional stream.
    let got = unsafe {
        opt_stream_read_frame_inner(m, magic, ord, is_dset, true, &mut fbuf, &mut flen, err)?
    };
    if !got {
        return Ok(false);
    }
    let ok = if is_dset {
        // SAFETY: decodes dset frame.
        unsafe { sift_opt_get_dset_frame(fbuf, flen, a, pmask as u8, wmask as u8) }
    } else {
        // SAFETY: decodes group frame.
        unsafe { sift_opt_get_group_frame(fbuf, flen, a, pmask, wmask, dim_bins, ext_mode) }
    };
    // SAFETY: frees frame buffer.
    unsafe { pfree(fbuf.cast::<c_void>()) };
    if !ok {
        return Ok(false);
    }
    if (pmask & !wmask) != 0 {
        // SAFETY: `a` is valid.
        unsafe { (*a).partial = true };
    }
    Ok(true)
}

unsafe fn load_ext_streams(
    m: *const c_void,
    h: &SiftScopeCubeHeaderC,
    tail: *const c_char,
    tail_len: u32,
    need: SiftScopeNeedMaskC,
    a: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: decodes external reference masks and ordinals from `tail`.
    let Some((dmask, gmask, dord, gord)) = (unsafe { decode_ext_tail(tail, tail_len, h.flags) })
    else {
        return Ok(false);
    };
    let want_d = need_dset_mask(need);
    // SAFETY: `a` is valid.
    let (ndims, nrollups) =
        unsafe { (u32::from((*a).shape.ndims), u32::from((*a).shape.nrollups)) };
    let want_g = crate::f2a_cube_ffi::extrema::need_group_mask(need, ndims, nrollups);
    if (h.flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0 && dmask != 0 {
        // SAFETY: loads external dset frame.
        if !unsafe {
            read_ext_kind(
                m,
                SIFT_OPT_STREAM_MAGIC_DSET,
                dord as u32,
                true,
                a,
                u16::from(dmask),
                u16::from(want_d),
                false,
                0,
                err,
            )?
        } {
            return Ok(false);
        }
    }
    if (h.flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0 && gmask != 0 {
        // SAFETY: loads external group frame.
        if !unsafe {
            read_ext_kind(
                m,
                SIFT_OPT_STREAM_MAGIC_GROUP,
                gord as u32,
                false,
                a,
                gmask,
                want_g,
                need.dim_bins,
                ext_wire_mode(h.flags),
                err,
            )?
        } {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) unsafe fn scube_read_ext_inner(
    m: *const c_void,
    s: *const c_void,
    off: u64,
    mut len: u32,
    need: SiftScopeNeedMaskC,
    a: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut h = SiftScopeCubeHeaderC::default();
    let mut hlen = 0u32;
    // SAFETY: reads cube header.
    if !unsafe { scube_read_header_inner(s, off, len, &mut h, &mut hlen, err)? } {
        return Ok(false);
    }
    len -= hlen;
    let want_d = need_dset_mask(need);
    let read_tail = (h.flags & (SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)) != 0
        || (want_d != 0 && (h.flags & SIFT_SCUBE_DSET_FRAME) != 0);
    let view_len = if read_tail { len } else { h.comp_len };
    // SAFETY: views section bytes.
    let (owned, p) = unsafe {
        crate::f2a_cube_ffi::bytes_view(s, off + u64::from(hlen), u64::from(view_len), err)?
    };
    let mut ok = if (h.flags & SIFT_SCUBE_LZ4) == 0 {
        if h.comp_len == h.raw_len {
            // SAFETY: `p` spans `h.raw_len` bytes.
            unsafe { get_payload(p, h.raw_len, &h, a, m, want_d, need.dim_bins) }
        } else {
            false
        }
    } else if h.comp_len == 0 || h.comp_len >= h.raw_len || h.raw_len / 255 > h.comp_len {
        false
    } else {
        let rst = require_lz4(err);
        if !rst.is_ok() {
            if !owned.is_null() {
                // SAFETY: frees view buffer.
                unsafe { pfree(owned.cast::<c_void>()) };
            }
            return Err(rst);
        }
        let mut raw = vec![0u8; h.raw_len as usize];
        // SAFETY: `p` spans `h.comp_len` bytes.
        let src = unsafe { slice::from_raw_parts(p.cast::<u8>(), h.comp_len as usize) };
        if lz4_decompress_exact(src, &mut raw) {
            // SAFETY: `raw` spans `h.raw_len` bytes.
            unsafe {
                get_payload(
                    raw.as_ptr().cast::<c_char>(),
                    h.raw_len,
                    &h,
                    a,
                    m,
                    want_d,
                    need.dim_bins,
                )
            }
        } else {
            false
        }
    };
    let mut res = Ok(ok);
    if ok && (h.flags & (SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)) != 0 {
        // SAFETY: `h.comp_len <= len`.
        let tail = unsafe { p.add(h.comp_len as usize) };
        // SAFETY: loads external streams.
        match unsafe { load_ext_streams(m, &h, tail, len - h.comp_len, need, a, err) } {
            Ok(v) => {
                ok = v;
                if !ok {
                    // SAFETY: cleans up on error.
                    unsafe { sift_scube_free(a) };
                }
                res = Ok(ok);
            }
            Err(st) => {
                // SAFETY: cleans up on error.
                unsafe { sift_scube_free(a) };
                res = Err(st);
            }
        }
    } else if ok && (h.flags & SIFT_SCUBE_DSET_FRAME) != 0 {
        if want_d != 0 {
            // SAFETY: `h.comp_len <= len`.
            let mut cur = WireCurC::from_raw(
                unsafe { p.add(h.comp_len as usize) },
                (len - h.comp_len) as usize,
            );
            // SAFETY: decodes trailing dset frame.
            unsafe { get_dsets(&mut cur, a, (h.flags & SIFT_SCUBE_FLOAT_BITS) != 0) };
            ok = !cur.bad && cur.p == cur.end;
            if !ok {
                // SAFETY: cleans up on corruption.
                unsafe { sift_scube_free(a) };
            }
            res = Ok(ok);
        } else {
            // SAFETY: `a` is valid.
            unsafe { (*a).partial = true };
        }
    }
    if !owned.is_null() {
        // SAFETY: frees view buffer.
        unsafe { pfree(owned.cast::<c_void>()) };
    }
    res
}

/// FFI entrypoint for `sift_scube_read_ext`.
///
/// # Safety
/// `s`, `a`, and `ok_out` must be valid; `m` may be null.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scube_read_ext(
    m: *const c_void,
    s: *const c_void,
    off: u64,
    len: u32,
    need: SiftScopeNeedMaskC,
    a: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `scube_read_ext_inner`.
    match unsafe { scube_read_ext_inner(m, s, off, len, need, a, err) } {
        Ok(ok) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
