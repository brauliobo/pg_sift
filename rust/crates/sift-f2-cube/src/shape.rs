//! Scope summary shapes, 128-measure accumulators, calendar bucketing,
//! exact extrema multiplicity / top-2 runner-up tracking, and `SiftScopeCubeAcc`
//! matching `src/col/f2/cube/{meta.h,cube.c,extrema.h,leaf_f8.h,dset.h}`.

use std::cmp::Ordering;

pub const SIFT_SCOPE_DIMS_CAP: usize = 8;
pub const SIFT_SCOPE_ROLLUPS_CAP: usize = 4;
pub const SIFT_SCOPE_RDIMS_CAP: usize = 6;

pub const SIFT_SCOPE_NO_MONTH: i32 = i32::MIN;

pub const SIFT_SLA_FLOAT: u16 = 1;
pub const SIFT_SLA_SUMSQ_OVF: u16 = 2;
pub const SIFT_SLA_SKIP: u16 = 4;
pub const SIFT_SLA_BINS: u16 = 8;

pub(crate) const SIFT_EXT_TOP2_DELTA_MAX: u32 = 0x00FF_FFFF;
pub(crate) const SIFT_EXT_TOP2_CNT_SAT: u8 = u8::MAX;

use sift_abi::calendar::DAYS_1970_TO_2000;
pub use sift_abi::pg::USECS_PER_DAY;

// ---------------------------------------------------------------------------
// Calendar / timestamp bucketing (exact parity with cube.c & dayblock.c)
// ---------------------------------------------------------------------------

use sift_abi::calendar::{
    civil_from_days as abi_civil_from_days, days_from_civil as abi_days_from_civil, floor_div,
};

#[inline]
const fn civil_from_days(z_in: i64) -> (i64, i32) {
    let (y, m, _) = abi_civil_from_days(z_in);
    (y, m as i32)
}

#[inline]
const fn days_from_civil(y: i64, m: i32) -> i64 {
    abi_days_from_civil(y, m as u32, 1)
}

#[inline]
pub const fn scope_month_of(ts: i64) -> i32 {
    let (y, m) = civil_from_days(floor_div(ts, USECS_PER_DAY) + DAYS_1970_TO_2000);
    ((y - 2000) * 12 + (m as i64 - 1)) as i32
}

#[inline]
pub const fn scope_month_first(month_id: i32) -> i64 {
    let m64 = month_id as i64;
    if month_id <= scope_month_of(i64::MIN) || month_id > scope_month_of(i64::MAX) {
        return if month_id < 0 { i64::MIN } else { i64::MAX };
    }
    let q = floor_div(m64, 12);
    let y = 2000 + q;
    let m = (m64 - q * 12) as i32 + 1;
    (days_from_civil(y, m) - DAYS_1970_TO_2000) * USECS_PER_DAY
}

#[inline]
pub const fn scope_month_start(month_id: i32) -> i64 {
    if month_id >= scope_month_of(i64::MAX) {
        i64::MAX
    } else {
        scope_month_first(month_id)
    }
}

#[inline]
pub const fn scope_month_end(month_id: i32) -> i64 {
    if month_id >= scope_month_of(i64::MAX) {
        i64::MAX
    } else {
        scope_month_first(month_id + 1)
    }
}

#[inline]
pub const fn scope_day_of(ts: i64) -> i32 {
    floor_div(ts, USECS_PER_DAY) as i32
}

#[inline]
pub const fn scope_day_start(day_id: i32) -> i64 {
    if day_id <= scope_day_of(i64::MIN) {
        i64::MIN
    } else if day_id >= scope_day_of(i64::MAX) {
        i64::MAX
    } else {
        (day_id as i64) * USECS_PER_DAY
    }
}

#[inline]
pub const fn scope_day_end(day_id: i32) -> i64 {
    if day_id < scope_day_of(i64::MIN) {
        i64::MIN
    } else if day_id >= scope_day_of(i64::MAX) {
        i64::MAX
    } else {
        (day_id as i64 + 1) * USECS_PER_DAY
    }
}

#[inline]
pub const fn day_time_ok(ts: i64) -> bool {
    ts >= i64::MIN + 40 * USECS_PER_DAY && ts <= i64::MAX - 40 * USECS_PER_DAY
}

#[inline]
pub const fn scope_year_of(month_id: i32) -> i32 {
    2000 + floor_div(month_id as i64, 12) as i32
}

#[inline]
pub const fn scope_year_start(year: i32) -> i64 {
    scope_month_start((year - 2000) * 12)
}

