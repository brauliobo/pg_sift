use super::*;
use crate::f2::cube::abi::{SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC};
use crate::f2::cube::dim::sift_sdim_overflow;
use crate::f2::cube::extrema::{leaf_merge, meas_cmp_shape, mm_eq};
use sift_pg_base::zero::FromZeros;

#[inline(always)]
fn ne_i64_at(s: &[u8], off: usize) -> i64 {
    i64::from_ne_bytes([s[off], s[off + 1], s[off + 2], s[off + 3], s[off + 4], s[off + 5], s[off + 6], s[off + 7]])
}

#[inline(always)]
pub(crate) fn fast_get_f64(cr: &mut WireCursor<'_>) -> f64 {
    if let Some((b, _)) = cr.remaining().split_first_chunk::<8>() {
        cr.skip_bytes(8);
        f64::from_ne_bytes(*b)
    } else {
        cr.bad = true;
        0.0
    }
}

#[inline(always)]
pub(crate) fn fast_get_extrema(cr: &mut WireCursor<'_>, float_bits: bool) -> (i64, i64) {
    if float_bits {
        if let Some(s) = cr.take(16) {
            (ne_i64_at(s, 0), ne_i64_at(s, 8))
        } else {
            cr.bad = true;
            (0, 0)
        }
    } else {
        let v1 = wire_unzig(cr.get_var());
        let v2 = wire_unzig(cr.get_var());
        (v1, v2)
    }
}

#[inline(always)]
fn fast_get_cnt_p2(cr: &mut WireCursor<'_>) -> u64 {
    let v = cr.get_var();
    if cr.bad || v > u64::MAX - 2 {
        cr.bad = true;
        return 0;
    }
    v + 2
}

#[inline]
pub(crate) fn read_sparse_nns(cr: &mut WireCursor<'_>, mode: u8, nn_bits: &[u8], nns: &mut [u64]) -> Option<u64> {
    if mode == 1 {
        for dst_nn in nns.iter_mut() {
            let nn = cr.get_var().wrapping_add(1);
            if cr.bad || nn == 0 {
                cr.bad = true;
                return None;
            }
            *dst_nn = nn;
        }
        return Some(nns.len() as u64);
    }
    let mut cnt = 0u64;
    for (g, dst_nn) in nns.iter_mut().enumerate() {
        if ((nn_bits[g >> 3] >> (g & 7)) & 1) != 0 {
            let nn = cr.get_var().wrapping_add(1);
            if nn == 0 {
                cr.bad = true;
                return None;
            }
            *dst_nn = nn;
            cnt += 1;
        } else {
            *dst_nn = 0;
        }
    }
    if cr.bad { None } else { Some(cnt) }
}

#[inline]
pub(crate) fn read_ext_counts_for_diff(
    cr: &mut WireCursor<'_>,
    nns: &[u64],
    diff_g: &[u32],
    mut on_counts: impl FnMut(usize, u32, u32),
) -> bool {
    let nnc = diff_g.len();
    if nnc == 0 {
        return true;
    }
    let nbytes = (nnc * 2).div_ceil(8);
    let mut cstack = [0u8; 256];
    let mut cheap = Vec::new();
    let cbits: &mut [u8] = if nbytes <= cstack.len() {
        &mut cstack[..nbytes]
    } else {
        cheap.resize(nbytes, 0);
        &mut cheap[..nbytes]
    };
    cr.get_bytes(cbits);
    if cr.bad {
        return false;
    }
    for (k, &dg) in diff_g.iter().enumerate() {
        let g = dg as usize;
        let nn = nns[g];
        let lo = if ((cbits[(k * 2) >> 3] >> ((k * 2) & 7)) & 1) != 0 { fast_get_cnt_p2(cr) } else { 1 };
        let hi = if ((cbits[(k * 2 + 1) >> 3] >> ((k * 2 + 1) & 7)) & 1) != 0 { fast_get_cnt_p2(cr) } else { 1 };
        if cr.bad || lo > u64::from(u32::MAX) || hi > u64::from(u32::MAX) || lo > nn || hi > nn - lo {
            cr.bad = true;
            return false;
        }
        on_counts(g, lo as u32, hi as u32);
    }
    true
}

