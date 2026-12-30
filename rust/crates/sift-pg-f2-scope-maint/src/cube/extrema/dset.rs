use super::*;

#[inline]
pub(crate) fn ext_merge2(
    s: &SiftScopeShapeC,
    m: u32,
    dst_has: bool,
    src_has: bool,
    dmin: &mut i64,
    dmax: &mut i64,
    dmin_c: &mut u32,
    dmax_c: &mut u32,
    dmin2_p: &mut u32,
    dmax2_p: &mut u32,
    smin: i64,
    smax: i64,
    smin_c: u32,
    smax_c: u32,
    smin2_p: u32,
    smax2_p: u32,
) {
    sift_f2_cube::shape::ext_merge2_raw(
        mm_test(s.float_meas, m),
        dst_has,
        src_has,
        dmin,
        dmax,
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
    );
}

#[inline]
pub(crate) fn ext_add_one2(
    s: &SiftScopeShapeC,
    m: u32,
    first: bool,
    v: i64,
    minp: &mut i64,
    maxp: &mut i64,
    min_c: &mut u32,
    max_c: &mut u32,
    min2_p: &mut u32,
    max2_p: &mut u32,
) {
    sift_f2_cube::shape::ext_add_one2_raw(
        mm_test(s.float_meas, m),
        first,
        v,
        minp,
        maxp,
        min_c,
        max_c,
        min2_p,
        max2_p,
    );
}

#[inline]
pub(crate) fn ext_sub2(
    s: &SiftScopeShapeC,
    m: u32,
    src_has: bool,
    rem_nn: u64,
    dmin: &mut i64,
    dmax: &mut i64,
    dmin_c: &mut u32,
    dmax_c: &mut u32,
    dmin2_p: &mut u32,
    dmax2_p: &mut u32,
    smin: i64,
    smax: i64,
    smin_c: u32,
    smax_c: u32,
    smin2_p: u32,
    smax2_p: u32,
) -> bool {
    sift_f2_cube::extrema_sub::ext_sub2_raw(
        mm_test(s.float_meas, m),
        src_has,
        rem_nn,
        dmin,
        dmax,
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
    )
}

pub(crate) use sift_f2_cube::extrema_sub::{time_add_one, time_sub};
pub(crate) use sift_f2_cube::shape::time_merge;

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
    ext_add_one2(
        sh,
        m,
        first,
        v,
        &mut l.min,
        &mut l.max,
        &mut l.min_cnt,
        &mut l.max_cnt,
        &mut l.min2_pack,
        &mut l.max2_pack,
    );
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
            return sift_pg_base::guard::opt_slice(
                a.leaf,
                (u32::from(a.shape.nmeas) - mm_popcount(a.null_leaves)) as usize,
            )[m as usize];
        }
        if !mm_test(a.null_leaves, m) {
            let slot = m - mm_popcount_below(a.null_leaves, m);
            return sift_pg_base::guard::opt_slice(
                a.leaf,
                (u32::from(a.shape.nmeas) - mm_popcount(a.null_leaves)) as usize,
            )[slot as usize];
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
) -> Result<i64, sift_host::SiftError> {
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
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope cube: dictionary code outside its part dictionary",
            ));
        }
        Ok(i64::from(
            sift_pg_base::guard::opt_slice(dm, mref.nmap[d as usize] as usize)[v as usize],
        ))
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
    let sl = unsafe { sift_pg_base::guard::opt_slice(s.ids, s.n as usize) };
    sl.binary_search(&id).is_ok()
}

pub(crate) fn dset_full_has(s: &SiftScopeDSetC, ids: &[i64]) -> bool {
    if ids.len() == 1 {
        return dset_has_one(s, ids[0]);
    }
    let dst = unsafe { sift_pg_base::guard::opt_slice(s.ids, s.n as usize) };
    sift_f2_cube::extrema_sub::dset_slice_contains_all(dst, ids)
}

pub(crate) fn dset_norm(s: &mut SiftScopeDSetC) {
    if s.overflow || s.sorted == s.n || s.ids.is_null() {
        return;
    }
    let (sorted, total) = (s.sorted as usize, s.n as usize);
    let ids = unsafe { sift_pg_base::guard::opt_slice_mut(s.ids, total) };
    match sift_f2_cube::extrema_sub::dset_normalize_slice(ids, sorted, SIFT_SCOPE_DSET_CAP as usize)
    {
        Some(u) => {
            s.n = u as u32;
            s.sorted = u as u32;
        }
        None => dset_mark_overflow(s),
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
        &mut dex.min_cnt,
        &mut dex.max_cnt,
        &mut dex.min2_pack,
        &mut dex.max2_pack,
        sex.min,
        sex.max,
        sex.min_cnt,
        sex.max_cnt,
        sex.min2_pack,
        sex.max2_pack,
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
    ext_merge2(
        s,
        m,
        dst_has,
        src_has,
        &mut l.min,
        &mut l.max,
        &mut l.min_cnt,
        &mut l.max_cnt,
        &mut l.min2_pack,
        &mut l.max2_pack,
        smin,
        smax,
        smin_c,
        smax_c,
        smin2_p,
        smax2_p,
    );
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
    ext_sub2(
        s,
        m,
        has_s,
        d_nn,
        &mut dex.min,
        &mut dex.max,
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
    )
}