#[inline]
pub const fn scope_year_end(year: i32) -> i64 {
    scope_month_end((year - 2000) * 12 + 11)
}

// ---------------------------------------------------------------------------
// Float8 comparison & NaN-safe addition (matching core/cmp.h & leaf_f8.h)
// ---------------------------------------------------------------------------

/// PostgreSQL/Sift total float8 order (`sift_f8_cmp`): NaN > +Inf > finite > -Inf,
/// treating -0.0 == +0.0.
#[inline]
pub fn f8_cmp(a: f64, b: f64) -> Ordering {
    sift_simd::agg::f8_cmp(a, b).cmp(&0)
}

#[inline]
fn f8_signaling(x: f64) -> bool {
    let bits = x.to_bits();
    let exp = (bits >> 52) & 0x7FF;
    let frac = bits & ((1u64 << 52) - 1);
    exp == 0x7FF && frac != 0 && (bits & (1u64 << 51)) == 0
}

/// `*sum += x`, returning `false` when the sum produces an order-dependent NaN
/// (`sift_scube_f8_add` in `leaf_f8.h`).
#[inline]
pub fn f8_add(sum: &mut f64, x: f64) -> bool {
    let prev = *sum;
    *sum = prev + x;
    if !sum.is_nan() {
        return true;
    }
    !f8_signaling(prev)
        && !f8_signaling(x)
        && !(prev.is_nan() && x.is_infinite())
        && !(prev.is_infinite() && x.is_nan())
        && (!prev.is_nan() || sum.to_bits() == prev.to_bits())
        && (!x.is_nan() || sum.to_bits() == x.to_bits())
}

// ---------------------------------------------------------------------------
// Shape & need mask
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Extrema multiplicity & Top-2 runner-up tracking (`extrema.h`)
// ---------------------------------------------------------------------------

#[inline]
pub const fn ext_pack_cnt(p: u32) -> u8 {
    (p >> 24) as u8
}

#[inline]
pub const fn ext_pack_delta(p: u32) -> u32 {
    p & SIFT_EXT_TOP2_DELTA_MAX
}

#[inline]
pub const fn ext_pack_make(delta: u32, cnt: u8) -> u32 {
    if cnt == 0 || delta == 0 || delta > SIFT_EXT_TOP2_DELTA_MAX {
        0
    } else {
        ((cnt as u32) << 24) | delta
    }
}

#[inline]
pub(crate) const fn ext_cnt_add(a: u64, b: u64) -> u64 {
    if a == 0 || b == 0 {
        return 0;
    }
    match a.checked_add(b) {
        Some(s) => s,
        None => 0,
    }
}

#[inline]
pub(crate) const fn ext_cnt32_add(a: u64, b: u64) -> u32 {
    let s = ext_cnt_add(a, b);
    if s <= u32::MAX as u64 { s as u32 } else { 0 }
}

#[inline]
fn ord_bin(ord_lo: Ordering, ord_hi: Ordering) -> usize {
    match (ord_lo, ord_hi) {
        (_, Ordering::Greater) => 4,
        (_, Ordering::Equal) => 3,
        (Ordering::Greater, _) => 2,
        (Ordering::Equal, _) => 1,
        (Ordering::Less, _) => 0,
    }
}

#[inline]
pub fn bin_idx_cut(is_float: bool, cut: [f64; 2], v: i64) -> usize {
    if is_float {
        let d = f64::from_bits(v as u64);
        if d.is_nan() {
            return 4;
        }
        ord_bin(
            d.partial_cmp(&cut[0]).unwrap_or(Ordering::Greater),
            d.partial_cmp(&cut[1]).unwrap_or(Ordering::Greater),
        )
    } else {
        ord_bin(v.cmp(&(cut[0] as i64)), v.cmp(&(cut[1] as i64)))
    }
}

#[inline]
pub(crate) const fn ext_cnt8_from(a: u64) -> u8 {
    if a == 0 {
        0
    } else if a >= SIFT_EXT_TOP2_CNT_SAT as u64 {
        SIFT_EXT_TOP2_CNT_SAT
    } else {
        a as u8
    }
}

#[inline]
pub(crate) const fn ext_cnt8_add(a: u8, b: u64) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    if a == SIFT_EXT_TOP2_CNT_SAT
        || b >= SIFT_EXT_TOP2_CNT_SAT as u64
        || (a as u64) + b >= SIFT_EXT_TOP2_CNT_SAT as u64
    {
        SIFT_EXT_TOP2_CNT_SAT
    } else {
        (a as u64 + b) as u8
    }
}

