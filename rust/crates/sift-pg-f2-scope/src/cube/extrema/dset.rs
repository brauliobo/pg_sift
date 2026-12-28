use super::*;
pub(crate) struct ExtMerge2Args<'a0, 'a1, 'a2, 'a3> {
    pub(crate) dmin_c: &'a0 mut u32,
    pub(crate) dmax_c: &'a1 mut u32,
    pub(crate) dmin2_p: &'a2 mut u32,
    pub(crate) dmax2_p: &'a3 mut u32,
    pub(crate) smin: i64,
    pub(crate) smax: i64,
    pub(crate) smin_c: u32,
    pub(crate) smax_c: u32,
    pub(crate) smin2_p: u32,
    pub(crate) smax2_p: u32,
}
pub(crate) fn ext_merge2(
    s: &SiftScopeShapeC,
    m: u32,
    dst_has: bool,
    src_has: bool,
    dmin: &mut i64,
    dmax: &mut i64,
    ExtMerge2Args {
        dmin_c,
        dmax_c,
        dmin2_p,
        dmax2_p,
        smin,
        smax,
        smin_c,
        smax_c,
        smin2_p,
        smax2_p,
    }: ExtMerge2Args<'_, '_, '_, '_>,
) {
    sift_f2_cube::shape::ext_merge2_raw(sift_f2_cube::shape::ExtMerge2RawArgs {
        is_float: mm_test(s.float_meas, m),
        dst_has: dst_has,
        src_has: src_has,
        dmin: dmin,
        dmax: dmax,
        dmin_c: dmin_c,
        dmax_c: dmax_c,
        dmin2_p: dmin2_p,
        dmax2_p: dmax2_p,
        smin: smin,
        smax: smax,
        smin_c: smin_c,
        smax_c: smax_c,
        smin2_p: smin2_p,
        smax2_p: smax2_p,
    });
}
pub(crate) struct ExtAddOne2Args<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) s: &'a0 SiftScopeShapeC,
    pub(crate) m: u32,
    pub(crate) first: bool,
    pub(crate) v: i64,
    pub(crate) minp: &'a1 mut i64,
    pub(crate) maxp: &'a2 mut i64,
    pub(crate) min_c: &'a3 mut u32,
    pub(crate) max_c: &'a4 mut u32,
    pub(crate) min2_p: &'a5 mut u32,
    pub(crate) max2_p: &'a6 mut u32,
}
pub(crate) fn ext_add_one2(
    ExtAddOne2Args {
        s,
        m,
        first,
        v,
        minp,
        maxp,
        min_c,
        max_c,
        min2_p,
        max2_p,
    }: ExtAddOne2Args<'_, '_, '_, '_, '_, '_, '_>,
) {
    ext_merge2(
        s,
        m,
        !first,
        true,
        minp,
        maxp,
        ExtMerge2Args {
            dmin_c: min_c,
            dmax_c: max_c,
            dmin2_p: min2_p,
            dmax2_p: max2_p,
            smin: v,
            smax: v,
            smin_c: 1,
            smax_c: 1,
            smin2_p: 0,
            smax2_p: 0,
        },
    );
}
struct ExtSubSide2Args<'a0, 'a1, 'a2, 'a3> {
    s: &'a0 SiftScopeShapeC,
    m: u32,
    dir: i32,
    d1: &'a1 mut i64,
    dc1: &'a2 mut u32,
    dp2: &'a3 mut u32,
    s1: i64,
    sc1: u32,
    sp2: u32,
    s_other: i64,
}
fn ext_sub_side2(
    ExtSubSide2Args {
        s,
        m,
        dir,
        d1,
        dc1,
        dp2,
        s1,
        sc1,
        sp2,
        s_other,
    }: ExtSubSide2Args<'_, '_, '_, '_>,
) -> bool {
    let is_flt = mm_test(s.float_meas, m);
    let c = dir * meas_cmp_shape(s, m, s1, *d1);
    if is_flt {
        *dp2 = 0;
        if c != 0 {
            return false;
        }
        if *dc1 > 0 && sc1 > 0 && *dc1 > sc1 {
            *dc1 -= sc1;
            return false;
        }
        *dc1 = 0;
        return true;
    }
    let dc2 = ext_pack_cnt(*dp2);
    let sc2 = ext_pack_cnt(sp2);
    let d2v = if dc2 > 0 {
        if dir > 0 {
            (*d1 as u64).wrapping_sub(u64::from(ext_pack_delta(*dp2))) as i64
        } else {
            (*d1 as u64).wrapping_add(u64::from(ext_pack_delta(*dp2))) as i64
        }
    } else {
        0
    };
    let s2v = if sc2 > 0 {
        if dir > 0 {
            (s1 as u64).wrapping_sub(u64::from(ext_pack_delta(sp2))) as i64
        } else {
            (s1 as u64).wrapping_add(u64::from(ext_pack_delta(sp2))) as i64
        }
    } else {
        0
    };
    if c != 0 {
        if dc2 > 0 {
            let c2 = dir * cmp3_i64(s1, d2v);
            if c2 == 0 {
                if dc2 == SIFT_EXT_TOP2_CNT_SAT {
                    if sc1 == 0 || sc1 >= u32::from(SIFT_EXT_TOP2_CNT_SAT) {
                        *dp2 = 0;
                    }
                } else if sc1 > 0 && u32::from(dc2) > sc1 {
                    *dp2 = ext_pack_make(ext_pack_delta(*dp2), (u32::from(dc2) - sc1) as u8);
                } else {
                    *dp2 = 0;
                }
            } else if c2 > 0 && dir * cmp3_i64(s_other, d2v) <= 0 {
                *dp2 = 0;
            }
        }
        return false;
    }
    if *dc1 > 0 && sc1 > 0 && *dc1 > sc1 {
        *dc1 -= sc1;
        if dc2 > 0 {
            if sc2 > 0 && s2v == d2v {
                if dc2 == SIFT_EXT_TOP2_CNT_SAT {
                    if sc2 == SIFT_EXT_TOP2_CNT_SAT {
                        *dp2 = 0;
                    }
                } else if dc2 > sc2 {
                    *dp2 = ext_pack_make(ext_pack_delta(*dp2), dc2 - sc2);
                } else {
                    *dp2 = 0;
                }
            } else if dir * cmp3_i64(s_other, d2v) <= 0 {
                *dp2 = 0;
            }
        }
        return false;
    }
    if *dc1 > 0 && sc1 > 0 && *dc1 == sc1 && dc2 > 0 {
        if dir * cmp3_i64(s_other, d2v) > 0 {
            *d1 = d2v;
            *dc1 = if dc2 == SIFT_EXT_TOP2_CNT_SAT {
                0
            } else {
                u32::from(dc2)
            };
            *dp2 = 0;
            return false;
        }
        if sc2 > 0 {
            let c2 = dir * cmp3_i64(s2v, d2v);
            if c2 < 0 {
                *d1 = d2v;
                *dc1 = if dc2 == SIFT_EXT_TOP2_CNT_SAT {
                    0
                } else {
                    u32::from(dc2)
                };
                *dp2 = 0;
                return false;
            }
            if c2 == 0 && dc2 > sc2 {
                *d1 = d2v;
                *dc1 = if dc2 == SIFT_EXT_TOP2_CNT_SAT {
                    0
                } else {
                    u32::from(dc2 - sc2)
                };
                *dp2 = 0;
                return false;
            }
        }
    }
    *dc1 = 0;
    *dp2 = 0;
    true
}
pub(crate) struct ExtSub2Args<'a3, 'a4, 'a5, 'a6> {
    pub(crate) dmin_c: &'a3 mut u32,
    pub(crate) dmax_c: &'a4 mut u32,
    pub(crate) dmin2_p: &'a5 mut u32,
    pub(crate) dmax2_p: &'a6 mut u32,
    pub(crate) smin: i64,
    pub(crate) smax: i64,
    pub(crate) smin_c: u32,
    pub(crate) smax_c: u32,
    pub(crate) smin2_p: u32,
    pub(crate) smax2_p: u32,
}
pub(crate) fn ext_sub2(
    s: &SiftScopeShapeC,
    m: u32,
    src_has: bool,
    rem_nn: u64,
    dmin: &mut i64,
    dmax: &mut i64,
    ExtSub2Args {
        dmin_c,
        dmax_c,
        dmin2_p,
        dmax2_p,
        smin,
        smax,
        smin_c,
        smax_c,
        smin2_p,
        smax2_p,
    }: ExtSub2Args<'_, '_, '_, '_>,
) -> bool {
    if !src_has {
        return false;
    }
    if rem_nn == 0 {
        *dmin = 0;
        *dmax = 0;
        *dmin_c = 0;
        *dmax_c = 0;
        *dmin2_p = 0;
        *dmax2_p = 0;
        return false;
    }
    let l1 = ext_sub_side2(ExtSubSide2Args {
        s,
        m,
        dir: -1,
        d1: dmin,
        dc1: dmin_c,
        dp2: dmin2_p,
        s1: smin,
        sc1: smin_c,
        sp2: smin2_p,
        s_other: smax,
    });
    let l2 = ext_sub_side2(ExtSubSide2Args {
        s,
        m,
        dir: 1,
        d1: dmax,
        dc1: dmax_c,
        dp2: dmax2_p,
        s1: smax,
        sc1: smax_c,
        sp2: smax2_p,
        s_other: smin,
    });
    l1 || l2
}
pub(crate) use sift_f2_cube::shape::{TimeMergeArgs, time_merge};
pub(crate) fn time_add_one(
    has_time: &mut bool,
    tmin: &mut i64,
    tmax: &mut i64,
    tnn: &mut u64,
    tmin_c: &mut u64,
    tmax_c: &mut u64,
    t: i64,
) {
    time_merge(
        has_time,
        tmin,
        tmax,
        tnn,
        tmin_c,
        tmax_c,
        TimeMergeArgs::new(true, t, t, 1, 1, 1),
    );
}
pub(crate) struct TimeSubArgs {
    pub(crate) shas: bool,
    pub(crate) smin: i64,
    pub(crate) smax: i64,
    pub(crate) snn: u64,
    pub(crate) smin_c: u64,
    pub(crate) smax_c: u64,
    pub(crate) rem_rows: u64,
}
pub(crate) fn time_sub(
    has_time: &mut bool,
    tmin: &mut i64,
    tmax: &mut i64,
    tnn: &mut u64,
    tmin_c: &mut u64,
    tmax_c: &mut u64,
    TimeSubArgs {
        shas,
        smin,
        smax,
        snn,
        smin_c,
        smax_c,
        rem_rows,
    }: TimeSubArgs,
) -> bool {
    if !shas || !*has_time {
        return false;
    }
    if rem_rows == 0 || (*tnn > 0 && snn > 0 && *tnn <= snn) {
        *has_time = false;
        *tmin = 0;
        *tmax = 0;
        *tnn = 0;
        *tmin_c = 0;
        *tmax_c = 0;
        return false;
    }
    *tnn = if *tnn > 0 && snn > 0 { *tnn - snn } else { 0 };
    let l1 = ext_sub_bound(smin == *tmin, tmin_c, smin_c);
    let l2 = ext_sub_bound(smax == *tmax, tmax_c, smax_c);
    l1 || l2
}
pub(crate) fn leaf_add_val(
    sh: &SiftScopeShapeC,
    bin_cut: *const [f64; 2],
    l: &mut SiftScopeLeafAggC,
    m: u32,
    first: bool,
    v: i64,
) {
    if mm_test(sh.float_meas, m) {
        leaf_add_f(l, f64::from_bits(v as u64));
    } else {
        let vi = i128::from(v);
        let sq = vi * vi;
        let sum = i128_from_a8(l.sum).wrapping_add(vi);
        l.sum = i128_to_a8(sum);
        let (sumsq, ovf) = i128_from_a8(l.sumsq).overflowing_add(sq);
        l.sumsq = i128_to_a8(sumsq);
        if ovf {
            l.zflags |= SIFT_SLA_SUMSQ_OVF;
        }
    }
    ext_add_one2(ExtAddOne2Args {
        s: sh,
        m,
        first,
        v,
        minp: &mut l.min,
        maxp: &mut l.max,
        min_c: &mut l.min_cnt,
        max_c: &mut l.max_cnt,
        min2_p: &mut l.min2_pack,
        max2_p: &mut l.max2_pack,
    });
    shape_bin_add(sh, bin_cut, l, m, v);
}
pub(crate) fn leaf_merge(
    s: &SiftScopeShapeC,
    m: u32,
    l: &mut SiftScopeLeafAggC,
    dst_rows: u64,
    o: &SiftScopeLeafAggC,
    src_rows: u64,
) {
    let dst_has = dst_rows > l.nnull;
    let src_has = src_rows > o.nnull;
    if (o.zflags & SIFT_SLA_SKIP) != 0 {
        l.zflags |= SIFT_SLA_SKIP;
        if mm_test(s.float_meas, m) {
            l.sum_f += o.sum_f;
        }
        return;
    }
    ext_merge2_leaf(s, m, dst_has, src_has, l, o);
    l.nnull = l.nnull.wrapping_add(o.nnull);
    l.sum = i128_to_a8(i128_from_a8(l.sum).wrapping_add(i128_from_a8(o.sum)));
    leaf_add_f(l, o.sum_f);
    l.zflags |= o.zflags & SIFT_SLA_SUMSQ_OVF;
    let (sumsq, ovf) = i128_from_a8(l.sumsq).overflowing_add(i128_from_a8(o.sumsq));
    l.sumsq = i128_to_a8(sumsq);
    if ovf {
        l.zflags |= SIFT_SLA_SUMSQ_OVF;
    }
    leaf_bin_merge(l, o);
}
pub(crate) fn leaf_at(a: &SiftScopeCubeAccC, m: u32) -> SiftScopeLeafAggC {
    unsafe {
        if !mm_any(a.null_leaves) {
            return *a.leaf.add(m as usize);
        }
        if !mm_test(a.null_leaves, m) {
            let slot = m - mm_popcount_below(a.null_leaves, m);
            return *a.leaf.add(slot as usize);
        }
        SiftScopeLeafAggC {
            zflags: leaf_flags(&a.shape, m),
            nnull: a.row_count,
            ..SiftScopeLeafAggC::default()
        }
    }
}
pub(crate) fn dim_key_checked(
    map: *const SiftScopeDictMapC,
    d: u32,
    v: i64,
    err: *mut SiftErrBuf,
) -> Result<i64, SiftStatus> {
    unsafe {
        if map.is_null() || v < 0 {
            return Ok(v);
        }
        let mref = &*map;
        let dm = mref.map[d as usize];
        if dm.is_null() {
            return Ok(v);
        }
        if (v as u64) >= u64::from(mref.nmap[d as usize]) {
            return Err(set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope cube: dictionary code outside its part dictionary",
            ));
        }
        Ok(i64::from(*dm.add(v as usize)))
    }
}
pub(crate) fn dset_mark_overflow(s: &mut SiftScopeDSetC) {
    if !s.ids.is_null() {
        unsafe { pfree(s.ids) };
    }
    s.ids = ptr::null_mut();
    s.n = 0;
    s.sorted = 0;
    s.cap = 0;
    s.overflow = true;
}
pub(crate) fn dset_has_one(s: &SiftScopeDSetC, id: i64) -> bool {
    if s.n == 0 || s.ids.is_null() {
        return false;
    }
    let sl = unsafe { slice::from_raw_parts(s.ids, s.n as usize) };
    sl.binary_search(&id).is_ok()
}
pub(crate) fn dset_full_has(s: &SiftScopeDSetC, ids: &[i64]) -> bool {
    if ids.len() == 1 {
        return dset_has_one(s, ids[0]);
    }
    let dst = unsafe { slice::from_raw_parts(s.ids, s.n as usize) };
    let mut j = 0usize;
    for (i, &id) in ids.iter().enumerate() {
        if i > 0 && id < ids[i - 1] {
            for &rem in &ids[i..] {
                if dst.binary_search(&rem).is_err() {
                    return false;
                }
            }
            return true;
        }
        while j < dst.len() && dst[j] < id {
            j += 1;
        }
        if j == dst.len() || dst[j] != id {
            return false;
        }
    }
    true
}
pub(crate) fn dset_norm(s: &mut SiftScopeDSetC) {
    unsafe {
        if s.overflow || s.sorted == s.n || s.ids.is_null() {
            return;
        }
        let (sorted, total) = (s.sorted as usize, s.n as usize);
        let ids = slice::from_raw_parts_mut(s.ids, total);
        ids[sorted..total].sort_unstable();
        if sorted == 0 {
            let mut u = 0usize;
            for k in 0..total {
                if u == 0 || ids[u - 1] != ids[k] {
                    if u == SIFT_SCOPE_DSET_CAP as usize {
                        dset_mark_overflow(s);
                        return;
                    }
                    ids[u] = ids[k];
                    u += 1;
                }
            }
            s.n = u as u32;
            s.sorted = u as u32;
            return;
        }
        let mcap = total.min(SIFT_SCOPE_DSET_CAP as usize);
        let merged_ptr = palloc(mcap * size_of::<i64>(), false).cast::<i64>();
        if merged_ptr.is_null() {
            return;
        }
        let merged = slice::from_raw_parts_mut(merged_ptr, mcap);
        let (mut i, mut j, mut u) = (0usize, sorted, 0usize);
        while i < sorted || j < total {
            let v = if j == total || (i < sorted && ids[i] <= ids[j]) {
                let val = ids[i];
                i += 1;
                val
            } else {
                let val = ids[j];
                j += 1;
                val
            };
            if u == 0 || merged[u - 1] != v {
                if u == SIFT_SCOPE_DSET_CAP as usize {
                    pfree(merged_ptr);
                    dset_mark_overflow(s);
                    return;
                }
                merged[u] = v;
                u += 1;
            }
        }
        ids[..u].copy_from_slice(&merged[..u]);
        pfree(merged_ptr);
        s.n = u as u32;
        s.sorted = u as u32;
    }
}