#[inline(always)]
pub(crate) fn init_ext_entry(
    sh: &SiftScopeShapeC,
    m: u32,
    g: usize,
    nn: u64,
    mn: i64,
    mx: i64,
    want_counts: bool,
    se: &mut SiftScopeGroupExtC,
    diff_g: &mut [u32],
    nnc: &mut usize,
) {
    se.min = mn;
    se.max = mx;
    se.min2_pack = 0;
    se.max2_pack = 0;
    if want_counts {
        if mn == mx || (mm_test(sh.float_meas, m) && meas_cmp_shape(sh, m, mn, mx) == 0) {
            let v = if nn <= u64::from(u32::MAX) { nn as u32 } else { 0 };
            se.min_cnt = v;
            se.max_cnt = v;
        } else {
            diff_g[*nnc] = g as u32;
            *nnc += 1;
        }
    } else {
        se.min_cnt = 0;
        se.max_cnt = 0;
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DimRecLayout {
    pub(crate) gs: usize,
    pub(crate) m_base: usize,
    pub(crate) e_base: usize,
    pub(crate) b_base: usize,
}

impl DimRecLayout {
    #[inline]
    pub(crate) fn new(sh: &SiftScopeShapeC, nk: u32) -> Self {
        let gs = rec_size(sh, nk);
        let m_base = (nk as usize + 1) * size_of::<i64>();
        let nmeas = usize::from(sh.nmeas);
        let e_base = m_base + nmeas * size_of::<SiftScopeGroupMC>();
        let ext_sz = if sh.minmax { size_of::<SiftScopeGroupExtC>() } else { 0 };
        let b_base = m_base + nmeas * (size_of::<SiftScopeGroupMC>() + ext_sz);
        Self { gs, m_base, e_base, b_base }
    }
}

#[derive(Default)]
struct FoldCubeScratch {
    bytes: Vec<u8>,
    leaves: Vec<SiftScopeLeafAggC>,
    idx: Vec<u32>,
    bits: Vec<u8>,
    nns: Vec<u64>,
    had: Vec<bool>,
    ext: Vec<SiftScopeGroupExtC>,
    diff: Vec<u32>,
}

sift_pg_base::pg_backend_local! {
    static FOLD_CUBE_SCRATCH: core::cell::RefCell<FoldCubeScratch> = const {
        core::cell::RefCell::new(FoldCubeScratch {
            bytes: Vec::new(),
            leaves: Vec::new(),
            idx: Vec::new(),
            bits: Vec::new(),
            nns: Vec::new(),
            had: Vec::new(),
            ext: Vec::new(),
            diff: Vec::new(),
        })
    };
}

fn fold_dim_sparse(
    cr: &mut WireCursor<'_>,
    ar: &mut SiftScopeCubeAccC,
    i: u32,
    wire_dim_bins: bool,
    ext_mode: u8,
    want_meas: SiftMeasMaskC,
    sc: &mut FoldCubeScratch,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ndims = u32::from(ar.shape.ndims);
        let dim = if i < ndims { &mut ar.dim[i as usize] } else { &mut ar.rollup[(i - ndims) as usize] };
        if i >= ndims {
            let def = ar.shape.rollup[(i - ndims) as usize];
            let nd = cr.get_u8();
            if cr.bad || nd != def.nd {
                cr.bad = true;
                return Ok(());
            }
            let mut rdims = [0u8; crate::f2::cube::abi::SIFT_SCOPE_RDIMS_CAP];
            cr.get_bytes(&mut rdims[..usize::from(nd)]);
            if cr.bad || rdims[..usize::from(nd)] != def.dim[..usize::from(nd)] {
                cr.bad = true;
                return Ok(());
            }
        }
        let ng = cr.get_var();
        let ovf = cr.get_u8() != 0;
        let nk = u32::from(dim.nk);
        if cr.bad || ng > u64::from(crate::f2::cube::cube::sift_dim_limit(dim)) {
            cr.bad = true;
            return Ok(());
        }
        if ovf {
            sift_sdim_overflow(dim);
        }
        if dim.overflow {
            cr.skip_vars(ng.saturating_mul(u64::from(nk) + 1));
            if !cr.bad {
                crate::f2::cube::opt_stream::rebind::skip_dim_measures_sparse(
                    cr,
                    ar,
                    ng as u32,
                    wire_dim_bins,
                    true,
                    ext_mode,
                );
            }
            return Ok(());
        }
        let ng_u = ng as usize;
        if sc.idx.len() < ng_u {
            sc.idx.resize(ng_u, 0);
        }
        let didx = &mut sc.idx[..ng_u];
        let gs = rec_size(&ar.shape, nk);
        let mut key = [0i64; crate::f2::cube::abi::SIFT_SCOPE_RDIMS_CAP];
        let mut overflowed = false;
        for g in 0..ng_u {
            if cr.bad {
                return Ok(());
            }
            if nk == 1 {
                key[0] = if g == 0 { wire_unzig(cr.get_var()) } else { key[0].wrapping_add(cr.get_var() as i64) };
            } else if g == 0 {
                for k in key.iter_mut().take(nk as usize) {
                    *k = wire_unzig(cr.get_var());
                }
            } else {
                for k in key.iter_mut().take(nk as usize) {
                    *k = k.wrapping_add(wire_unzig(cr.get_var()));
                }
            }
            if !overflowed {
                if let Some(at) = crate::f2::cube::dim::sift_sdim_group_for(&ar.shape, dim, &key)? {
                    didx[g] = at;
                } else {
                    overflowed = true;
                }
            }
        }
        if overflowed {
            cr.skip_vars(ng);
            if !cr.bad {
                crate::f2::cube::opt_stream::rebind::skip_dim_measures_sparse(
                    cr,
                    ar,
                    ng as u32,
                    wire_dim_bins,
                    true,
                    ext_mode,
                );
            }
            return Ok(());
        }
        let groups_bytes = sift_pg_base::guard::opt_slice_mut(dim.groups.cast::<u8>(), (dim.ngroups as usize) * gs);
        for &di in didx.iter() {
            if cr.bad {
                return Ok(());
            }
            let cnt = cr.get_var();
            let rec = &mut groups_bytes[(di as usize) * gs..];
            *rec_cnt_mut(rec.as_mut_ptr().cast(), nk) += cnt;
        }
        let lay = DimRecLayout::new(&ar.shape, nk);
        let (m_base, e_base, b_base) = (lay.m_base, lay.e_base, lay.b_base);
        let mask_bytes = ng_u.div_ceil(8);
        if sc.bits.len() < mask_bytes {
            sc.bits.resize(mask_bytes, 0);
        }
        if sc.nns.len() < ng_u {
            sc.nns.resize(ng_u, 0);
        }
        if sc.had.len() < ng_u {
            sc.had.resize(ng_u, false);
        }
        if ar.shape.minmax {
            if sc.ext.len() < ng_u {
                sc.ext.resize(ng_u, SiftScopeGroupExtC::default());
            }
            if sc.diff.len() < ng_u {
                sc.diff.resize(ng_u, 0);
            }
        }
        let nn_bits = &mut sc.bits[..mask_bytes];
        let nns = &mut sc.nns[..ng_u];
        let had_old = &mut sc.had[..ng_u];
        let s_ext = if ar.shape.minmax { &mut sc.ext[..ng_u] } else { &mut [] };
        let diff_g = if ar.shape.minmax { &mut sc.diff[..ng_u] } else { &mut [] };
        let want_counts = (ext_mode & SIFT_EXT_WIRE_COUNTS) != 0;
        let sh = &ar.shape;
        for m in 0..u32::from(sh.nmeas) {
            if cr.bad {
                return Ok(());
            }
            let mode = cr.get_u8();
            if cr.bad || mode > 2 {
                cr.bad = true;
                return Ok(());
            }
            if mode == 0 {
                continue;
            }
            if mode == 2 {
                cr.get_bytes(nn_bits);
                if cr.bad {
                    return Ok(());
                }
            }
            if !mm_test(want_meas, m) {
                let nn_cnt = if mode == 1 {
                    ng
                } else {
                    let mut cnt = 0u64;
                    for g in 0..ng_u {
                        cnt += u64::from((nn_bits[g >> 3] >> (g & 7)) & 1);
                    }
                    cnt
                };
                crate::f2::cube::opt_stream::rebind::skip_dim_meas_after_mode(
                    cr,
                    ar,
                    ng as u32,
                    m,
                    nn_cnt,
                    wire_dim_bins,
                    true,
                    ext_mode,
                );
                continue;
            }
            let Some(nn_cnt) = read_sparse_nns(cr, mode, nn_bits, nns) else {
                return Ok(());
            };
            let mi = m as usize;
            let is_flt = mm_test(sh.float_meas, m);
            let m_off = m_base + mi * size_of::<SiftScopeGroupMC>();
            if mode == 1 && is_flt {
                let need_bytes = ng_u * 8;
                if cr.avail() < need_bytes {
                    cr.bad = true;
                    return Ok(());
                }
                let src = &cr.remaining()[..need_bytes];
                cr.skip_bytes(need_bytes);
                for g in 0..ng_u {
                    let gm =
                        &mut *groups_bytes[(didx[g] as usize) * gs + m_off..].as_mut_ptr().cast::<SiftScopeGroupMC>();
                    had_old[g] = gm.nn > 0;
                    gm.nn += nns[g];
                    let off = g * 8;
                    gm.val.sum_f += f64::from_ne_bytes([
                        src[off],
                        src[off + 1],
                        src[off + 2],
                        src[off + 3],
                        src[off + 4],
                        src[off + 5],
                        src[off + 6],
                        src[off + 7],
                    ]);
                }
            } else {
                for g in 0..ng_u {
                    let nn = nns[g];
                    if nn == 0 {
                        continue;
                    }
                    let gm =
                        &mut *groups_bytes[(didx[g] as usize) * gs + m_off..].as_mut_ptr().cast::<SiftScopeGroupMC>();
                    had_old[g] = gm.nn > 0;
                    gm.nn += nn;
                    if is_flt {
                        gm.val.sum_f += fast_get_f64(cr);
                    } else {
                        let v = wire_unzig128(cr.get_var128());
                        gm.val.sum = i128_to_a8(i128_from_a8(gm.val.sum).wrapping_add(v));
                    }
                }
                if cr.bad {
                    return Ok(());
                }
            }
            if sh.minmax {
                let mut nnc = 0usize;
                if mode == 1 && is_flt {
                    let need_bytes = ng_u * 16;
                    if cr.avail() < need_bytes {
                        cr.bad = true;
                        return Ok(());
                    }
                    let src = &cr.remaining()[..need_bytes];
                    cr.skip_bytes(need_bytes);
                    for g in 0..ng_u {
                        let off = g * 16;
                        let (mn, mx) = (ne_i64_at(src, off), ne_i64_at(src, off + 8));
                        init_ext_entry(sh, m, g, nns[g], mn, mx, want_counts, &mut s_ext[g], diff_g, &mut nnc);
                    }
                } else {
                    for g in 0..ng_u {
                        let nn = nns[g];
                        if nn == 0 {
                            continue;
                        }
                        let (mn, mx) = fast_get_extrema(cr, is_flt);
                        init_ext_entry(sh, m, g, nn, mn, mx, want_counts, &mut s_ext[g], diff_g, &mut nnc);
                    }
                    if cr.bad {
                        return Ok(());
                    }
                }
                if want_counts
                    && !read_ext_counts_for_diff(cr, nns, &diff_g[..nnc], |g, lo, hi| {
                        s_ext[g].min_cnt = lo;
                        s_ext[g].max_cnt = hi;
                    })
                {
                    return Ok(());
                }
                let e_off = e_base + mi * size_of::<SiftScopeGroupExtC>();
                for g in 0..ng_u {
                    if nns[g] == 0 {
                        continue;
                    }
                    let dex =
                        &mut *groups_bytes[(didx[g] as usize) * gs + e_off..].as_mut_ptr().cast::<SiftScopeGroupExtC>();
                    crate::f2::cube::cube::ops::ext_merge_group_fast(sh, m, is_flt, had_old[g], dex, &s_ext[g]);
                }
            }
            if wire_dim_bins && mm_test(sh.bin_meas, m) {
                if !sh.dim_bins {
                    cr.skip_vars(nn_cnt.saturating_mul(5));
                } else {
                    let ord = shape_bin_ord(sh, m) as usize;
                    let b_off = b_base + ord * size_of::<SiftScopeGroupBinsC>();
                    for b in 0..5 {
                        for (g, &nn) in nns.iter().enumerate() {
                            if mode != 1 && nn == 0 {
                                continue;
                            }
                            let v = cr.get_var();
                            if cr.bad || v > nn {
                                cr.bad = true;
                                return Ok(());
                            }
                            (*groups_bytes[(didx[g] as usize) * gs + b_off..]
                                .as_mut_ptr()
                                .cast::<SiftScopeGroupBinsC>())
                            .bin_n[b] += v;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Directly fold an inline sparse-column cube wire slice into an existing `dst`
/// accumulator without allocating a temporary `SiftScopeCubeAccC` or running
/// `sift_rs_f2a_scube_merge`. Returns `None` if the wire format uses any flag
/// or shape that requires the general decode+merge path (leaving `dst` untouched).
pub(in crate::cube) fn scube_fold_bytes_into(
    bytes: &[u8],
    dr: &mut SiftScopeCubeAccC,
) -> Result<Option<bool>, sift_host::SiftError> {
    let need = SiftScopeNeedMaskC {
        meas_mask: SiftMeasMaskC { w: [u64::MAX, u64::MAX] },
        dim_mask: u32::MAX,
        map_mask: SiftMeasMaskC { w: [u64::MAX, u64::MAX] },
        rollup_mask: u16::MAX,
        dset_mask: 0,
        distinct: false,
        dim_bins: dr.shape.dim_bins,
    };
    scube_fold_bytes_into_need(bytes, dr, need)
}

pub(in crate::cube) fn scube_fold_bytes_into_need(
    bytes: &[u8],
    dr: &mut SiftScopeCubeAccC,
    need: SiftScopeNeedMaskC,
) -> Result<Option<bool>, sift_host::SiftError> {
    let mut fallback = FoldCubeScratch::default();
    FOLD_CUBE_SCRATCH.with(|cell| {
        let mut guard = cell.try_borrow_mut();
        let sc: &mut FoldCubeScratch = match guard.as_deref_mut() {
            Ok(v) => v,
            Err(_) => &mut fallback,
        };
        scube_fold_bytes_with_scratch(bytes, dr, need, sc)
    })
}

pub fn sift_rs_f2a_scube_fold_ext(
    s: crate::cube::abi::Section<'_>,
    off: u64,
    len: u32,
    need: SiftScopeNeedMaskC,
    dr: &mut SiftScopeCubeAccC,
) -> Result<Option<bool>, sift_host::SiftError> {
    if s.memory().is_some() {
        let view = s.view(off, u64::from(len))?;
        return scube_fold_bytes_into_need(&view, dr, need);
    }
    let mut fallback = FoldCubeScratch::default();
    FOLD_CUBE_SCRATCH.with(|cell| {
        let mut guard = cell.try_borrow_mut();
        let sc: &mut FoldCubeScratch = match guard.as_deref_mut() {
            Ok(v) => v,
            Err(_) => &mut fallback,
        };
        let len_u = len as usize;
        if sc.bytes.len() < len_u {
            sc.bytes.resize(len_u, 0);
        }
        s.read_slice(off, &mut sc.bytes[..len_u])?;
        let mut scratch_bytes = core::mem::take(&mut sc.bytes);
        let res = scube_fold_bytes_with_scratch(&scratch_bytes[..len_u], dr, need, sc);
        scratch_bytes.clear();
        sc.bytes = scratch_bytes;
        res
    })
}

fn scube_fold_bytes_with_scratch(
    bytes: &[u8],
    dr: &mut SiftScopeCubeAccC,
    need: SiftScopeNeedMaskC,
    sc: &mut FoldCubeScratch,
) -> Result<Option<bool>, sift_host::SiftError> {
    unsafe {
        let len = bytes.len() as u32;
        if (len as usize) < size_of::<u16>() {
            return Ok(None);
        }
        let flags = u16::from_ne_bytes([bytes[0], bytes[1]]);
        let req_flags = SIFT_SCUBE_FLOAT_BITS | SIFT_SCUBE_COLUMNS | SIFT_SCUBE_SPARSE_DIM;
        let forbid_flags = SIFT_SCUBE_LZ4
            | SIFT_SCUBE_EXTERNAL_DSETS
            | SIFT_SCUBE_EXTERNAL_GROUPS
            | SIFT_SCUBE_HAS_DSETS
            | SIFT_SCUBE_DSET_FRAME
            | SIFT_SCUBE_EXTREMA_TOP2;
        if (flags & !SIFT_SCUBE_KNOWN) != 0 || (flags & req_flags) != req_flags || (flags & forbid_flags) != 0 {
            return Ok(None);
        }
        let (h, pay_off) = if (flags & SIFT_SCUBE_COMPACT) != 0 {
            let mut hc = WireCursor::new(&bytes[2..]);
            let mut h =
                SiftScopeCubeHeaderC { flags, nleaf_aggs: u16::from(hc.get_u8()), ..SiftScopeCubeHeaderC::default() };
            let dr_byte = hc.get_u8();
            h.ndims = u16::from(dr_byte >> 4);
            h.nrollups = u16::from(dr_byte & 0x0F);
            h.row_count = hc.get_var();
            if hc.bad {
                return Ok(None);
            }
            let hlen = (bytes.len() - hc.avail()) as u32;
            h.comp_len = len - hlen;
            h.raw_len = h.comp_len;
            (h, hlen as usize)
        } else {
            let hsz = size_of::<SiftScopeCubeHeaderC>() as u32;
            if len < hsz {
                return Ok(None);
            }
            let mut h = SiftScopeCubeHeaderC::default();
            sift_pg_base::guard::copy_opt(bytes.as_ptr(), ptr::from_mut(&mut h).cast::<u8>(), hsz as usize);
            if h.comp_len != h.raw_len || h.comp_len != len - hsz {
                return Ok(None);
            }
            (h, hsz as usize)
        };

        let wire_dim_bins = (h.flags & SIFT_SCUBE_DIM_BINS) != 0;
        let minmax = (h.flags & SIFT_SCUBE_MINMAX) != 0;
        let want_dim_bins = wire_dim_bins && need.dim_bins;
        if h.nleaf_aggs != dr.shape.nmeas
            || h.ndims != dr.shape.ndims
            || h.nrollups != u16::from(dr.shape.nrollups)
            || minmax != dr.shape.minmax
            || want_dim_bins != dr.shape.dim_bins
            || dr.shape.ndsets != 0
            || mm_any(dr.null_leaves)
        {
            return Ok(None);
        }
        let mut c = WireCursor::new(&bytes[pay_off..]);
        let mut tmp_acc: SiftScopeCubeAccC = FromZeros::new_zeroed();
        tmp_acc.shape = SiftScopeShapeC {
            nmeas: h.nleaf_aggs,
            ndims: h.ndims,
            nrollups: h.nrollups as u8,
            minmax,
            ..SiftScopeShapeC::default()
        };
        tmp_acc.row_count = h.row_count;
        if (h.flags & SIFT_SCUBE_COMPACT) != 0 {
            super::get_time_compact(&mut c, &mut tmp_acc.has_time, &mut tmp_acc.time_min, &mut tmp_acc.time_max);
        } else {
            tmp_acc.has_time = c.get_u8() != 0;
            let (time_min, time_max) = fast_get_extrema(&mut c, true);
            tmp_acc.time_min = time_min;
            tmp_acc.time_max = time_max;
        }
        if (h.flags & SIFT_SCUBE_EXTREMA_COUNTS) != 0 {
            get_time_counts(&mut c, &mut tmp_acc);
        }
        let nmeas = usize::from(h.nleaf_aggs);
        if sc.leaves.len() < nmeas {
            sc.leaves.resize(nmeas, SiftScopeLeafAggC::default());
        }
        let tmp_leaves = &mut sc.leaves[..nmeas];
        tmp_leaves.fill(SiftScopeLeafAggC::default());
        tmp_acc.leaf = tmp_leaves.as_mut_ptr();
        let nulls = get_null_leaves(&mut c, &h, &mut tmp_acc.shape);
        for mi in 0..nmeas {
            if c.bad {
                break;
            }
            get_leaf(&mut c, &mut tmp_leaves[mi], &mut tmp_acc.shape, mi as u32, nulls, h.row_count, true);
        }
        if !c.bad && (h.flags & SIFT_SCUBE_EXTREMA_COUNTS) != 0 {
            get_leaf_ext_counts(&mut c, &mut tmp_acc);
        }
        if c.bad {
            return Ok(Some(false));
        }
        if wire_dim_bins && !mm_any(tmp_acc.shape.bin_meas) {
            return Ok(Some(false));
        }
        if !mm_eq(tmp_acc.shape.float_meas, dr.shape.float_meas)
            || (want_dim_bins && !mm_eq(tmp_acc.shape.bin_meas, dr.shape.bin_meas))
        {
            return Ok(None);
        }
        let dst_rows = dr.row_count;
        let dst_leaves = sift_pg_base::guard::opt_slice_mut(dr.leaf, nmeas);
        for (mi, dst_leaf) in dst_leaves.iter_mut().enumerate() {
            leaf_merge(&dr.shape, mi as u32, dst_leaf, dst_rows, &tmp_leaves[mi], h.row_count);
        }
        crate::f2::cube::cube::ops::scube_merge_time(dr, &tmp_acc);
        dr.row_count += h.row_count;
        let ndall = u32::from(dr.shape.ndims) + u32::from(dr.shape.nrollups);
        let want_g =
            crate::f2::cube::extrema::need_group_mask(need, u32::from(dr.shape.ndims), u32::from(dr.shape.nrollups));
        let want_meas = crate::f2::cube::extrema::mm_or(need.meas_mask, need.map_mask);
        let ext_mode = ext_wire_mode(h.flags);
        let mut skipped_tail = false;
        for i in 0..ndall {
            if c.bad {
                break;
            }
            if (want_g >> i) == 0 {
                skipped_tail = true;
                break;
            }
            if ((want_g >> i) & 1) != 0 {
                fold_dim_sparse(&mut c, dr, i, wire_dim_bins, ext_mode, want_meas, sc)?;
            } else {
                crate::f2::cube::opt_stream::rebind::sift_opt_skip_dim_sparse(
                    &mut c,
                    dr,
                    i,
                    wire_dim_bins,
                    true,
                    ext_mode,
                );
            }
        }
        if c.bad || (!skipped_tail && !c.is_empty()) {
            return Ok(Some(false));
        }
        Ok(Some(true))
    }
}
