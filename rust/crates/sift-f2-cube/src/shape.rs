//! Scope summary shapes, 128-measure accumulators, calendar bucketing,
//! exact extrema multiplicity / top-2 runner-up tracking, and `SiftScopeCubeAcc`
//! matching `src/col/f2/cube/{meta.h,cube.c,extrema.h,leaf_f8.h,dset.h}`.

use std::cmp::Ordering;

use sift_f2_wire::meas_mask::{SIFT_SCOPE_MEAS_CAP, SiftMeasMask};
use sift_host::SiftError;

pub const SIFT_SCOPE_META_MAGIC: u32 = 0x5343_4D36; // "SCM6"
pub const SIFT_SCOPE_META_VER: u16 = 2;
pub const SIFT_SCOPE_META_VER_V3: u16 = 3;

pub const SIFT_SMETA_CODED_MEM: u32 = 1 << 1;
pub const SIFT_SMETA_TWO_HOP: u32 = 1 << 2;
pub const SIFT_SMETA_CLUSTERED_11: u32 = 1 << 3;
pub const SIFT_SMETA_TOPK_WIDE: u32 = 1 << 4;
pub const SIFT_SMETA_MULTISET: u32 = 1 << 5;
pub const SIFT_SMETA_NULL_FILTERED: u32 = 1 << 6;
pub const SIFT_SMETA_CLUSTERED_PP: u32 = 1 << 7;
pub const SIFT_SMETA_MULTI_TOPK: u32 = 1 << 8;
pub const SIFT_SMETA_VAR_TOPK: u32 = 1 << 9;
pub const SIFT_SMETA_TOPK_DELTA: u32 = 1 << 10;
pub const SIFT_SMETA_MAP_MEAS: u32 = 1 << 11;
pub const SIFT_SMETA_OFF64: u32 = 1 << 12;
pub const SIFT_SMETA_DICT64: u32 = 1 << 13;
pub const SIFT_SMETA_DUAL_EXCL: u32 = 1 << 14;
pub const SIFT_SMETA_ENTITY_MONTH: u32 = 1 << 15;
pub const SIFT_SMETA_L0_OFF64: u32 = 1 << 17;
pub const SIFT_SMETA_L1_OFF64: u32 = 1 << 18;
pub const SIFT_SMETA_DSETS: u32 = 1 << 19;
pub const SIFT_SMETA_LIST_MEAS: u32 = 1 << 20;
pub const SIFT_SMETA_L1_MEAS_ONLY: u32 = 1 << 21;
pub const SIFT_SMETA_L2_ONLY: u32 = 1 << 22;
pub const SIFT_SMETA_PART_ALIGNED: u32 = 1 << 23;
pub const SIFT_SMETA_NATIVE_V3: u32 = 1 << 24;
pub const SIFT_SMETA_EM_DAY_MASKS: u32 = 1 << 25;
pub const SIFT_SMETA_LIST_CUBE: u32 = 1 << 26;

pub const SIFT_SCOPE_DIMS_CAP: usize = 8;
pub const SIFT_SCOPE_DIM_GROUPS: usize = 4096;
pub const SIFT_SCOPE_ROLLUPS_CAP: usize = 4;
pub const SIFT_SCOPE_RDIMS_CAP: usize = 6;
pub const SIFT_SCOPE_ROLLUP_TUPLES: usize = 4096;
pub const SIFT_SCOPE_DSETS_CAP: usize = 4;
pub const SIFT_SCOPE_DSET_CAP: usize = 65536;
pub const SIFT_SCOPE_L1_MIN: u32 = 16;
pub const SIFT_SCOPE_L1_CAP: u32 = 64;
pub const SIFT_SCOPE_TOPK_CAP: usize = 64;
pub const SIFT_SCOPE_TOPK_RINGS_CAP: usize = 4;
pub const SIFT_SCOPE_KEY_BLOCK: usize = 256;
pub const SIFT_GRANULE_ROW_BITS: u32 = 13;
pub const SIFT_GRANULE_ROW_MASK: u32 = (1 << SIFT_GRANULE_ROW_BITS) - 1;
pub const SIFT_TOPK_COMPACT_GRANS: u32 = 1 << 19;

pub const SIFT_SCOPE_UNASSIGNED_KEY: i64 = i64::MIN;
pub const SIFT_SCOPE_NO_MONTH: i32 = i32::MIN;
pub const SIFT_SCOPE_DIM_NULL: i64 = i64::MIN;

pub const SIFT_SLA_FLOAT: u16 = 1;
pub const SIFT_SLA_SUMSQ_OVF: u16 = 2;
pub const SIFT_SLA_SKIP: u16 = 4;
pub const SIFT_SLA_BINS: u16 = 8;

pub const SIFT_MEAS_ASIDE: u8 = 2;

pub const SIFT_SUB_BOUNDS: u32 = 1;
pub const SIFT_SUB_DSETS: u32 = 2;
pub const SIFT_SUB_FLOAT: u32 = 4;

