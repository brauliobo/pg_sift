use super::*;
use crate::f2::cube::abi::{SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC};
use crate::f2::cube::dim::sift_sdim_overflow;
use crate::f2::cube::extrema::{leaf_merge, meas_cmp_shape, mm_eq};
use sift_pg_base::zero::FromZeros;

const STACK_NG: usize = 256;

#[inline(always)]
pub(crate) fn fast_get_var(cr: &mut WireCurC) -> u64 {
    if cr.p < cr.end {
        let b = unsafe { *cr.p as u8 };
        if b < 0x80 {
            cr.p = unsafe { cr.p.add(1) };
            return u64::from(b);
        }
    }
    cr.get_var()
}

#[inline(always)]
fn ne_i64_at(s: &[u8], off: usize) -> i64 {
    i64::from_ne_bytes([
        s[off],
        s[off + 1],
        s[off + 2],
        s[off + 3],
        s[off + 4],
        s[off + 5],
        s[off + 6],
        s[off + 7],
    ])
}

#[inline(always)]
pub(crate) fn fast_get_f64(cr: &mut WireCurC) -> f64 {
    if cr.avail() >= 8 {
        let b = unsafe {
            let s = sift_pg_base::guard::opt_slice(cr.p.cast::<u8>(), 8);
            [s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]
        };
        cr.p = unsafe { cr.p.add(8) };
        f64::from_ne_bytes(b)
    } else {
        cr.bad = true;
        0.0
    }
}

#[inline(always)]
pub(crate) fn fast_get_extrema(cr: &mut WireCurC, float_bits: bool) -> (i64, i64) {
    if float_bits {
        if cr.avail() >= 16 {
            let s = unsafe { sift_pg_base::guard::opt_slice(cr.p.cast::<u8>(), 16) };
            let mn = i64::from_ne_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
            let mx = i64::from_ne_bytes([s[8], s[9], s[10], s[11], s[12], s[13], s[14], s[15]]);
            cr.p = unsafe { cr.p.add(16) };
            (mn, mx)
        } else {
            cr.bad = true;
            (0, 0)
        }
    } else {
        let v1 = wire_unzig(fast_get_var(cr));
        let v2 = wire_unzig(fast_get_var(cr));
        (v1, v2)
    }
}

#[inline(always)]
fn fast_get_cnt_p2(cr: &mut WireCurC) -> u64 {
    let v = fast_get_var(cr);
    if cr.bad || v > u64::MAX - 2 {
        cr.bad = true;
        return 0;
    }
    v + 2
}