#[inline]
pub(crate) const fn ext_pack_from(dir: i32, primary: i64, runner: i64, cnt: u8) -> u32 {
    if cnt == 0 {
        return 0;
    }
    let d = if dir > 0 {
        (primary as u64).wrapping_sub(runner as u64)
    } else {
        (runner as u64).wrapping_sub(primary as u64)
    };
    if d == 0 || d > SIFT_EXT_TOP2_DELTA_MAX as u64 {
        0
    } else {
        ((cnt as u32) << 24) | (d as u32)
    }
}

#[inline]
fn cmp_i32(ord: Ordering) -> i32 {
    match ord {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

#[inline]
pub(crate) fn meas_cmp_raw(is_float: bool, x: i64, y: i64) -> Ordering {
    if is_float {
        f8_cmp(f64::from_bits(x as u64), f64::from_bits(y as u64))
    } else {
        x.cmp(&y)
    }
}

pub(crate) struct ExtMergeSide2RawArgs<'a0, 'a1, 'a2> {
    pub(crate) is_float: bool,
    pub(crate) dir: i32,
    pub(crate) dst_single: bool,
    pub(crate) src_single: bool,
    pub(crate) d1: &'a0 mut i64,
    pub(crate) dc1: &'a1 mut u32,
    pub(crate) dp2: &'a2 mut u32,
    pub(crate) s1: i64,
    pub(crate) sc1: u32,
    pub(crate) sp2: u32,
}
pub(crate) fn ext_merge_side2_raw(
    ExtMergeSide2RawArgs {
        is_float,
        dir,
        dst_single,
        src_single,
        d1,
        dc1,
        dp2,
        s1,
        sc1,
        sp2,
    }: ExtMergeSide2RawArgs<'_, '_, '_>,
) {
    let c = dir * cmp_i32(meas_cmp_raw(is_float, s1, *d1));
    if is_float {
        *dp2 = 0;
        if c > 0 {
            *d1 = s1;
            *dc1 = sc1;
        } else if c == 0 {
            *dc1 = ext_cnt32_add(u64::from(*dc1), u64::from(sc1));
        }
        return;
    }
    let dc2 = ext_pack_cnt(*dp2);
    let sc2 = ext_pack_cnt(sp2);
    let dst_has2 = dc2 > 0;
    let dst_known2 = dst_has2 || dst_single;
    let src_has2 = sc2 > 0;
    let src_known2 = src_has2 || src_single;
    let step = |base: i64, pack: u32| -> i64 {
        let delta = u64::from(ext_pack_delta(pack));
        if dir > 0 {
            (base as u64).wrapping_sub(delta) as i64
        } else {
            (base as u64).wrapping_add(delta) as i64
        }
    };
    let d2v = if dst_has2 { step(*d1, *dp2) } else { 0 };
    let s2v = if src_has2 { step(s1, sp2) } else { 0 };
    if c > 0 {
        let old_d1 = *d1;
        let old_dc1 = *dc1;
        *d1 = s1;
        *dc1 = sc1;
        if !src_known2 {
            *dp2 = 0;
        } else if !src_has2 {
            *dp2 = ext_pack_from(dir, s1, old_d1, ext_cnt8_from(u64::from(old_dc1)));
        } else {
            let c2 = dir * cmp_i32(s2v.cmp(&old_d1));
            if c2 > 0 {
                *dp2 = sp2;
            } else if c2 == 0 {
                *dp2 = ext_pack_from(dir, s1, s2v, ext_cnt8_add(sc2, u64::from(old_dc1)));
            } else {
                *dp2 = ext_pack_from(dir, s1, old_d1, ext_cnt8_from(u64::from(old_dc1)));
            }
        }
    } else if c == 0 {
        *dc1 = ext_cnt32_add(u64::from(*dc1), u64::from(sc1));
        if !dst_known2 || !src_known2 || (!dst_has2 && !src_has2) {
            *dp2 = 0;
        } else if !dst_has2 {
            *dp2 = sp2;
        } else if src_has2 {
            let c2 = dir * cmp_i32(s2v.cmp(&d2v));
            if c2 > 0 {
                *dp2 = sp2;
            } else if c2 == 0 {
                *dp2 = ext_pack_make(ext_pack_delta(*dp2), ext_cnt8_add(dc2, u64::from(sc2)));
            }
        }
    } else if !dst_known2 {
        *dp2 = 0;
    } else if !dst_has2 {
        *dp2 = ext_pack_from(dir, *d1, s1, ext_cnt8_from(u64::from(sc1)));
    } else {
        let c2 = dir * cmp_i32(s1.cmp(&d2v));
        if c2 > 0 {
            *dp2 = ext_pack_from(dir, *d1, s1, ext_cnt8_from(u64::from(sc1)));
        } else if c2 == 0 {
            *dp2 = ext_pack_make(ext_pack_delta(*dp2), ext_cnt8_add(dc2, u64::from(sc1)));
        }
    }
}

#[derive(Debug)]
pub struct ExtMerge2RawArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub is_float: bool,
    pub dst_has: bool,
    pub src_has: bool,
    pub dmin: &'a0 mut i64,
    pub dmax: &'a1 mut i64,
    pub dmin_c: &'a2 mut u32,
    pub dmax_c: &'a3 mut u32,
    pub dmin2_p: &'a4 mut u32,
    pub dmax2_p: &'a5 mut u32,
    pub smin: i64,
    pub smax: i64,
    pub smin_c: u32,
    pub smax_c: u32,
    pub smin2_p: u32,
    pub smax2_p: u32,
}
pub fn ext_merge2_raw(
    ExtMerge2RawArgs {
        is_float,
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
    }: ExtMerge2RawArgs<'_, '_, '_, '_, '_, '_>,
) {
    if !src_has {
        return;
    }
    if !dst_has {
        *dmin = smin;
        *dmax = smax;
        *dmin_c = smin_c;
        *dmax_c = smax_c;
        *dmin2_p = smin2_p;
        *dmax2_p = smax2_p;
        return;
    }
    let dst_single = meas_cmp_raw(is_float, *dmin, *dmax) == Ordering::Equal;
    let src_single = meas_cmp_raw(is_float, smin, smax) == Ordering::Equal;
    ext_merge_side2_raw(ExtMergeSide2RawArgs {
        is_float,
        dir: -1,
        dst_single,
        src_single,
        d1: dmin,
        dc1: dmin_c,
        dp2: dmin2_p,
        s1: smin,
        sc1: smin_c,
        sp2: smin2_p,
    });
    ext_merge_side2_raw(ExtMergeSide2RawArgs {
        is_float,
        dir: 1,
        dst_single,
        src_single,
        d1: dmax,
        dc1: dmax_c,
        dp2: dmax2_p,
        s1: smax,
        sc1: smax_c,
        sp2: smax2_p,
    });
}

