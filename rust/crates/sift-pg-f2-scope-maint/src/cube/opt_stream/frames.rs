use super::*;
use crate::cube::abi::Section;
use sift_f2_cube::shape::meas_cmp_raw;
use sift_f2_cube::wire_codec::DimWrite;
pub(in crate::cube) fn opt_stream_read_frame_inner(
    m: &crate::cube::abi::SiftScopeMetaC,
    expect_magic: u32,
    ordinal: u32,
    is_dset: bool,
    count_stats: bool,
) -> Result<Option<sift_pg_f2_storage::host::HostBytes>, sift_host::SiftError> {
    unsafe {
        let sec = if is_dset { m.dset_streams.get() } else { m.lazy_groups.get() };
        let opt_dir = m.opt_dir.get();
        let cache = &mut *m.opt_cache[usize::from(!is_dset)].as_ptr();
        if !cache.ft_valid {
            let Some((_, ft)) = opt_footer(sec, opt_dir, expect_magic)? else {
                return Ok(None);
            };
            cache.ft = ft;
            cache.ft_valid = true;
            cache.block_valid = false;
        }
        if cache.ft.magic != expect_magic || ordinal >= cache.ft.nframes {
            return Ok(None);
        }
        let pay_lim = payload_limit(sec, opt_dir, &cache.ft);
        let block = ordinal / SIFT_OPT_STREAM_RESTART;
        let in_block = (ordinal % SIFT_OPT_STREAM_RESTART) as usize;
        if !cache.block_valid || cache.block != block {
            let dir = if opt_dir.is_empty() { sec } else { opt_dir };
            (cache.block_off, _) = read_block(dir, &cache.ft, block, &mut cache.lens)?;
            cache.block = block;
            cache.block_valid = true;
        }
        let mut off = cache.block_off;
        for &l in &cache.lens[..in_block] {
            if off > pay_lim || u64::from(l) > pay_lim - off {
                return Ok(None);
            }
            off += u64::from(l);
        }
        let flen = cache.lens[in_block];
        if off > pay_lim || u64::from(flen) > pay_lim - off {
            return Ok(None);
        }
        let buf = sec.read_owned(off, flen as usize)?;
        #[cfg(feature = "testing")]
        if count_stats {
            {
                let st = &mut *sift_f2_scope_opt_stats.as_ptr();
                if is_dset {
                    st.dset_stream_reads += 1;
                    st.dset_stream_bytes += i64::from(flen);
                } else {
                    st.lazy_group_reads += 1;
                    st.lazy_group_bytes += i64::from(flen);
                }
            }
        }
        #[cfg(not(feature = "testing"))]
        let _ = count_stats;
        Ok(Some(buf))
    }
}
/// The footer of the `magic` stream `sec`, and the section that holds its restarts and lengths.
pub(crate) fn opt_footer<'a>(
    sec: Section<'a>,
    opt_dir: Section<'a>,
    magic: u32,
) -> Result<Option<(Section<'a>, SiftScopeOptStreamFooterC)>, sift_host::SiftError> {
    if !opt_dir.is_empty() {
        if !opt_dir.fits(0, size_of::<OptDirHeader>() as u64) {
            return Ok(None);
        }
        return Ok(opt_dir.read::<OptDirHeader>(0)?.footer(magic, opt_dir.len()).map(|ft| (opt_dir, ft)));
    }
    let end = sec.len().saturating_sub(size_of::<SiftScopeOptStreamFooterC>() as u64);
    let ft = sec.read_tail::<SiftScopeOptStreamFooterC>()?;
    Ok(ft.filter(|ft| ft.is_valid(magic, SIFT_OPT_STREAM_VER, 0, end) && ft.end() == end).map(|ft| (sec, ft)))
}
/// Reads the restart offset of `block` and the lengths of its frames.
pub(crate) fn read_block<'l>(
    dir: Section<'_>,
    ft: &SiftScopeOptStreamFooterC,
    block: u32,
    lens: &'l mut [u32; SIFT_OPT_STREAM_RESTART as usize],
) -> Result<(u64, &'l [u32]), sift_host::SiftError> {
    let first = block * SIFT_OPT_STREAM_RESTART;
    let lens = &mut lens[..SIFT_OPT_STREAM_RESTART.min(ft.nframes - first) as usize];
    dir.read_slice(ft.lengths_off + u64::from(first) * 4, lens)?;
    Ok((dir.read_nth(ft.restarts_off, block)?, lens))
}
pub(crate) fn frames_len(lens: &[u32]) -> u64 {
    lens.iter().map(|&len| u64::from(len)).sum()
}
const fn payload_limit(sec: Section<'_>, opt_dir: Section<'_>, ft: &SiftScopeOptStreamFooterC) -> u64 {
    if opt_dir.is_empty() { ft.restarts_off } else { sec.len() }
}
/// Whether the frames of the `magic` stream `sec` follow each other and fill its payload.
pub fn opt_stream_verify(sec: Section<'_>, opt_dir: Section<'_>, magic: u32) -> Result<bool, sift_host::SiftError> {
    if sec.is_empty() {
        return Ok(true);
    }
    let Some((dir, ft)) = opt_footer(sec, opt_dir, magic)? else {
        return Ok(false);
    };
    let (limit, padding) = (payload_limit(sec, opt_dir, &ft), if opt_dir.is_empty() { MAXIMUM_ALIGNOF - 1 } else { 0 });
    let (mut off, mut lens) = (0u64, [0u32; SIFT_OPT_STREAM_RESTART as usize]);
    for block in 0..ft.nrestarts {
        let (restart, frames) = read_block(dir, &ft, block, &mut lens)?;
        if restart != off {
            return Ok(false);
        }
        off += frames_len(frames);
        if off > limit {
            return Ok(false);
        }
    }
    Ok(limit - off <= padding)
}
pub(in crate::cube) fn sift_opt_dset_present_mask(a: &SiftScopeCubeAccC) -> u8 {
    unsafe {
        let (ar, mut mask) = (a, 0u8);
        for d in 0..usize::from(ar.shape.ndsets) {
            let ds = ar.dset[d];
            if !ds.is_null() {
                let ds = &*ds;
                let (ovf, n) = (ds.overflow, ds.count());
                if ovf || n > 0 {
                    mask |= 1u8 << d;
                }
            }
        }
        mask
    }
}
pub fn sift_opt_group_present_mask(ar: &SiftScopeCubeAccC) -> u16 {
    let (mut mask, ndims) = (0u16, usize::from(ar.shape.ndims));
    let n = ndims + usize::from(ar.shape.nrollups);
    for i in 0..n {
        let d = if i < ndims { &ar.dim[i] } else { &ar.rollup[i - ndims] };
        if d.ngroups > 0 || d.overflow {
            mask |= 1u16 << i;
        }
    }
    mask
}
pub(crate) fn put_one_dset_vec(out: &mut Vec<u8>, a: &SiftScopeCubeAccC, d: u32) {
    unsafe {
        let ds = a.dset[d as usize];
        if !ds.is_null() {
            if (&*ds).overflow {
                put_var(out, u64::MAX);
                return;
            }
        }
        let ids = sift_scube_dset_ids(a, d);
        put_var(out, ids.len() as u64);
        if let Some((&first, rest)) = ids.split_first() {
            put_var(out, wire_zig(first));
            for (&prev, &value) in ids.iter().zip(rest) {
                put_var(out, (value as u64).wrapping_sub(prev as u64));
            }
        }
    }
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
pub(in crate::cube) fn sift_opt_get_one_dset(
    cr: &mut WireCursor<'_>,
    a: &mut SiftScopeCubeAccC,
    d: u32,
    signed64: bool,
) -> Result<bool, sift_host::SiftError> {
    let n = cr.get_var();
    if cr.bad {
        return Ok(false);
    }
    if n == u64::MAX {
        a.append_dset(d as usize, None)?;
        return Ok(true);
    }
    if n > u64::from(SIFT_SCOPE_DSET_CAP) || n > cr.avail() as u64 {
        return Ok(false);
    }
    let mut ids = Vec::with_capacity(n as usize);
    let mut prev = 0i64;
    for i in 0..n {
        let v = cr.get_var();
        if cr.bad || (i > 0 && v == 0) {
            return Ok(false);
        }
        if signed64 {
            let next = if i == 0 { wire_unzig(v) } else { (prev as u64).wrapping_add(v) as i64 };
            if i > 0 && next <= prev {
                return Ok(false);
            }
            prev = next;
            ids.push(next);
        } else {
            let next = if i == 0 { v } else { (prev as u64).wrapping_add(v) };
            if next > u64::from(u32::MAX) {
                return Ok(false);
            }
            prev = next as i64;
            ids.push(prev);
        }
    }
    a.append_dset(d as usize, Some(&ids))?;
    Ok(true)
}
pub(super) fn read_sub_lens(c: &mut WireCursor<'_>, mask: u16, n: u32, sub_len: &mut [u64]) -> bool {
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
pub(in crate::cube) fn sift_opt_get_dset_frame(
    frame: &[u8],
    ar: &mut SiftScopeCubeAccC,
    expect_mask: u8,
    want_mask: u8,
) -> Result<bool, sift_host::SiftError> {
    let ndsets = u32::from(ar.shape.ndsets);
    let mut c = WireCursor::new(&frame);
    let mask = c.get_u8();
    if c.bad || mask != expect_mask || (mask >> ndsets) != 0 {
        return Ok(false);
    }
    let mut sub_len = [0u64; SIFT_SCOPE_DSETS_CAP];
    if !read_sub_lens(&mut c, u16::from(mask), ndsets, &mut sub_len) {
        return Ok(false);
    }
    for_each_masked_subframe(&mut c, u16::from(mask), u16::from(want_mask), ndsets, &sub_len, |d, sub| {
        sift_opt_get_one_dset(sub, ar, d, true)
    })
}
pub(super) fn for_each_masked_subframe(
    c: &mut WireCursor<'_>,
    mask: u16,
    want_mask: u16,
    n: u32,
    sub_len: &[u64],
    mut on_wanted: impl FnMut(u32, &mut WireCursor<'_>) -> Result<bool, sift_host::SiftError>,
) -> Result<bool, sift_host::SiftError> {
    let mut si = 0usize;
    for i in 0..n {
        if ((mask >> i) & 1) == 0 {
            continue;
        }
        let Some(bytes) = usize::try_from(sub_len[si]).ok().and_then(|len| c.take(len)) else { return Ok(false) };
        let mut sub = WireCursor::new(bytes);
        si += 1;
        if ((want_mask >> i) & 1) != 0 && (!on_wanted(i, &mut sub)? || sub.bad || !sub.is_empty()) {
            return Ok(false);
        }
    }
    Ok(!c.bad && c.is_empty())
}
pub(crate) fn put_dim_sparse_vec(
    out: &mut Vec<u8>,
    a: &SiftScopeCubeAccC,
    i: u32,
    wire_bin_meas: SiftMeasMaskC,
    float_bits: bool,
    ext_mode: u8,
) {
    unsafe {
        let shape = a.shape;
        let ndims = u32::from(shape.ndims);
        let d = if i < ndims { &a.dim[i as usize] } else { &a.rollup[(i - ndims) as usize] };
        sift_sdim_sort(&shape, d);
        let (nk, ng) = (u32::from(d.nk), d.ngroups);
        let stride = rec_size(&shape, nk);
        let groups_bytes = sift_pg_base::guard::opt_slice(d.groups.cast::<u8>(), (ng as usize) * stride);
        let records = groups_bytes.chunks_exact(stride);
        let mask_bytes = (ng as usize).div_ceil(8);
        let mut nn_bits = vec![0u8; mask_bytes];
        if i >= ndims {
            let def = &shape.rollup[(i - ndims) as usize];
            put_u8(out, def.nd);
            out.extend_from_slice(&def.dim[..usize::from(def.nd)]);
        }
        put_var(out, u64::from(ng));
        put_u8(out, u8::from(d.overflow));
        out.put_vars(records.len() * nk as usize, |w| {
            let mut previous: &[i64] = &[];
            for (g, rec) in records.clone().enumerate() {
                let keys = sift_pg_base::guard::opt_slice(rec_key(rec.as_ptr().cast()), nk as usize);
                if g == 0 {
                    for &key in keys {
                        w.put(wire_zig(key));
                    }
                } else {
                    for (&key, &prev) in keys.iter().zip(previous) {
                        let delta = key.wrapping_sub(prev);
                        w.put(if nk == 1 { delta as u64 } else { wire_zig(delta) });
                    }
                }
                previous = keys;
            }
        });
        out.put_vars(records.len(), |w| {
            for rec in records.clone() {
                w.put(*rec_cnt_mut(rec.as_ptr().cast_mut().cast(), nk));
            }
        });
        let nmeas = usize::from(shape.nmeas);
        let nbins = crate::f2::cube::extrema::shape_nbins(&shape) as usize;
        for m in 0..u32::from(shape.nmeas) {
            let mi = m as usize;
            let measure = move |rec: &[u8]| {
                &sift_pg_base::guard::opt_slice(rec_m_mut(rec.as_ptr().cast_mut().cast(), nk), nmeas)[mi]
            };
            let present = records.clone().filter(move |rec| measure(rec).nn > 0);
            let mut nn_cnt = 0usize;
            nn_bits.fill(0);
            for (g, rec) in records.clone().enumerate() {
                if measure(rec).nn > 0 {
                    nn_bits[g >> 3] |= 1u8 << (g & 7);
                    nn_cnt += 1;
                }
            }
            if nn_cnt == 0 {
                put_u8(out, 0);
                continue;
            }
            if nn_cnt == records.len() {
                put_u8(out, 1);
            } else {
                put_u8(out, 2);
                out.extend_from_slice(&nn_bits);
            }
            out.put_vars(nn_cnt, |w| {
                for rec in present.clone() {
                    w.put(measure(rec).nn - 1);
                }
            });
            let is_flt = mm_test(shape.float_meas, m);
            for gm in present.clone().map(measure) {
                if is_flt {
                    let sf = gm.val.sum_f;
                    out.extend_from_slice(&sf.to_ne_bytes());
                } else {
                    let sum = i128_from_a8(gm.val.sum);
                    put_var128(out, wire_zig128(sum));
                }
            }
            if shape.minmax {
                let extrema = present.clone().map(|rec| {
                    &sift_pg_base::guard::opt_slice(rec_ext_mut(&shape, rec.as_ptr().cast_mut().cast(), nk), nmeas)[mi]
                });
                if float_bits && is_flt {
                    for ext in extrema.clone() {
                        out.extend_from_slice(&ext.min.to_ne_bytes());
                        out.extend_from_slice(&ext.max.to_ne_bytes());
                    }
                } else {
                    out.put_vars(2 * nn_cnt, |w| {
                        for ext in extrema.clone() {
                            w.put(wire_zig(ext.min));
                            w.put(wire_zig(ext.max));
                        }
                    });
                }
                if (ext_mode & SIFT_EXT_WIRE_COUNTS) != 0 {
                    let counts = extrema.filter_map(move |e| {
                        meas_cmp_raw(is_flt, e.min, e.max).is_ne().then_some([e.min_cnt, e.max_cnt])
                    });
                    out.put_dim_ext_counts(counts);
                }
                if (ext_mode & SIFT_EXT_WIRE_TOP2) != 0 {
                    put_dim_ext_top2(out, a, d, m, ext_top2_min_rows(ext_mode));
                }
            }
            if mm_test(wire_bin_meas, m) {
                let ord = shape_bin_ord(&shape, m) as usize;
                for b in 0..5 {
                    out.put_vars(nn_cnt, |w| {
                        for rec in present.clone() {
                            w.put(
                                sift_pg_base::guard::opt_slice(
                                    rec_bins_mut(&shape, rec.as_ptr().cast_mut().cast(), nk),
                                    nbins,
                                )[ord]
                                    .bin_n[b],
                            );
                        }
                    });
                }
            }
        }
    }
}