#[inline]
pub(crate) fn read_sparse_nns(
    cr: &mut WireCurC,
    mode: u8,
    nn_bits: &[u8],
    nns: &mut [u64],
) -> Option<u64> {
    if mode == 1 {
        let (mut p, end) = (cr.p, cr.end);
        for dst_nn in nns.iter_mut() {
            if p < end {
                let b = unsafe { *p as u8 };
                if b < 0x80 {
                    p = unsafe { p.add(1) };
                    *dst_nn = u64::from(b) + 1;
                    continue;
                }
            }
            cr.p = p;
            let nn = cr.get_var().wrapping_add(1);
            if cr.bad || nn == 0 {
                cr.bad = true;
                return None;
            }
            *dst_nn = nn;
            p = cr.p;
        }
        cr.p = p;
        return Some(nns.len() as u64);
    }
    let mut cnt = 0u64;
    for (g, dst_nn) in nns.iter_mut().enumerate() {
        if ((nn_bits[g >> 3] >> (g & 7)) & 1) != 0 {
            let nn = fast_get_var(cr).wrapping_add(1);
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
    cr: &mut WireCurC,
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
        let lo = if ((cbits[(k * 2) >> 3] >> ((k * 2) & 7)) & 1) != 0 {
            fast_get_cnt_p2(cr)
        } else {
            1
        };
        let hi = if ((cbits[(k * 2 + 1) >> 3] >> ((k * 2 + 1) & 7)) & 1) != 0 {
            fast_get_cnt_p2(cr)
        } else {
            1
        };
        if cr.bad
            || lo > u64::from(u32::MAX)
            || hi > u64::from(u32::MAX)
            || lo > nn
            || hi > nn - lo
        {
            cr.bad = true;
            return false;
        }
        on_counts(g, lo as u32, hi as u32);
    }
    true
}

#[inline]
pub(crate) fn read_dim_bins_buf(
    cr: &mut WireCurC,
    mode: u8,
    nns: &[u64],
    bins_buf: &mut [[u64; 5]],
) -> bool {
    if mode == 1 {
        let (mut p, end) = (cr.p, cr.end);
        for b in 0..5 {
            for (g, &nn) in nns.iter().enumerate() {
                let v = if p < end && unsafe { *p as u8 } < 0x80 {
                    let x = u64::from(unsafe { *p as u8 });
                    p = unsafe { p.add(1) };
                    x
                } else {
                    cr.p = p;
                    let x = cr.get_var();
                    if cr.bad {
                        return false;
                    }
                    p = cr.p;
                    x
                };
                if v > nn {
                    cr.p = p;
                    cr.bad = true;
                    return false;
                }
                bins_buf[g][b] = v;
            }
        }
        cr.p = p;
        return true;
    }
    for b in 0..5 {
        for (g, &nn) in nns.iter().enumerate() {
            if nn == 0 {
                continue;
            }
            let v = fast_get_var(cr);
            if v > nn {
                cr.bad = true;
                return false;
            }
            bins_buf[g][b] = v;
        }
    }
    !cr.bad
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
        if mn == mx || meas_cmp_shape(sh, m, mn, mx) == 0 {
            let v = if nn <= u64::from(u32::MAX) {
                nn as u32
            } else {
                0
            };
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
        let ext_sz = if sh.minmax {
            size_of::<SiftScopeGroupExtC>()
        } else {
            0
        };
        let b_base = m_base + nmeas * (size_of::<SiftScopeGroupMC>() + ext_sz);
        Self {
            gs,
            m_base,
            e_base,
            b_base,
        }
    }
}

#[inline]
pub(crate) fn slice_or_vec<'a, T: Copy>(
    stack: &'a mut [T],
    heap: &'a mut Vec<T>,
    len: usize,
    init: T,
) -> &'a mut [T] {
    if len <= stack.len() {
        &mut stack[..len]
    } else {
        if heap.len() < len {
            heap.resize(len, init);
        }
        &mut heap[..len]
    }
}