#[derive(Debug)]
pub struct ExtAddOne2RawArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub is_float: bool,
    pub first: bool,
    pub v: i64,
    pub dmin: &'a0 mut i64,
    pub dmax: &'a1 mut i64,
    pub dmin_c: &'a2 mut u32,
    pub dmax_c: &'a3 mut u32,
    pub dmin2_p: &'a4 mut u32,
    pub dmax2_p: &'a5 mut u32,
}

#[inline]
fn ext_add_one_float(v: i64, dmin: &mut i64, dmax: &mut i64, dmin_c: &mut u32, dmax_c: &mut u32) {
    let vf = f64::from_bits(v as u64);
    let mn = f64::from_bits(*dmin as u64);
    let mx = f64::from_bits(*dmax as u64);
    if vf > mn && vf < mx {
        return;
    }
    match f8_cmp(vf, mn) {
        Ordering::Less => {
            *dmin = v;
            *dmin_c = 1;
        }
        Ordering::Equal => *dmin_c = ext_cnt32_add(u64::from(*dmin_c), 1),
        Ordering::Greater => {}
    }
    match f8_cmp(vf, mx) {
        Ordering::Greater => {
            *dmax = v;
            *dmax_c = 1;
        }
        Ordering::Equal => *dmax_c = ext_cnt32_add(u64::from(*dmax_c), 1),
        Ordering::Less => {}
    }
}