#[inline]
pub(crate) fn ext_sub2_rec(
    s: &SiftScopeShapeC,
    m: u32,
    has_s: bool,
    d_nn: u64,
    dex: &mut crate::f2::cube::abi::SiftScopeGroupExtC,
    sex: &crate::f2::cube::abi::SiftScopeGroupExtC,
) -> bool {
    ext_sub2(
        s,
        m,
        has_s,
        d_nn,
        &mut dex.min,
        &mut dex.max,
        ExtSub2Args {
            dmin_c: &mut dex.min_cnt,
            dmax_c: &mut dex.max_cnt,
            dmin2_p: &mut dex.min2_pack,
            dmax2_p: &mut dex.max2_pack,
            smin: sex.min,
            smax: sex.max,
            smin_c: sex.min_cnt,
            smax_c: sex.max_cnt,
            smin2_p: sex.min2_pack,
            smax2_p: sex.max2_pack,
        },
    )
}

#[inline]
fn ext_merge2_leaf(
    s: &SiftScopeShapeC,
    m: u32,
    dst_has: bool,
    src_has: bool,
    l: &mut SiftScopeLeafAggC,
    o: &SiftScopeLeafAggC,
) {
    let (smin, smax, smin_c, smax_c, smin2_p, smax2_p) =
        (o.min, o.max, o.min_cnt, o.max_cnt, o.min2_pack, o.max2_pack);
    let a = ExtMerge2Args {
        dmin_c: &mut l.min_cnt,
        dmax_c: &mut l.max_cnt,
        dmin2_p: &mut l.min2_pack,
        dmax2_p: &mut l.max2_pack,
        smin,
        smax,
        smin_c,
        smax_c,
        smin2_p,
        smax2_p,
    };
    ext_merge2(s, m, dst_has, src_has, &mut l.min, &mut l.max, a);
}

#[inline]
pub(crate) fn ext_sub2_leaf(
    s: &SiftScopeShapeC,
    m: u32,
    has_s: bool,
    d_nn: u64,
    dex: &mut SiftScopeLeafAggC,
    sex: &SiftScopeLeafAggC,
) -> bool {
    let (smin, smax, smin_c, smax_c, smin2_p, smax2_p) = (
        sex.min,
        sex.max,
        sex.min_cnt,
        sex.max_cnt,
        sex.min2_pack,
        sex.max2_pack,
    );
    let (dmin_c, dmax_c, dmin2_p, dmax2_p) = (
        &mut dex.min_cnt,
        &mut dex.max_cnt,
        &mut dex.min2_pack,
        &mut dex.max2_pack,
    );
    let a = ExtSub2Args {
        dmin_c,
        dmax_c,
        dmin2_p,
        dmax2_p,
        smin,
        smax,
        smin_c,
        smax_c,
        smin2_p,
        smax2_p,
    };
    ext_sub2(s, m, has_s, d_nn, &mut dex.min, &mut dex.max, a)
}
