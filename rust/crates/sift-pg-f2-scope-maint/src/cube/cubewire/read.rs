pub(crate) fn decode_ext_tail(tail: &[u8], flags: u16) -> Option<(u8, u16, u64, u64)> {
    let mut c = WireCursor::new(&tail);
    let dmask = c.get_u8();
    let mut gmb = [0u8; 2];
    c.get_bytes(&mut gmb);
    let gmask = u16::from_ne_bytes(gmb);
    let dord = if (flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0 && dmask != 0 { c.get_var() } else { 0 };
    let gord = if (flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0 && gmask != 0 { c.get_var() } else { 0 };
    if c.bad || !c.is_empty() { None } else { Some((dmask, gmask, dord, gord)) }
}
use super::*;
use crate::cube::abi::Section;
use core::cell::RefCell;

sift_pg_base::pg_backend_local! {
    static SCUBE_READ_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}
unsafe fn get_columns(
    c: &mut WireCursor<'_>,
    ar: &SiftScopeCubeAccC,
    dr: &SiftScopeDimC,
    wire_dim_bins: bool,
    ext_mode: u8,
) {
    unsafe {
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
            sift_opt_get_dim_meas_tail(c, ar, dr, m, wire_dim_bins, false, ext_mode);
        }
    }
}
unsafe fn get_dim(
    c: &mut WireCursor<'_>,
    a: &mut SiftScopeCubeAccC,
    i: u32,
    flags: u16,
    wire_dim_bins: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some((ar, dr)) = sift_opt_get_dim_head(c, a, i)? else {
            return Ok(());
        };
        if (flags & SIFT_SCUBE_COLUMNS) != 0 {
            get_columns(c, ar, dr, wire_dim_bins, ext_wire_mode(flags));
            return Ok(());
        }
        let (nk, ng, nmeas) = (u32::from(dr.nk), dr.ngroups, u32::from(ar.shape.nmeas));
        for g in 0..ng {
            let rec = dim_rec(&ar.shape, dr, g);
            let gm = rec_m_mut(rec, nk);
            let ext = if ar.shape.minmax { rec_ext_mut(&ar.shape, rec, nk) } else { ptr::null_mut() };
            let bins = if ar.shape.dim_bins { rec_bins_mut(&ar.shape, rec, nk) } else { ptr::null_mut() };
            if (flags & SIFT_SCUBE_SPARSE_DIM) != 0 {
                let nn_mask = c.get_var();
                if c.bad || (nmeas < 64 && nn_mask >= (1u64 << nmeas)) {
                    c.bad = true;
                    return Ok(());
                }
                for m in 0..nmeas {
                    if (nn_mask & (1u64 << m)) == 0 {
                        continue;
                    }
                    let mi = m as usize;
                    let nn = c.get_var();
                    if nn == 0 {
                        c.bad = true;
                        return Ok(());
                    }
                    let gmp = &mut sift_pg_base::guard::opt_slice_mut(gm, nmeas as usize)[mi];
                    gmp.nn = nn;
                    if mm_test(ar.shape.float_meas, m) {
                        let mut b = [0u8; 8];
                        c.get_bytes(&mut b);
                        gmp.val.sum_f = f64::from_ne_bytes(b);
                    } else {
                        gmp.val.sum = i128_to_a8(wire_unzig128(c.get_var128()));
                    }
                    if !ext.is_null() {
                        let ep = &mut sift_pg_base::guard::opt_slice_mut(ext, nmeas as usize)[mi];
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
                                return Ok(());
                            }
                            if !gb.is_null() {
                                (&mut *gb).bin_n[b] = bv;
                            }
                        }
                    }
                }
            } else {
                for m in 0..nmeas {
                    let mi = m as usize;
                    let nn = c.get_var();
                    let s128 = wire_unzig128(c.get_var128());
                    let gmp = &mut sift_pg_base::guard::opt_slice_mut(gm, nmeas as usize)[mi];
                    gmp.nn = nn;
                    if mm_test(ar.shape.float_meas, m) {
                        let mut b = [0u8; 8];
                        c.get_bytes(&mut b);
                        gmp.val.sum_f = f64::from_ne_bytes(b);
                    } else {
                        gmp.val.sum = i128_to_a8(s128);
                    }
                    if !ext.is_null() {
                        let ep = &mut sift_pg_base::guard::opt_slice_mut(ext, nmeas as usize)[mi];
                        ep.min = wire_unzig(c.get_var());
                        ep.max = wire_unzig(c.get_var());
                    }
                }
            }
            if c.bad {
                return Ok(());
            }
        }
    }
    Ok(())
}
unsafe fn get_dsets(
    c: &mut WireCursor<'_>,
    a: &mut SiftScopeCubeAccC,
    signed64: bool,
) -> Result<(), sift_host::SiftError> {
    for d in 0..u32::from(a.shape.ndsets) {
        if !unsafe { sift_opt_get_one_dset(c, a, d, signed64) }? {
            c.bad = true;
            break;
        }
    }
    Ok(())
}
unsafe fn get_payload(
    payload: &[u8],
    h: &SiftScopeCubeHeaderC,
    ar: &mut SiftScopeCubeAccC,
    m: Option<&crate::cube::abi::SiftScopeMetaC>,
    want_dsets: u8,
    need: SiftScopeNeedMaskC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut c = WireCursor::new(&payload);
        let wire_dim_bins = (h.flags & SIFT_SCUBE_DIM_BINS) != 0;
        let float_bits = (h.flags & SIFT_SCUBE_FLOAT_BITS) != 0;
        let ext_groups = (h.flags & SIFT_SCUBE_EXTERNAL_GROUPS) != 0;
        let ext_dsets = (h.flags & SIFT_SCUBE_EXTERNAL_DSETS) != 0;
        let inline_dsets =
            (h.flags & SIFT_SCUBE_HAS_DSETS) != 0 && !ext_dsets && (h.flags & SIFT_SCUBE_DSET_FRAME) == 0;
        let s = SiftScopeShapeC {
            nmeas: h.nleaf_aggs,
            ndims: h.ndims,
            nrollups: h.nrollups as u8,
            minmax: (h.flags & SIFT_SCUBE_MINMAX) != 0,
            ..SiftScopeShapeC::default()
        };
        ar.shape = s;
        ar.leaf = sift_pg_base::pg::palloc0_checked(usize::from(s.nmeas) * size_of::<SiftScopeLeafAggC>())?
            .cast::<SiftScopeLeafAggC>();
        ar.row_count = h.row_count;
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
        if let Some(m) = m.filter(|_| s.nrollups > 0) {
            if m.nrollups_meta == s.nrollups {
                for (r, def) in m.rollup_def.iter().enumerate().take(usize::from(s.nrollups)) {
                    ar.shape.rollup[r] = *def;
                    ar.rollup[r].nk = def.nd;
                }
                rollups_known = true;
            }
        }
        let nulls = get_null_leaves(&mut c, h, &mut ar.shape);
        let leaf_s = sift_pg_base::guard::opt_slice_mut(ar.leaf, (u32::from(s.nmeas)) as usize);
        for mi in 0..u32::from(s.nmeas) {
            if c.bad {
                break;
            }
            let l = &mut leaf_s[mi as usize];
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
            let want_g = crate::f2::cube::extrema::need_group_mask(need, u32::from(s.ndims), u32::from(s.nrollups));
            let want_meas = mm_or(need.meas_mask, need.map_mask);
            let all_g = if ndall >= 16 { u16::MAX } else { (1u16 << ndall) - 1 };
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
                        sift_opt_get_dim_sparse(&mut c, ar, i, wire_dim_bins, true, ext_wire_mode(h.flags), want_meas)?;
                    } else {
                        sift_opt_skip_dim_sparse(&mut c, ar, i, wire_dim_bins, true, ext_wire_mode(h.flags));
                    }
                } else {
                    get_dim(&mut c, ar, i, h.flags, wire_dim_bins)?;
                }
            }
        }
        if !c.bad && (h.flags & SIFT_SCUBE_HAS_DSETS) != 0 {
            if skipped_tail {
                if payload.is_empty() || c.is_empty() {
                    c.bad = true;
                } else {
                    ar.shape.ndsets = payload[payload.len() - 1];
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
                        get_dsets(&mut c, ar, float_bits)?;
                    } else {
                        ar.partial = true;
                    }
                }
            }
        }
        if c.bad || (!skipped_tail && (!inline_dsets || want_dsets != 0) && !c.is_empty()) {
            sift_scube_free(ar);
            *ar = SiftScopeCubeAccC::default();
            return Ok(false);
        }
        Ok(true)
    }
}
pub(crate) unsafe fn scube_read_header_inner(
    s: Section<'_>,
    off: u64,
    len: u32,
    h: &mut SiftScopeCubeHeaderC,
    hdr_len: &mut u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let slen = s.len();
        if (len as usize) < size_of::<u16>() || off > slen || u64::from(len) > slen - off {
            return Ok(false);
        }
        let mut hbuf = [0u8; 32];
        let take = (len as usize).min(hbuf.len());
        s.read_slice(off, &mut hbuf[..take])?;
        let flags = u16::from_ne_bytes([hbuf[0], hbuf[1]]);
        if (flags & SIFT_SCUBE_COMPACT) != 0 {
            if (flags & !SIFT_SCUBE_KNOWN) != 0 || (flags & SIFT_SCUBE_LZ4) != 0 {
                return Ok(false);
            }
            let mut c = WireCursor::new(&hbuf[2..take]);
            *h = SiftScopeCubeHeaderC::default();
            h.flags = flags;
            h.nleaf_aggs = u16::from(c.get_u8());
            let dr = c.get_u8();
            h.ndims = u16::from(dr >> 4);
            h.nrollups = u16::from(dr & 0x0F);
            let rc = c.get_var();
            let mut cl =
                if (flags & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)) != 0 {
                    c.get_var()
                } else {
                    0
                };
            if c.bad {
                return Ok(false);
            }
            let hlen = (take - c.avail()) as u32;
            if hlen > len {
                return Ok(false);
            }
            h.row_count = rc;
            if (flags & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)) == 0 {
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
                sift_pg_base::guard::copy_opt(hbuf.as_ptr(), ptr::from_mut(h).cast::<u8>(), hsz as usize);
            } else {
                *h = s.read(off)?;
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
        if (h.flags & (SIFT_SCUBE_DSET_FRAME | SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)) != 0 {
            return Ok(h.comp_len < len - *hdr_len);
        }
        Ok(h.comp_len == len - *hdr_len)
    }
}
unsafe fn read_ext_kind(
    m: Option<&crate::cube::abi::SiftScopeMetaC>,
    magic: u32,
    ord: u32,
    is_dset: bool,
    a: &mut SiftScopeCubeAccC,
    pmask: u16,
    wmask: u16,
    dim_bins: bool,
    ext_mode: u8,
    want_meas: SiftMeasMaskC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if (pmask & wmask) == 0 {
            a.partial = true;
            return Ok(true);
        }
        let Some(m) = m else {
            return Ok(false);
        };
        let Some(frame) = opt_stream_read_frame_inner(m, magic, ord, is_dset, true)? else {
            return Ok(false);
        };
        let ok = if is_dset {
            sift_opt_get_dset_frame(&frame, a, pmask as u8, wmask as u8)
        } else {
            sift_opt_get_group_frame(&frame, a, pmask, wmask, dim_bins, ext_mode, want_meas)
        };
        if !ok? {
            return Ok(false);
        }
        if (pmask & !wmask) != 0
            || (!is_dset
                && (mm_any(mm_andnot(mm_low_bits(u32::from(a.shape.nmeas)), want_meas))
                    || (!dim_bins && mm_any(a.shape.bin_meas))))
        {
            a.partial = true;
        }
        Ok(true)
    }
}
unsafe fn load_ext_streams(
    m: Option<&crate::cube::abi::SiftScopeMetaC>,
    h: &SiftScopeCubeHeaderC,
    tail: &[u8],
    need: SiftScopeNeedMaskC,
    a: &mut SiftScopeCubeAccC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let Some((dmask, gmask, dord, gord)) = decode_ext_tail(tail, h.flags) else {
            return Ok(false);
        };
        let want_d = need_dset_mask(need);
        let (ndims, nrollups) = (u32::from(a.shape.ndims), u32::from(a.shape.nrollups));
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
    m: Option<&crate::cube::abi::SiftScopeMetaC>,
    s: Section<'_>,
    off: u64,
    len: u32,
    need: SiftScopeNeedMaskC,
) -> Result<Option<crate::cube::cube::CubeGuard>, sift_host::SiftError> {
    unsafe {
        let mut cube = crate::cube::cube::CubeGuard::default();
        if !decode_cube(m, s, off, len, need, &mut cube.0)? {
            return Ok(None);
        }
        Ok(Some(cube))
    }
}
unsafe fn decode_cube(
    m: Option<&crate::cube::abi::SiftScopeMetaC>,
    s: Section<'_>,
    off: u64,
    mut len: u32,
    need: SiftScopeNeedMaskC,
    a: &mut SiftScopeCubeAccC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (mut h, mut hlen) = (SiftScopeCubeHeaderC::default(), 0u32);
        if !scube_read_header_inner(s, off, len, &mut h, &mut hlen)? {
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
        if s.memory().is_none()
            && !read_tail
            && (h.flags & (SIFT_SCUBE_LZ4 | SIFT_SCUBE_HAS_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)) == 0
            && h.comp_len == h.raw_len
            && (h.nrollups == 0 || m.is_some())
        {
            let ndall = u32::from(h.ndims) + u32::from(h.nrollups);
            let want_g = crate::f2::cube::extrema::need_group_mask(need, u32::from(h.ndims), u32::from(h.nrollups));
            let prefix_len = if want_g == 0 && h.raw_len > 4096 {
                4096u32
            } else if want_g == 1 && ndall > 1 && h.raw_len > 8192 {
                8192u32
            } else {
                h.raw_len
            };
            let mut scratch = Vec::new();
            let got: bool = SCUBE_READ_SCRATCH.with(|cell| -> Result<bool, sift_host::SiftError> {
                let mut guard = cell.try_borrow_mut();
                let buf: &mut Vec<u8> = match guard.as_deref_mut() {
                    Ok(v) => v,
                    Err(_) => &mut scratch,
                };
                buf.resize(prefix_len as usize, 0);
                s.read_slice(pay_off, &mut buf[..prefix_len as usize])?;
                if get_payload(buf, &h, a, m, want_d, need)? {
                    return Ok(true);
                }
                if prefix_len < h.raw_len {
                    buf.resize(h.raw_len as usize, 0);
                    s.read_into(pay_off + u64::from(prefix_len), &mut buf[prefix_len as usize..])?;
                    return get_payload(buf, &h, a, m, want_d, need);
                }
                Ok(false)
            })?;
            return Ok(got);
        }
        let p = s.view(pay_off, u64::from(view_len))?;
        let ok = if (h.flags & SIFT_SCUBE_LZ4) == 0 {
            if h.comp_len == h.raw_len { get_payload(&p[..h.raw_len as usize], &h, a, m, want_d, need)? } else { false }
        } else if h.comp_len == 0 || h.comp_len >= h.raw_len || h.raw_len / 255 > h.comp_len {
            false
        } else {
            if let Err(e) = require_lz4() {
                drop(p);
                return Err(e);
            }
            let mut raw = vec![0u8; h.raw_len as usize];
            let src = &p[..h.comp_len as usize];
            if lz4_decompress_exact(src, &mut raw) { get_payload(&raw, &h, a, m, want_d, need)? } else { false }
        };
        if !ok {
            return Ok(false);
        }
        let tail = &p[h.comp_len as usize..];
        if (h.flags & (SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)) != 0 {
            return load_ext_streams(m, &h, tail, need, a);
        }
        if (h.flags & SIFT_SCUBE_DSET_FRAME) != 0 {
            if want_d != 0 {
                let mut cur = WireCursor::new(&tail);
                get_dsets(&mut cur, a, (h.flags & SIFT_SCUBE_FLOAT_BITS) != 0)?;
                return Ok(!cur.bad && cur.is_empty());
            }
            a.partial = true;
        }
        Ok(true)
    }
}
pub unsafe fn sift_rs_f2a_scube_read_ext(
    m: Option<&crate::cube::abi::SiftScopeMetaC>,
    s: Section<'_>,
    off: u64,
    len: u32,
    need: SiftScopeNeedMaskC,
    a: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cube = scube_read_ext_inner(m, s, off, len, need)?;
        *ok_out = cube.is_some();
        if let Some(cube) = cube {
            a.write(cube.into_inner());
        }
        Ok(())
    }
}