unsafe fn fold_dim_sparse(
    cr: &mut WireCurC,
    dst: *mut SiftScopeCubeAccC,
    i: u32,
    wire_dim_bins: bool,
    ext_mode: u8,
) {
    unsafe {
        let ar = &mut *dst;
        let ndims = u32::from(ar.shape.ndims);
        let d_ptr: *mut SiftScopeDimC = if i < ndims {
            &mut ar.dim[i as usize]
        } else {
            &mut ar.rollup[(i - ndims) as usize]
        };
        if i >= ndims {
            let def = ar.shape.rollup[(i - ndims) as usize];
            let nd = cr.get_u8();
            if cr.bad || nd != def.nd {
                cr.bad = true;
                return;
            }
            let mut rdims = [0u8; crate::f2::cube::abi::SIFT_SCOPE_RDIMS_CAP];
            cr.get_bytes(&mut rdims[..usize::from(nd)]);
            if cr.bad || rdims[..usize::from(nd)] != def.dim[..usize::from(nd)] {
                cr.bad = true;
                return;
            }
        }
        let ng = fast_get_var(cr);
        let ovf = cr.get_u8() != 0;
        let nk = u32::from((*d_ptr).nk);
        if cr.bad || ng > u64::from(crate::f2::cube::cube::sift_dim_limit(&*d_ptr)) {
            cr.bad = true;
            return;
        }
        if ovf {
            sift_sdim_overflow(d_ptr);
        }
        if (*d_ptr).overflow {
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
            return;
        }
        let ng_u = ng as usize;
        let mut stack_idx = [0u32; STACK_NG];
        let mut heap_idx = Vec::new();
        let didx = slice_or_vec(&mut stack_idx, &mut heap_idx, ng_u, 0u32);
        let gs = rec_size(&ar.shape, nk);
        let mut key = [0i64; crate::f2::cube::abi::SIFT_SCOPE_RDIMS_CAP];
        let mut overflowed = false;
        for g in 0..ng_u {
            if cr.bad {
                return;
            }
            if nk == 1 {
                key[0] = if g == 0 {
                    wire_unzig(fast_get_var(cr))
                } else {
                    key[0].wrapping_add(fast_get_var(cr) as i64)
                };
            } else if g == 0 {
                for k in key.iter_mut().take(nk as usize) {
                    *k = wire_unzig(fast_get_var(cr));
                }
            } else {
                for k in key.iter_mut().take(nk as usize) {
                    *k = k.wrapping_add(wire_unzig(fast_get_var(cr)));
                }
            }
            if !overflowed {
                let drec =
                    crate::f2::cube::dim::sift_sdim_group_for(&ar.shape, d_ptr, key.as_ptr());
                if drec.is_null() {
                    overflowed = true;
                } else {
                    let base = (*d_ptr).groups;
                    didx[g] = (drec.offset_from(base) as usize / gs) as u32;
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
            return;
        }
        let base = (*d_ptr).groups;
        for &di in didx.iter() {
            if cr.bad {
                return;
            }
            let cnt = fast_get_var(cr);
            *rec_cnt_mut(base.add((di as usize) * gs), nk) += cnt;
        }
        let lay = DimRecLayout::new(&ar.shape, nk);
        let (m_base, e_base, b_base) = (lay.m_base, lay.e_base, lay.b_base);
        let mask_bytes = ng_u.div_ceil(8);
        let mut stack_bits = [0u8; 256];
        let mut heap_bits = Vec::new();
        let nn_bits = slice_or_vec(&mut stack_bits, &mut heap_bits, mask_bytes, 0u8);
        let mut stack_nns = [0u64; STACK_NG];
        let mut heap_nns = Vec::new();
        let nns = slice_or_vec(&mut stack_nns, &mut heap_nns, ng_u, 0u64);
        let mut stack_had = [false; STACK_NG];
        let mut heap_had = Vec::new();
        let had_old = slice_or_vec(&mut stack_had, &mut heap_had, ng_u, false);
        let mut stack_ext = [SiftScopeGroupExtC::default(); STACK_NG];
        let mut heap_ext = Vec::new();
        let s_ext = if ar.shape.minmax {
            slice_or_vec(&mut stack_ext, &mut heap_ext, ng_u, SiftScopeGroupExtC::default())
        } else {
            &mut []
        };
        let mut stack_diff = [0u32; STACK_NG];
        let mut heap_diff = Vec::new();
        let diff_g = if ar.shape.minmax {
            slice_or_vec(&mut stack_diff, &mut heap_diff, ng_u, 0u32)
        } else {
            &mut []
        };
        let mut stack_bins = [[0u64; 5]; STACK_NG];
        let mut heap_bins = Vec::new();
        let want_counts = (ext_mode & SIFT_EXT_WIRE_COUNTS) != 0;
        let sh = &ar.shape;
        for m in 0..u32::from(sh.nmeas) {
            if cr.bad {
                return;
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
                cr.get_bytes(nn_bits);
                if cr.bad {
                    return;
                }
            }
            if read_sparse_nns(cr, mode, nn_bits, nns).is_none() {
                return;
            }
            let mi = m as usize;
            let is_flt = mm_test(sh.float_meas, m);
            let m_off = m_base + mi * size_of::<SiftScopeGroupMC>();
            if mode == 1 && is_flt {
                let need_bytes = ng_u * 8;
                if cr.avail() < need_bytes {
                    cr.bad = true;
                    return;
                }
                let src = sift_pg_base::guard::opt_slice(cr.p.cast::<u8>(), need_bytes);
                cr.p = cr.p.add(need_bytes);
                for g in 0..ng_u {
                    let gm = &mut *base
                        .add((didx[g] as usize) * gs + m_off)
                        .cast::<SiftScopeGroupMC>();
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
                    let gm = &mut *base
                        .add((didx[g] as usize) * gs + m_off)
                        .cast::<SiftScopeGroupMC>();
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
                    return;
                }
            }
            if sh.minmax {
                let mut nnc = 0usize;
                if mode == 1 && is_flt {
                    let need_bytes = ng_u * 16;
                    if cr.avail() < need_bytes {
                        cr.bad = true;
                        return;
                    }
                    let src = sift_pg_base::guard::opt_slice(cr.p.cast::<u8>(), need_bytes);
                    cr.p = cr.p.add(need_bytes);
                    for g in 0..ng_u {
                        let off = g * 16;
                        let (mn, mx) = (ne_i64_at(src, off), ne_i64_at(src, off + 8));
                        init_ext_entry(
                            sh, m, g, nns[g], mn, mx, want_counts, &mut s_ext[g], diff_g, &mut nnc,
                        );
                    }
                } else {
                    for g in 0..ng_u {
                        let nn = nns[g];
                        if nn == 0 {
                            continue;
                        }
                        let (mn, mx) = fast_get_extrema(cr, is_flt);
                        init_ext_entry(
                            sh, m, g, nn, mn, mx, want_counts, &mut s_ext[g], diff_g, &mut nnc,
                        );
                    }
                    if cr.bad {
                        return;
                    }
                }
                if want_counts
                    && !read_ext_counts_for_diff(cr, nns, &diff_g[..nnc], |g, lo, hi| {
                        s_ext[g].min_cnt = lo;
                        s_ext[g].max_cnt = hi;
                    })
                {
                    return;
                }
                let e_off = e_base + mi * size_of::<SiftScopeGroupExtC>();
                for g in 0..ng_u {
                    if nns[g] == 0 {
                        continue;
                    }
                    let dex = &mut *base
                        .add((didx[g] as usize) * gs + e_off)
                        .cast::<SiftScopeGroupExtC>();
                    crate::f2::cube::cube::ops::ext_merge_group_fast(
                        sh,
                        m,
                        is_flt,
                        had_old[g],
                        dex,
                        &s_ext[g],
                    );
                }
            }
            if wire_dim_bins && mm_test(sh.bin_meas, m) {
                let ord = shape_bin_ord(sh, m) as usize;
                let b_off = b_base + ord * size_of::<SiftScopeGroupBinsC>();
                let bins_buf = slice_or_vec(&mut stack_bins, &mut heap_bins, ng_u, [0u64; 5]);
                if !read_dim_bins_buf(cr, mode, nns, bins_buf) {
                    return;
                }
                for g in 0..ng_u {
                    if nns[g] == 0 {
                        continue;
                    }
                    let dbin = &mut *base
                        .add((didx[g] as usize) * gs + b_off)
                        .cast::<SiftScopeGroupBinsC>();
                    let sb = &bins_buf[g];
                    for b in 0..5 {
                        dbin.bin_n[b] += sb[b];
                    }
                }
            }
        }
    }
}

/// Directly fold an inline sparse-column cube wire slice into an existing `dst`
/// accumulator without allocating a temporary `SiftScopeCubeAccC` or running
/// `sift_rs_f2a_scube_merge`. Returns `None` if the wire format uses any flag
/// or shape that requires the general decode+merge path (leaving `dst` untouched).
pub(crate) unsafe fn scube_fold_bytes_into(
    p: *const c_char,
    len: u32,
    dst: *mut SiftScopeCubeAccC,
) -> Option<bool> {
    unsafe {
        let hsz = size_of::<SiftScopeCubeHeaderC>() as u32;
        if len < hsz {
            return None;
        }
        let mut h = SiftScopeCubeHeaderC::default();
        sift_pg_base::guard::copy_opt(
            p.cast::<u8>(),
            ptr::from_mut(&mut h).cast::<u8>(),
            hsz as usize,
        );
        let req_flags = SIFT_SCUBE_FLOAT_BITS | SIFT_SCUBE_COLUMNS | SIFT_SCUBE_SPARSE_DIM;
        let forbid_flags = SIFT_SCUBE_COMPACT
            | SIFT_SCUBE_LZ4
            | SIFT_SCUBE_EXTERNAL_DSETS
            | SIFT_SCUBE_EXTERNAL_GROUPS
            | SIFT_SCUBE_HAS_DSETS
            | SIFT_SCUBE_DSET_FRAME
            | SIFT_SCUBE_EXTREMA_TOP2;
        if (h.flags & !SIFT_SCUBE_KNOWN) != 0
            || (h.flags & req_flags) != req_flags
            || (h.flags & forbid_flags) != 0
            || h.comp_len != h.raw_len
            || h.comp_len != len - hsz
        {
            return None;
        }
        let dr = &mut *dst;
        let wire_dim_bins = (h.flags & SIFT_SCUBE_DIM_BINS) != 0;
        let minmax = (h.flags & SIFT_SCUBE_MINMAX) != 0;
        if h.nleaf_aggs != dr.shape.nmeas
            || h.ndims != dr.shape.ndims
            || h.nrollups != u16::from(dr.shape.nrollups)
            || minmax != dr.shape.minmax
            || wire_dim_bins != dr.shape.dim_bins
            || dr.shape.ndsets != 0
            || mm_any(dr.null_leaves)
        {
            return None;
        }
        let mut c = WireCurC::from_raw(p.add(hsz as usize), h.raw_len as usize);
        let has_time = c.get_u8() != 0;
        let (time_min, time_max) = fast_get_extrema(&mut c, true);
        let mut tmp_acc: SiftScopeCubeAccC = FromZeros::new_zeroed();
        tmp_acc.shape = SiftScopeShapeC {
            nmeas: h.nleaf_aggs,
            ndims: h.ndims,
            nrollups: h.nrollups as u8,
            minmax,
            ..SiftScopeShapeC::default()
        };
        tmp_acc.row_count = h.row_count;
        tmp_acc.has_time = has_time;
        tmp_acc.time_min = time_min;
        tmp_acc.time_max = time_max;
        if (h.flags & SIFT_SCUBE_EXTREMA_COUNTS) != 0 {
            get_time_counts(&mut c, &mut tmp_acc);
        }
        let nmeas = usize::from(h.nleaf_aggs);
        let mut tmp_leaves = [SiftScopeLeafAggC::default(); SIFT_SCOPE_MEAS_CAP as usize];
        tmp_acc.leaf = tmp_leaves.as_mut_ptr();
        let nulls = get_null_leaves(&mut c, &h, &mut tmp_acc.shape);
        for mi in 0..nmeas {
            if c.bad {
                break;
            }
            get_leaf(
                &mut c,
                &mut tmp_leaves[mi],
                &mut tmp_acc.shape,
                mi as u32,
                nulls,
                h.row_count,
                true,
            );
        }
        if !c.bad && (h.flags & SIFT_SCUBE_EXTREMA_COUNTS) != 0 {
            get_leaf_ext_counts(&mut c, &mut tmp_acc);
        }
        if c.bad {
            return Some(false);
        }
        if wire_dim_bins && !mm_any(tmp_acc.shape.bin_meas) {
            return Some(false);
        }
        if !mm_eq(tmp_acc.shape.float_meas, dr.shape.float_meas)
            || (wire_dim_bins && !mm_eq(tmp_acc.shape.bin_meas, dr.shape.bin_meas))
        {
            return None;
        }
        let dst_rows = dr.row_count;
        for mi in 0..nmeas {
            leaf_merge(
                &dr.shape,
                mi as u32,
                &mut *dr.leaf.add(mi),
                dst_rows,
                &tmp_leaves[mi],
                h.row_count,
            );
        }
        crate::f2::cube::cube::ops::scube_merge_time(dr, &tmp_acc);
        dr.row_count += h.row_count;
        let ndall = u32::from(dr.shape.ndims) + u32::from(dr.shape.nrollups);
        let ext_mode = ext_wire_mode(h.flags);
        for i in 0..ndall {
            if c.bad {
                break;
            }
            fold_dim_sparse(&mut c, dst, i, wire_dim_bins, ext_mode);
        }
        if c.bad || c.p != c.end {
            return Some(false);
        }
        Some(true)
    }
}
