//! Extrema count and top-2 runner-up wire codecs (`extrema_wire.h`).

use sift_f2_wire::meas_mask::{SiftMeasMask, put_varint_vec};

use crate::shape::{
    SIFT_EXT_TOP2_CNT_SAT, SIFT_EXT_TOP2_DELTA_MAX, SIFT_SLA_SKIP, SiftScopeCubeAcc, ext_pack_cnt,
    ext_pack_delta, ext_pack_make,
};
use crate::wire::{
    SIFT_EXT_TOP2_MIN_ROWS, SIFT_EXT_WIRE_COUNTS, SIFT_EXT_WIRE_TOP2, SIFT_EXT_WIRE_TOP2_FULL,
    SIFT_SCUBE_EXTREMA_COUNTS, SIFT_SCUBE_EXTREMA_TOP2, WireCur,
};

// ---------------------------------------------------------------------------
// Extrema wire helpers (`extrema_wire.h`)
// ---------------------------------------------------------------------------

#[inline]
pub const fn ext_wire_mode(flags: u16) -> u8 {
    (if (flags & SIFT_SCUBE_EXTREMA_COUNTS) != 0 {
        SIFT_EXT_WIRE_COUNTS
    } else {
        0
    }) | (if (flags & SIFT_SCUBE_EXTREMA_TOP2) != 0 {
        SIFT_EXT_WIRE_TOP2
    } else {
        0
    })
}

#[inline]
pub const fn ext_top2_min_rows(ext_mode: u8) -> u32 {
    if (ext_mode & SIFT_EXT_WIRE_TOP2_FULL) != 0 {
        2
    } else {
        SIFT_EXT_TOP2_MIN_ROWS
    }
}

#[inline]
const fn ext_want_top2_bound(cnt: u64, cnt2: u64) -> bool {
    cnt == 1 && cnt2 > 0
}

pub(crate) fn cube_has_exact_counts(a: &SiftScopeCubeAcc) -> bool {
    if a.row_count == 0 {
        return false;
    }
    if a.has_time && (a.time_nn == 0 || a.time_min_cnt == 0 || a.time_max_cnt == 0) {
        return false;
    }
    for l in &a.leaf {
        if a.row_count > l.nnull
            && (l.zflags & SIFT_SLA_SKIP) == 0
            && (l.min_cnt == 0 || l.max_cnt == 0)
        {
            return false;
        }
    }
    if a.shape.minmax {
        for dim in a.dims.iter().chain(a.rollups.iter()) {
            for rec in &dim.groups {
                for m in 0..usize::from(a.shape.nmeas) {
                    if rec.m[m].nn > 0 && (rec.ext[m].min_cnt == 0 || rec.ext[m].max_cnt == 0) {
                        return false;
                    }
                }
            }
        }
    }
    true
}

#[inline]
const fn pair_wants_top2(min_cnt: u32, min2_pack: u32, max_cnt: u32, max2_pack: u32) -> bool {
    ext_want_top2_bound(min_cnt as u64, ext_pack_cnt(min2_pack) as u64)
        || ext_want_top2_bound(max_cnt as u64, ext_pack_cnt(max2_pack) as u64)
}

