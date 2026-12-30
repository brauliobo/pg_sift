//! Pure-Rust extrema subtraction (top-2 runner-up promotion), time-range
//! subtraction, and sorted distinct-set (`DSet`) lookup/normalization algorithms.

use crate::shape::{
    SIFT_EXT_TOP2_CNT_SAT, ext_pack_cnt, ext_pack_delta, ext_pack_make, f8_cmp, time_merge,
};

#[inline]
fn cmp3_i64(a: i64, b: i64) -> i32 {
    if a < b {
        -1
    } else if a > b {
        1
    } else {
        0
    }
}

#[inline]
fn meas_cmp_raw(is_flt: bool, a: i64, b: i64) -> i32 {
    if is_flt {
        match f8_cmp(f64::from_bits(a as u64), f64::from_bits(b as u64)) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Equal => 0,
            core::cmp::Ordering::Greater => 1,
        }
    } else {
        cmp3_i64(a, b)
    }
}

#[inline]
fn ext_sub_bound(hit: bool, dst_c: &mut u64, src_c: u64) -> bool {
    if !hit {
        return false;
    }
    if *dst_c > 0 && src_c > 0 && *dst_c > src_c {
        *dst_c -= src_c;
        return false;
    }
    *dst_c = 0;
    true
}

#[allow(clippy::too_many_arguments)]
pub fn ext_sub_side2_raw(
    is_flt: bool,
    dir: i32,
    d1: &mut i64,
    dc1: &mut u32,
    dp2: &mut u32,
    s1: i64,
    sc1: u32,
    sp2: u32,
    s_other: i64,
) -> bool {
    let c = dir * meas_cmp_raw(is_flt, s1, *d1);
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

#[allow(clippy::too_many_arguments)]
pub fn ext_sub2_raw(
    is_flt: bool,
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
    let l1 = ext_sub_side2_raw(
        is_flt, -1, dmin, dmin_c, dmin2_p, smin, smin_c, smin2_p, smax,
    );
    let l2 = ext_sub_side2_raw(
        is_flt, 1, dmax, dmax_c, dmax2_p, smax, smax_c, smax2_p, smin,
    );
    l1 || l2
}

pub fn time_add_one(
    has_time: &mut bool,
    tmin: &mut i64,
    tmax: &mut i64,
    tnn: &mut u64,
    tmin_c: &mut u64,
    tmax_c: &mut u64,
    t: i64,
) {
    time_merge(
        has_time, tmin, tmax, tnn, tmin_c, tmax_c, true, t, t, 1, 1, 1,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn time_sub(
    has_time: &mut bool,
    tmin: &mut i64,
    tmax: &mut i64,
    tnn: &mut u64,
    tmin_c: &mut u64,
    tmax_c: &mut u64,
    shas: bool,
    smin: i64,
    smax: i64,
    snn: u64,
    smin_c: u64,
    smax_c: u64,
    rem_rows: u64,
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

pub fn dset_slice_contains_all(dst: &[i64], ids: &[i64]) -> bool {
    if ids.len() == 1 {
        return dst.binary_search(&ids[0]).is_ok();
    }
    let mut rest = dst;
    for (i, &id) in ids.iter().enumerate() {
        if i > 0 && id < ids[i - 1] {
            for &rem in &ids[i..] {
                if dst.binary_search(&rem).is_err() {
                    return false;
                }
            }
            return true;
        }
        let skip = rest.iter().take_while(|&&v| v < id).count();
        rest = &rest[skip..];
        if rest.first() != Some(&id) {
            return false;
        }
    }
    true
}

/// Normalizes a partially-sorted `ids` buffer (`ids[..sorted]` already sorted and
/// deduplicated) in place, returning `Some(unique_len)` or `None` on overflow past `cap`.
pub fn dset_normalize_slice(ids: &mut [i64], sorted: usize, cap: usize) -> Option<usize> {
    let total = ids.len();
    ids[sorted..total].sort_unstable();
    if sorted == 0 {
        let mut u = 0usize;
        for k in 0..total {
            if u == 0 || ids[u - 1] != ids[k] {
                if u == cap {
                    return None;
                }
                ids[u] = ids[k];
                u += 1;
            }
        }
        return Some(u);
    }
    let mcap = total.min(cap);
    let mut merged = vec![0i64; mcap];
    let (mut left, mut right) = ids.split_at(sorted);
    let mut u = 0usize;
    while !left.is_empty() || !right.is_empty() {
        let v = match (left.first(), right.first()) {
            (Some(&a), Some(&b)) if a <= b => {
                left = &left[1..];
                a
            }
            (Some(&a), None) => {
                left = &left[1..];
                a
            }
            (_, Some(&b)) => {
                right = &right[1..];
                b
            }
            (None, None) => break,
        };
        if u == 0 || merged[u - 1] != v {
            if u == cap {
                return None;
            }
            merged[u] = v;
            u += 1;
        }
    }
    ids[..u].copy_from_slice(&merged[..u]);
    Some(u)
}
