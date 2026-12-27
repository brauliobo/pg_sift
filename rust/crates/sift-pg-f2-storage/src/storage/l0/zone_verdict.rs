use crate::host::sift_f2_collation_undecided;
use core::ffi::{c_char, c_void};
use core::slice;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL,
    SIFT_COL_CMP_JSON_TYPE, SIFT_COL_CMP_KEY_EXISTS, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
    SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTNULL, SIFT_COL_CMP_SHAPE, SIFT_COLD_NET, SIFT_COLD_SHAPE,
    SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLT_OTHER,
    SIFT_COLT_VARLENA, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING,
};
use sift_f2_part::prune::{
    SIFT_ZONE_ALL_INT_EXACT, SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_KEY_ALL_ABSENT,
    SIFT_ZONE_KEY_ALL_PRESENT, SIFT_ZONE_KEY_EXACT, SIFT_ZONE_NONE, SIFT_ZONE_PROMO,
    SIFT_ZONE_PROMO_EXC, ZoneVerdict as RustZoneVerdict,
};
const SIFT_F8_EXACT_INT: f64 = 9_007_199_254_740_992.0;
/// C-ABI mirror of `ZoneVerdict` in `src/col/f2/f2.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ZoneVerdict {
    ZMaybe = 0,
    ZNone = 1,
    ZAll = 2,
}
impl From<RustZoneVerdict> for ZoneVerdict {
    #[inline]
    fn from(v: RustZoneVerdict) -> Self {
        match v {
            RustZoneVerdict::Partial => Self::ZMaybe,
            RustZoneVerdict::AllSkip => Self::ZNone,
            RustZoneVerdict::AllMatch => Self::ZAll,
        }
    }
}
pub use crate::f2::storage::abi::SiftZone;
impl SiftZone {
    #[inline]
    const fn min_i64(&self) -> i64 {
        self.min_bits as i64
    }
    #[inline]
    const fn max_i64(&self) -> i64 {
        self.max_bits as i64
    }
    #[inline]
    const fn min_f64(&self) -> f64 {
        f64::from_bits(self.min_bits)
    }
    #[inline]
    const fn max_f64(&self) -> f64 {
        f64::from_bits(self.max_bits)
    }
}
pub use crate::abi::SiftColDef;
pub use sift_pg_col::host::types::SiftColPred;
/// C-ABI mirror of the `v` union in `SiftColValue`.
pub use sift_pg_core::sys::root::col::abi::SiftColValUnion;
/// C-ABI mirror of `SiftColValue` in `src/col/api/leaf.h`.
pub use sift_pg_core::sys::root::col::abi::SiftColValue;
/// Partial C-ABI prefix of `SiftPredSet` in `src/col/f2/pred/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPredSetPrefix {
    pub cx: *mut c_void,
    pub remaining: *mut usize,
    pub sorted: bool,
    pub built: bool,
    pub has_nan: bool,
    pub needle_built: bool,
    pub mask: u32,
    pub ivals: *mut i64,
    pub nivals: u32,
}
#[inline]
unsafe fn sift_promo_literal(zone_flags: u32, s: *const c_char, len: u32, v: *mut i64) -> bool {
    unsafe { crate::host::sift_promo_literal(zone_flags, s, len, v) }
}
#[inline]
fn f8_exact_int(v: f64) -> bool {
    v > -SIFT_F8_EXACT_INT && v < SIFT_F8_EXACT_INT && v == (v as i64) as f64
}
#[inline]
fn leaf_type(d: &SiftColDef) -> u8 {
    if d.store == SIFT_COLS_STR {
        SIFT_COLTAG_STRING
    } else if d.col_type == SIFT_COLT_BOOL {
        SIFT_COLTAG_BOOLEAN
    } else {
        SIFT_COLTAG_NUMBER
    }
}
#[inline]
fn col_def_shape(d: &SiftColDef) -> i32 {
    if d.lane != 0 || d.col_type != SIFT_COLT_VARLENA || (d.flags & SIFT_COLD_SHAPE) == 0 {
        return 0;
    }
    if (d.flags & SIFT_COLD_NET) != 0 {
        2
    } else if d.lanes == 3 {
        1
    } else {
        0
    }
}
#[inline]
unsafe fn col_def_shape_lane(d: *const SiftColDef, want_shape: i32) -> bool {
    unsafe {
        let def = &*d;
        if def.lane == 0 || (def.flags & SIFT_COLD_SHAPE) == 0 {
            return false;
        }
        let head = &*d.sub(usize::from(def.lane));
        col_def_shape(head) == want_shape
    }
}
#[inline]
fn card_lane(d: &SiftColDef) -> bool {
    d.col_type == SIFT_COLT_VARLENA && d.lane == 1 && (d.flags & SIFT_COLD_SHAPE) == 0
}
#[inline]
fn pred_vals(p: &SiftColPred) -> &[SiftColValue] {
    if p.nvals <= 0 || p.vals.is_null() {
        &[]
    } else {
        unsafe { slice::from_raw_parts(p.vals, p.nvals as usize) }
    }
}
struct FloatSat {
    none: bool,
    all: bool,
    nan: bool,
}
#[inline]
fn float_sat(op: u32, c: f64, lo: f64, hi: f64) -> FloatSat {
    let cnan = c.is_nan();
    match op {
        SIFT_COL_CMP_EQ => FloatSat {
            none: cnan || c < lo || c > hi,
            all: !cnan && lo == c && hi == c,
            nan: cnan,
        },
        SIFT_COL_CMP_NE => FloatSat {
            none: !cnan && lo == c && hi == c,
            all: cnan || c < lo || c > hi,
            nan: !cnan,
        },
        SIFT_COL_CMP_LT => FloatSat {
            none: !cnan && lo >= c,
            all: cnan || hi < c,
            nan: false,
        },
        SIFT_COL_CMP_LE => FloatSat {
            none: !cnan && lo > c,
            all: cnan || hi <= c,
            nan: cnan,
        },
        SIFT_COL_CMP_GT => FloatSat {
            none: cnan || hi <= c,
            all: !cnan && lo > c,
            nan: !cnan,
        },
        _ => FloatSat {
            none: cnan || hi < c,
            all: !cnan && lo >= c,
            nan: true,
        },
    }
}
#[inline]
fn misses_ints(z: &SiftZone, c: f64) -> bool {
    (z.flags & SIFT_ZONE_ALL_INT_EXACT) != 0 && !f8_exact_int(c)
}
fn promo_verdict(z: &SiftZone, p: &SiftColPred) -> ZoneVerdict {
    unsafe {
        if (z.flags & SIFT_ZONE_PROMO_EXC) != 0 {
            return ZoneVerdict::ZMaybe;
        }
        let zmin = z.min_i64();
        let zmax = z.max_i64();
        for val in pred_vals(p) {
            if val.isnull {
                continue;
            }
            let mut v = 0i64;
            let s = val.v.s;
            let ok = sift_promo_literal(z.flags, s, val.len, &mut v);
            if ok && (z.flags & SIFT_ZONE_NONE) == 0 && v >= zmin && v <= zmax {
                return ZoneVerdict::ZMaybe;
            }
        }
        ZoneVerdict::ZNone
    }
}
fn float_verdict(d: &SiftColDef, p: &SiftColPred, z: &SiftZone, nrows: u32) -> ZoneVerdict {
    let has_nan = (z.flags & SIFT_ZONE_HAS_NAN) != 0;
    let has_range = (z.flags & SIFT_ZONE_NONE) == 0;
    let scalar = d.parent < 0;
    if (z.flags & SIFT_ZONE_FLOAT) == 0 {
        return if scalar && nrows > 0 && z.nnull >= nrows {
            ZoneVerdict::ZNone
        } else {
            ZoneVerdict::ZMaybe
        };
    }
    let fmin = if has_range { z.min_f64() } else { 0.0 };
    let fmax = if has_range { z.max_f64() } else { 0.0 };
    let vals = pred_vals(p);
    let mut none = true;
    let mut all = false;
    if p.op == SIFT_COL_CMP_IN {
        for val in vals {
            let c = unsafe { val.v.f };
            if val.isnull || misses_ints(z, c) {
                continue;
            }
            let s = float_sat(SIFT_COL_CMP_EQ, c, fmin, fmax);
            none &= (!has_range || s.none) && (!has_nan || !s.nan);
            all |= (!has_range || s.all) && (!has_nan || s.nan) && (has_range || has_nan);
        }
    } else if !vals.is_empty() && !vals[0].isnull {
        let c = unsafe { vals[0].v.f };
        if (p.op == SIFT_COL_CMP_EQ || p.op == SIFT_COL_CMP_NE) && misses_ints(z, c) {
            none = p.op == SIFT_COL_CMP_EQ;
            all = !none;
        } else if (SIFT_COL_CMP_EQ..=SIFT_COL_CMP_GE).contains(&p.op) {
            let s = float_sat(p.op, c, fmin, fmax);
            none = (!has_range || s.none) && (!has_nan || !s.nan);
            all = (!has_range || s.all) && (!has_nan || s.nan);
        } else {
            return ZoneVerdict::ZMaybe;
        }
    } else {
        return ZoneVerdict::ZMaybe;
    }
    if none {
        ZoneVerdict::ZNone
    } else if all && scalar && z.nnull == 0 {
        ZoneVerdict::ZAll
    } else {
        ZoneVerdict::ZMaybe
    }
}
#[inline]
pub fn set_meets_i64(sorted: &[i64], lo: i64, hi: i64) -> bool {
    let idx = sorted.partition_point(|&v| v < lo);
    idx < sorted.len() && sorted[idx] <= hi
}
#[inline]
fn set_covers_i64(sorted: &[i64], lo: i64, hi: i64) -> bool {
    let span = (hi as u64).wrapping_sub(lo as u64);
    if span >= sorted.len() as u64 {
        return false;
    }
    let idx = sorted.partition_point(|&v| v < lo);
    let need = (span as usize) + 1;
    idx + need <= sorted.len() && sorted[idx] == lo && sorted[idx + need - 1] == hi
}
fn int_in_verdict(
    p: &SiftColPred,
    zmin: i64,
    zmax: i64,
    every: bool,
    ps: *const SiftPredSetPrefix,
) -> ZoneVerdict {
    unsafe {
        if !ps.is_null() {
            let mut n = 0u32;
            let ivals = crate::host::sift_f2_pred_i64_set(
                ps.cast_mut().cast(),
                p as *const SiftColPred,
                &mut n,
            );
            if !ivals.is_null() {
                let sorted = slice::from_raw_parts(ivals, n as usize);
                let any = set_meets_i64(sorted, zmin, zmax);
                let in_all = every && set_covers_i64(sorted, zmin, zmax);
                return if !any {
                    ZoneVerdict::ZNone
                } else if in_all {
                    ZoneVerdict::ZAll
                } else {
                    ZoneVerdict::ZMaybe
                };
            }
        }
        let vals = pred_vals(p);
        let mut any = false;
        let check_cover = every && !ps.is_null() && zmin < zmax;
        let span = (zmax as u64).wrapping_sub(zmin as u64);
        let can_cover = check_cover && span < vals.len() as u64;
        if can_cover {
            let mut in_range: Vec<i64> = Vec::new();
            for val in vals {
                if val.isnull {
                    continue;
                }
                let v = val.v.i;
                if v >= zmin && v <= zmax {
                    any = true;
                    in_range.push(v);
                }
            }
            if !any {
                return ZoneVerdict::ZNone;
            }
            in_range.sort_unstable();
            in_range.dedup();
            return if in_range.len() as u64 == span + 1 {
                ZoneVerdict::ZAll
            } else {
                ZoneVerdict::ZMaybe
            };
        }
        for val in vals {
            if val.isnull {
                continue;
            }
            let v = val.v.i;
            if v >= zmin && v <= zmax {
                any = true;
                break;
            }
        }
        if !any {
            ZoneVerdict::ZNone
        } else if every && zmin == zmax {
            ZoneVerdict::ZAll
        } else {
            ZoneVerdict::ZMaybe
        }
    }
}
fn int_verdict(
    d: &SiftColDef,
    p: &SiftColPred,
    z: &SiftZone,
    ps: *const SiftPredSetPrefix,
) -> ZoneVerdict {
    if (z.flags & SIFT_ZONE_NONE) != 0 {
        return if p.op != SIFT_COL_CMP_ISNULL {
            ZoneVerdict::ZNone
        } else {
            ZoneVerdict::ZMaybe
        };
    }
    let every = d.parent < 0 && z.nnull == 0;
    let zmin = z.min_i64();
    let zmax = z.max_i64();
    let vals = pred_vals(p);
    let c = if !vals.is_empty() {
        unsafe { vals[0].v.i }
    } else {
        0
    };
    let rv = match p.op {
        SIFT_COL_CMP_EQ => {
            if c < zmin || c > zmax {
                RustZoneVerdict::AllSkip
            } else if every && zmin == zmax {
                RustZoneVerdict::AllMatch
            } else {
                RustZoneVerdict::Partial
            }
        }
        SIFT_COL_CMP_NE => {
            if zmin == zmax && zmin == c {
                RustZoneVerdict::AllSkip
            } else if every && (c < zmin || c > zmax) {
                RustZoneVerdict::AllMatch
            } else {
                RustZoneVerdict::Partial
            }
        }
        SIFT_COL_CMP_LT => {
            if zmin >= c {
                RustZoneVerdict::AllSkip
            } else if every && zmax < c {
                RustZoneVerdict::AllMatch
            } else {
                RustZoneVerdict::Partial
            }
        }
        SIFT_COL_CMP_LE => {
            if zmin > c {
                RustZoneVerdict::AllSkip
            } else if every && zmax <= c {
                RustZoneVerdict::AllMatch
            } else {
                RustZoneVerdict::Partial
            }
        }
        SIFT_COL_CMP_GT => {
            if zmax <= c {
                RustZoneVerdict::AllSkip
            } else if every && zmin > c {
                RustZoneVerdict::AllMatch
            } else {
                RustZoneVerdict::Partial
            }
        }
        SIFT_COL_CMP_GE => {
            if zmax < c {
                RustZoneVerdict::AllSkip
            } else if every && zmin >= c {
                RustZoneVerdict::AllMatch
            } else {
                RustZoneVerdict::Partial
            }
        }
        SIFT_COL_CMP_IN => return int_in_verdict(p, zmin, zmax, every, ps),
        _ => RustZoneVerdict::Partial,
    };
    ZoneVerdict::from(rv)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_zone_verdict(
    d: *const SiftColDef,
    p: *const SiftColPred,
    z: *const SiftZone,
    nrows: u32,
    exceptions: bool,
    ps: *mut SiftPredSetPrefix,
) -> ZoneVerdict {
    unsafe {
        if d.is_null() || p.is_null() || z.is_null() {
            return ZoneVerdict::ZMaybe;
        }
        let (def, pred, zone) = (&*d, &*p, &*z);
        if pred.op == SIFT_COL_CMP_KEY_EXISTS {
            if exceptions || (zone.flags & SIFT_ZONE_KEY_EXACT) == 0 {
                return ZoneVerdict::ZMaybe;
            }
            return if (zone.flags & SIFT_ZONE_KEY_ALL_ABSENT) != 0 {
                ZoneVerdict::ZNone
            } else if (zone.flags & SIFT_ZONE_KEY_ALL_PRESENT) != 0 {
                ZoneVerdict::ZAll
            } else {
                ZoneVerdict::ZMaybe
            };
        }
        if pred.op == SIFT_COL_CMP_JSON_TYPE {
            if exceptions {
                return ZoneVerdict::ZMaybe;
            }
            let vals = pred_vals(pred);
            let mask = if !vals.is_empty() { vals[0].v.i } else { 0 };
            let own = ((mask >> leaf_type(def)) & 1) != 0;
            return if zone.nnull == nrows || !own {
                ZoneVerdict::ZNone
            } else if zone.nnull == 0 {
                ZoneVerdict::ZAll
            } else {
                ZoneVerdict::ZMaybe
            };
        }
        let is_wide = def.lanes > 1;
        if (pred.op == SIFT_COL_CMP_ISNULL || pred.op == SIFT_COL_CMP_NOTNULL)
            && def.parent < 0
            && def.lane == 0
            && !is_wide
            && !exceptions
        {
            let nulls = pred.op == SIFT_COL_CMP_ISNULL;
            if zone.nnull == nrows {
                return if nulls {
                    ZoneVerdict::ZAll
                } else {
                    ZoneVerdict::ZNone
                };
            }
            return if zone.nnull == 0 {
                if nulls {
                    ZoneVerdict::ZNone
                } else {
                    ZoneVerdict::ZAll
                }
            } else {
                ZoneVerdict::ZMaybe
            };
        }
        if (zone.flags & SIFT_ZONE_PROMO) != 0
            && !exceptions
            && def.store == SIFT_COLS_STR
            && def.parent < 0
            && def.lane == 0
            && (pred.op == SIFT_COL_CMP_EQ || pred.op == SIFT_COL_CMP_IN)
        {
            let undecided = if pred.collid == 0 {
                false
            } else {
                sift_f2_collation_undecided(p)
            };
            if !undecided {
                return promo_verdict(zone, pred);
            }
        }
        if def.store == SIFT_COLS_F4 || def.store == SIFT_COLS_F8 {
            return if exceptions || pred.op == SIFT_COL_CMP_SHAPE {
                ZoneVerdict::ZMaybe
            } else {
                float_verdict(def, pred, zone, nrows)
            };
        }
        let allowed_lane =
            def.lane == 0 || card_lane(def) || col_def_shape_lane(d, 2) || col_def_shape_lane(d, 1);
        if def.col_type == SIFT_COLT_OTHER
            || def.store != SIFT_COLS_INT
            || is_wide
            || !allowed_lane
            || exceptions
            || pred.op == SIFT_COL_CMP_SHAPE
        {
            return ZoneVerdict::ZMaybe;
        }
        int_verdict(def, pred, zone, ps)
    }
}