pub const SIFT_L1_HAS_BLOOM: u32 = 1 << 0;
pub const SIFT_L1_HAS_IMPURE: u32 = 1 << 1;
pub const SIFT_L1_ALL_PURE: u32 = 1 << 2;
pub const SIFT_L1_HAS_MONTHS: u32 = 1 << 3;
pub const SIFT_L1_REL_OFF: u32 = 1 << 5;
pub const SIFT_L1_CELL_REL: u32 = 1 << 6;
pub const SIFT_L1_MONTHS_FROM_DAYS: u32 = 1 << 7;
pub const SIFT_L1_FULL_SHAPE: u32 = 1 << 8;

pub const SIFT_L2_SINGLE_L1: u32 = 1 << 0;
pub const SIFT_L2_HAS_TOPK: u32 = 1 << 1;
pub const SIFT_L2_HAS_MONTHMAP: u32 = 1 << 2;
pub const SIFT_L2_HAS_MONTHS: u32 = 1 << 3;
pub const SIFT_L2_TOPK_PARTIAL: u32 = 1 << 5;
pub const SIFT_L2_NULL_TIME_KNOWN: u32 = 1 << 6;
pub const SIFT_L2_HAS_NULL_TIME: u32 = 1 << 7;
pub const SIFT_L2_REL_OFF: u32 = 1 << 8;
pub const SIFT_L2_CELL_REL: u32 = 1 << 9;
pub const SIFT_L2_PART_LOCAL: u32 = 1 << 10;

pub const SIFT_EXT_TOP2_DELTA_MAX: u32 = 0x00FF_FFFF;
pub const SIFT_EXT_TOP2_CNT_SAT: u8 = u8::MAX;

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

#[inline]
pub const fn scope_monthmap_tz_safe(zoned: bool, tz_is_utc: bool) -> bool {
    !zoned || tz_is_utc
}