#[inline]
fn ext_add_one_int_side<const IS_MAX: bool>(
    v: i64,
    dst_single: bool,
    d1: &mut i64,
    dc1: &mut u32,
    dp2: &mut u32,
) {
    let (dir, old) = (if IS_MAX { 1 } else { -1 }, *d1);
    if if IS_MAX { v > old } else { v < old } {
        let old_dc1 = *dc1;
        *d1 = v;
        *dc1 = 1;
        *dp2 = ext_pack_from(dir, v, old, ext_cnt8_from(u64::from(old_dc1)));
    } else if v == old {
        *dc1 = ext_cnt32_add(u64::from(*dc1), 1);
        if ext_pack_cnt(*dp2) == 0 {
            *dp2 = 0;
        }
    } else {
        let dc2 = ext_pack_cnt(*dp2);
        if dc2 == 0 {
            *dp2 = if dst_single {
                ext_pack_from(dir, old, v, 1)
            } else {
                0
            };
        } else {
            let delta = u64::from(ext_pack_delta(*dp2));
            let d2v = if IS_MAX {
                (old as u64).wrapping_sub(delta) as i64
            } else {
                (old as u64).wrapping_add(delta) as i64
            };
            if if IS_MAX { v > d2v } else { v < d2v } {
                *dp2 = ext_pack_from(dir, old, v, 1);
            } else if v == d2v {
                *dp2 = ext_pack_make(ext_pack_delta(*dp2), ext_cnt8_add(dc2, 1));
            }
        }
    }
}

#[inline]
pub fn ext_add_one2_raw(
    ExtAddOne2RawArgs {
        is_float,
        first,
        v,
        dmin,
        dmax,
        dmin_c,
        dmax_c,
        dmin2_p,
        dmax2_p,
    }: ExtAddOne2RawArgs<'_, '_, '_, '_, '_, '_>,
) {
    if first {
        (*dmin, *dmax, *dmin_c, *dmax_c, *dmin2_p, *dmax2_p) = (v, v, 1, 1, 0, 0);
        return;
    }
    if is_float {
        (*dmin2_p, *dmax2_p) = (0, 0);
        ext_add_one_float(v, dmin, dmax, dmin_c, dmax_c);
        return;
    }
    let dst_single = *dmin == *dmax;
    ext_add_one_int_side::<false>(v, dst_single, dmin, dmin_c, dmin2_p);
    ext_add_one_int_side::<true>(v, dst_single, dmax, dmax_c, dmax2_p);
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TimeAcc {
    pub has: bool,
    pub min: i64,
    pub max: i64,
    pub nn: u64,
    pub min_cnt: u64,
    pub max_cnt: u64,
}

impl TimeAcc {
    pub(crate) fn merge_from(&mut self, src: Self) {
        if !src.has {
            return;
        }
        if !self.has {
            *self = src;
            return;
        }
        self.nn = ext_cnt_add(self.nn, src.nn);
        match src.min.cmp(&self.min) {
            Ordering::Less => {
                self.min = src.min;
                self.min_cnt = src.min_cnt;
            }
            Ordering::Equal => self.min_cnt = ext_cnt_add(self.min_cnt, src.min_cnt),
            Ordering::Greater => {}
        }
        match src.max.cmp(&self.max) {
            Ordering::Greater => {
                self.max = src.max;
                self.max_cnt = src.max_cnt;
            }
            Ordering::Equal => self.max_cnt = ext_cnt_add(self.max_cnt, src.max_cnt),
            Ordering::Less => {}
        }
    }
}

#[derive(Debug)]
pub struct TimeMergeArgs {
    pub shas: bool,
    pub smin: i64,
    pub smax: i64,
    pub snn: u64,
    pub smin_c: u64,
    pub smax_c: u64,
}
impl TimeMergeArgs {
    #[inline(always)]
    pub fn new(shas: bool, smin: i64, smax: i64, snn: u64, smin_c: u64, smax_c: u64) -> Self {
        Self {
            shas,
            smin,
            smax,
            snn,
            smin_c,
            smax_c,
        }
    }
}

pub fn time_merge(
    has_time: &mut bool,
    tmin: &mut i64,
    tmax: &mut i64,
    tnn: &mut u64,
    tmin_c: &mut u64,
    tmax_c: &mut u64,
    TimeMergeArgs {
        shas,
        smin,
        smax,
        snn,
        smin_c,
        smax_c,
    }: TimeMergeArgs,
) {
    let mut dst = TimeAcc {
        has: *has_time,
        min: *tmin,
        max: *tmax,
        nn: *tnn,
        min_cnt: *tmin_c,
        max_cnt: *tmax_c,
    };
    dst.merge_from(TimeAcc {
        has: shas,
        min: smin,
        max: smax,
        nn: snn,
        min_cnt: smin_c,
        max_cnt: smax_c,
    });
    *has_time = dst.has;
    *tmin = dst.min;
    *tmax = dst.max;
    *tnn = dst.nn;
    *tmin_c = dst.min_cnt;
    *tmax_c = dst.max_cnt;
}