pub(crate) fn cube_has_ext_top2(a: &SiftScopeCubeAcc, top2_min: u32) -> bool {
    if top2_min == 0 || a.row_count < u64::from(top2_min) {
        return false;
    }
    for (m, l) in a.leaf.iter().enumerate() {
        if a.row_count < l.nnull.saturating_add(u64::from(top2_min))
            || (l.zflags & SIFT_SLA_SKIP) != 0
            || a.shape.float_meas.test(m as u32)
        {
            continue;
        }
        if pair_wants_top2(l.min_cnt, l.min2_pack, l.max_cnt, l.max2_pack) {
            return true;
        }
    }
    if a.shape.minmax {
        for dim in a.dims.iter().chain(a.rollups.iter()) {
            for rec in &dim.groups {
                for m in 0..usize::from(a.shape.nmeas) {
                    if rec.m[m].nn >= u64::from(top2_min)
                        && pair_wants_top2(
                            rec.ext[m].min_cnt,
                            rec.ext[m].min2_pack,
                            rec.ext[m].max_cnt,
                            rec.ext[m].max2_pack,
                        )
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub(crate) fn put_time_counts(out: &mut Vec<u8>, a: &SiftScopeCubeAcc) {
    if !a.has_time {
        return;
    }
    put_varint_vec(out, a.time_nn);
    if a.time_min != a.time_max {
        let tm = (if a.time_min_cnt >= 2 { 1u8 } else { 0 })
            | (if a.time_max_cnt >= 2 { 2u8 } else { 0 });
        out.push(tm);
        if (tm & 1) != 0 {
            put_varint_vec(out, a.time_min_cnt - 2);
        }
        if (tm & 2) != 0 {
            put_varint_vec(out, a.time_max_cnt - 2);
        }
    }
}

fn get_cnt_p2(c: &mut WireCur<'_>) -> u64 {
    let v = c.get_var();
    if c.is_bad() || v > u64::MAX - 2 {
        c.mark_bad();
        0
    } else {
        v + 2
    }
}

pub(crate) fn get_time_counts(c: &mut WireCur<'_>, a: &mut SiftScopeCubeAcc) {
    if !a.has_time {
        return;
    }
    a.time_nn = c.get_var();
    if c.is_bad() || a.time_nn == 0 || a.time_nn > a.row_count {
        c.mark_bad();
        return;
    }
    if a.time_min == a.time_max {
        a.time_min_cnt = a.time_nn;
        a.time_max_cnt = a.time_nn;
        return;
    }
    let tm = c.get_u8();
    if c.is_bad() || (tm & !3u8) != 0 {
        c.mark_bad();
        return;
    }
    a.time_min_cnt = if (tm & 1) != 0 { get_cnt_p2(c) } else { 1 };
    a.time_max_cnt = if (tm & 2) != 0 { get_cnt_p2(c) } else { 1 };
    if !c.is_bad() && (a.time_min_cnt > a.time_nn || a.time_max_cnt > a.time_nn - a.time_min_cnt) {
        c.mark_bad();
    }
}

pub(crate) fn put_leaf_ext_counts(out: &mut Vec<u8>, a: &SiftScopeCubeAcc) {
    let nmeas = u32::from(a.shape.nmeas);
    let mut min_mask = SiftMeasMask::ZERO;
    let mut max_mask = SiftMeasMask::ZERO;
    for (m, l) in a.leaf.iter().enumerate() {
        if a.row_count <= l.nnull
            || (l.zflags & SIFT_SLA_SKIP) != 0
            || a.shape.meas_cmp(m as u32, l.min, l.max).is_eq()
        {
            continue;
        }
        if l.min_cnt >= 2 {
            min_mask.set(m as u32);
        }
        if l.max_cnt >= 2 {
            max_mask.set(m as u32);
        }
    }
    min_mask.encode_wire(nmeas, out);
    max_mask.encode_wire(nmeas, out);
    for m in min_mask {
        put_varint_vec(out, u64::from(a.leaf[m as usize].min_cnt - 2));
    }
    for m in max_mask {
        put_varint_vec(out, u64::from(a.leaf[m as usize].max_cnt - 2));
    }
}

pub(crate) fn get_leaf_ext_counts(c: &mut WireCur<'_>, a: &mut SiftScopeCubeAcc) {
    let nmeas = u32::from(a.shape.nmeas);
    let min_mask = c.get_mm(nmeas);
    let max_mask = c.get_mm(nmeas);
    if c.is_bad() {
        return;
    }
    let mut nonconst = SiftMeasMask::ZERO;
    for (m, l) in a.leaf.iter_mut().enumerate() {
        let nn = a.row_count.saturating_sub(l.nnull);
        if nn == 0 || (l.zflags & SIFT_SLA_SKIP) != 0 {
            continue;
        }
        if a.shape.meas_cmp(m as u32, l.min, l.max).is_eq() {
            let v = if nn <= u64::from(u32::MAX) {
                nn as u32
            } else {
                0
            };
            l.min_cnt = v;
            l.max_cnt = v;
        } else {
            nonconst.set(m as u32);
            l.min_cnt = 1;
            l.max_cnt = 1;
        }
    }
    if (min_mask | max_mask).andnot(nonconst).any() {
        c.mark_bad();
        return;
    }
    for side in 0..2 {
        let mask = if side == 0 { min_mask } else { max_mask };
        for m in mask {
            let v = get_cnt_p2(c);
            if c.is_bad() || v > u64::from(u32::MAX) {
                c.mark_bad();
                return;
            }
            if side == 0 {
                a.leaf[m as usize].min_cnt = v as u32;
            } else {
                a.leaf[m as usize].max_cnt = v as u32;
            }
        }
    }
    for m in nonconst {
        let l = &a.leaf[m as usize];
        let nn = a.row_count - l.nnull;
        if u64::from(l.min_cnt) > nn || u64::from(l.max_cnt) > nn - u64::from(l.min_cnt) {
            c.mark_bad();
            return;
        }
    }
}

pub(crate) fn put_top2_pack(out: &mut Vec<u8>, pack: u32) {
    put_varint_vec(out, u64::from(ext_pack_delta(pack)));
    put_varint_vec(out, u64::from(ext_pack_cnt(pack) - 1));
}

pub(crate) fn get_top2_pack(c: &mut WireCur<'_>, max_cnt2: u64) -> u32 {
    let d = c.get_var();
    let v = c.get_var();
    if c.is_bad()
        || d == 0
        || d > u64::from(SIFT_EXT_TOP2_DELTA_MAX)
        || v >= u64::from(SIFT_EXT_TOP2_CNT_SAT)
        || (v + 1 < u64::from(SIFT_EXT_TOP2_CNT_SAT) && v + 1 > max_cnt2)
    {
        c.mark_bad();
        return 0;
    }
    ext_pack_make(d as u32, (v + 1) as u8)
}

pub(crate) fn put_leaf_ext_top2(out: &mut Vec<u8>, a: &SiftScopeCubeAcc, top2_min: u32) {
    let nmeas = u32::from(a.shape.nmeas);
    let mut min2 = SiftMeasMask::ZERO;
    let mut max2 = SiftMeasMask::ZERO;
    for (m, l) in a.leaf.iter().enumerate() {
        if a.row_count < l.nnull.saturating_add(u64::from(top2_min))
            || (l.zflags & SIFT_SLA_SKIP) != 0
            || a.shape.float_meas.test(m as u32)
            || a.shape.meas_cmp(m as u32, l.min, l.max).is_eq()
        {
            continue;
        }
        if ext_want_top2_bound(u64::from(l.min_cnt), u64::from(ext_pack_cnt(l.min2_pack))) {
            min2.set(m as u32);
        }
        if ext_want_top2_bound(u64::from(l.max_cnt), u64::from(ext_pack_cnt(l.max2_pack))) {
            max2.set(m as u32);
        }
    }
    min2.encode_wire(nmeas, out);
    max2.encode_wire(nmeas, out);
    for m in 0..usize::from(a.shape.nmeas) {
        if min2.test(m as u32) {
            put_top2_pack(out, a.leaf[m].min2_pack);
        }
        if max2.test(m as u32) {
            put_top2_pack(out, a.leaf[m].max2_pack);
        }
    }
}

pub(crate) fn get_leaf_ext_top2(c: &mut WireCur<'_>, a: &mut SiftScopeCubeAcc) {
    let nmeas = u32::from(a.shape.nmeas);
    let min2 = c.get_mm(nmeas);
    let max2 = c.get_mm(nmeas);
    if c.is_bad() {
        return;
    }
    for m in 0..usize::from(a.shape.nmeas) {
        if c.is_bad() {
            break;
        }
        let nn = a.row_count.saturating_sub(a.leaf[m].nnull);
        if min2.test(m as u32) {
            let max_c2 = nn.saturating_sub(u64::from(a.leaf[m].min_cnt));
            a.leaf[m].min2_pack = get_top2_pack(c, max_c2);
        }
        if max2.test(m as u32) {
            let max_c2 = nn.saturating_sub(u64::from(a.leaf[m].max_cnt));
            a.leaf[m].max2_pack = get_top2_pack(c, max_c2);
        }
    }
}