#[inline]
pub const fn scope_months_inside(lo: i64, hi: i64) -> Option<(i32, i32)> {
    let mut f = scope_month_of(lo);
    if scope_month_first(f) < lo {
        f += 1;
    }
    let last = scope_month_of(hi) - 1;
    if f <= last { Some((f, last)) } else { None }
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

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeRollupDef {
    pub nd: u8,
    pub dim: [u8; SIFT_SCOPE_RDIMS_CAP],
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeShape {
    pub nmeas: u16,
    pub ndims: u16,
    pub float_meas: SiftMeasMask,
    pub bin_meas: SiftMeasMask,
    pub nrollups: u8,
    pub ndsets: u8,
    pub minmax: bool,
    pub dim_bins: bool,
    pub rollup: [SiftScopeRollupDef; SIFT_SCOPE_ROLLUPS_CAP],
}

impl SiftScopeShape {
    pub fn validate(&self) -> Result<(), SiftError> {
        if u32::from(self.nmeas) > SIFT_SCOPE_MEAS_CAP
            || usize::from(self.ndims) > SIFT_SCOPE_DIMS_CAP
            || usize::from(self.nrollups) > SIFT_SCOPE_ROLLUPS_CAP
            || usize::from(self.ndsets) > SIFT_SCOPE_DSETS_CAP
        {
            return Err(SiftError::InvalidParam {
                msg: "scope cube shape exceeds capacity limits".to_owned(),
            });
        }
        for r in 0..usize::from(self.nrollups) {
            let def = &self.rollup[r];
            if def.nd == 0 || usize::from(def.nd) > SIFT_SCOPE_RDIMS_CAP {
                return Err(SiftError::InvalidParam {
                    msg: format!("scope cube rollup {r} has invalid dim count {}", def.nd),
                });
            }
            for j in 0..usize::from(def.nd) {
                if u16::from(def.dim[j]) >= self.ndims {
                    return Err(SiftError::InvalidParam {
                        msg: format!(
                            "scope cube rollup {r} references dim {} >= {}",
                            def.dim[j], self.ndims
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    #[inline]
    pub const fn leaf_flags(&self, m: u32) -> u16 {
        (if self.float_meas.test(m) {
            SIFT_SLA_FLOAT
        } else {
            0
        }) | (if self.bin_meas.test(m) {
            SIFT_SLA_BINS
        } else {
            0
        })
    }

    #[inline]
    pub const fn nbins(&self) -> u32 {
        if self.dim_bins && self.bin_meas.any() {
            self.bin_meas.popcount()
        } else {
            0
        }
    }

    #[inline]
    pub const fn bin_ord(&self, m: u32) -> usize {
        self.bin_meas.popcount_below(m) as usize
    }

    #[inline]
    pub fn meas_cmp(&self, m: u32, x: i64, y: i64) -> Ordering {
        if self.float_meas.test(m) {
            f8_cmp(f64::from_bits(x as u64), f64::from_bits(y as u64))
        } else {
            x.cmp(&y)
        }
    }

    #[inline]
    pub fn bin_idx(&self, bin_cut: &[[f64; 2]], m: u32, v: i64) -> usize {
        bin_idx_cut(self.float_meas.test(m), bin_cut[m as usize], v)
    }

    pub fn shape_equal(&self, other: &Self) -> bool {
        if self.nmeas != other.nmeas
            || self.ndims != other.ndims
            || self.float_meas != other.float_meas
            || self.nrollups != other.nrollups
            || self.ndsets != other.ndsets
            || self.minmax != other.minmax
            || self.dim_bins != other.dim_bins
            || (self.dim_bins && self.bin_meas != other.bin_meas)
        {
            return false;
        }
        for r in 0..usize::from(self.nrollups) {
            let a = &self.rollup[r];
            let b = &other.rollup[r];
            if a.nd != b.nd || a.dim[..usize::from(a.nd)] != b.dim[..usize::from(b.nd)] {
                return false;
            }
        }
        true
    }

    /// Equal up to trailing measures added after the narrower shape was written.
    pub fn shape_compatible(&self, other: &Self) -> bool {
        let n = self.nmeas.min(other.nmeas);
        let mask = SiftMeasMask::low_bits(u32::from(n));
        let mut a = *self;
        let mut b = *other;
        a.nmeas = n;
        b.nmeas = n;
        a.float_meas &= mask;
        b.float_meas &= mask;
        a.bin_meas &= mask;
        b.bin_meas &= mask;
        a.shape_equal(&b)
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftScopeNeedMask {
    pub meas_mask: SiftMeasMask,
    pub dim_mask: u32,
    pub map_mask: SiftMeasMask,
    pub rollup_mask: u16,
    pub dset_mask: u8,
    pub distinct: bool,
    pub dim_bins: bool,
}

impl SiftScopeNeedMask {
    pub const ALL: Self = Self {
        meas_mask: SiftMeasMask::ALL,
        dim_mask: u32::MAX,
        map_mask: SiftMeasMask::ALL,
        rollup_mask: u16::MAX,
        dset_mask: u8::MAX,
        distinct: true,
        dim_bins: true,
    };

    #[inline]
    pub const fn want_dset_mask(self) -> u8 {
        if self.distinct { self.dset_mask } else { 0 }
    }

    #[inline]
    pub const fn want_group_mask(self, ndims: u16, nrollups: u8) -> u16 {
        let dmask = if ndims == 0 {
            0
        } else {
            (self.dim_mask as u16) & ((1u16 << ndims) - 1)
        };
        let rmask = if nrollups == 0 {
            0
        } else {
            (self.rollup_mask & ((1u16 << nrollups) - 1)) << ndims
        };
        dmask | rmask
    }
}

impl Default for SiftScopeNeedMask {
    fn default() -> Self {
        Self::ALL
    }
}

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
pub const fn ext_cnt_add(a: u64, b: u64) -> u64 {
    if a == 0 || b == 0 {
        return 0;
    }
    match a.checked_add(b) {
        Some(s) => s,
        None => 0,
    }
}

#[inline]
pub const fn ext_cnt32_add(a: u64, b: u64) -> u32 {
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
pub const fn ext_cnt8_from(a: u64) -> u8 {
    if a == 0 {
        0
    } else if a >= SIFT_EXT_TOP2_CNT_SAT as u64 {
        SIFT_EXT_TOP2_CNT_SAT
    } else {
        a as u8
    }
}

#[inline]
pub const fn ext_cnt8_add(a: u8, b: u64) -> u8 {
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
pub const fn ext_pack_from(dir: i32, primary: i64, runner: i64, cnt: u8) -> u32 {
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
pub fn meas_cmp_raw(is_float: bool, x: i64, y: i64) -> Ordering {
    if is_float {
        f8_cmp(f64::from_bits(x as u64), f64::from_bits(y as u64))
    } else {
        x.cmp(&y)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn ext_merge_side2_raw(
    is_float: bool,
    dir: i32,
    dst_single: bool,
    src_single: bool,
    d1: &mut i64,
    dc1: &mut u32,
    dp2: &mut u32,
    s1: i64,
    sc1: u32,
    sp2: u32,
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

#[allow(clippy::too_many_arguments)]
pub fn ext_merge2_raw(
    is_float: bool,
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
    ext_merge_side2_raw(
        is_float, -1, dst_single, src_single, dmin, dmin_c, dmin2_p, smin, smin_c, smin2_p,
    );
    ext_merge_side2_raw(
        is_float, 1, dst_single, src_single, dmax, dmax_c, dmax2_p, smax, smax_c, smax2_p,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn ext_merge2(
    shape: &SiftScopeShape,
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
    ext_merge2_raw(
        shape.float_meas.test(m),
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

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TimeAcc {
    pub has: bool,
    pub min: i64,
    pub max: i64,
    pub nn: u64,
    pub min_cnt: u64,
    pub max_cnt: u64,
}

impl TimeAcc {
    pub fn merge_from(&mut self, src: Self) {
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

#[allow(clippy::too_many_arguments)]
pub fn time_merge(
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

pub use crate::cube_acc::{
    ScopeRowInput, SiftScopeCubeAcc, SiftScopeDSet, SiftScopeDim, SiftScopeGroupBins,
    SiftScopeGroupExt, SiftScopeGroupM, SiftScopeGroupRec, SiftScopeLeafAgg,
};
