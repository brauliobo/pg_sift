//! Granule zone-map verdict (`ZoneVerdict`), `SiftZone` wire codec, and
//! `PullPrune` predicate-pushdown engine combining `MinMaxZone`/`SiftZone`,
//! `SEC_TIME_DAYMASK`, `SEC_KEY_MARKS` ver 1/2 (granule + 256-row subgranule
//! frame pruning), and `SKP2` skip indexes matching
//! `src/col/f2/{zone_verdict.c,prune.c,pull_prune.{h,c}}`.

use sift_f2_wire::daymask::Daymask;
use sift_f2_wire::key_marks::{KeyMarks, SiftKeySpec, SiftMarkRange, mark_ranges_overlap};
use sift_granule::{
    ColDef, ColOp, ColPred, ColStore, MinMaxZone, PredVal, SkipIndexReader, SkipQuery, SkipVerdict,
};
use sift_host::SiftError;
use sift_shred::f8_exact_int;

use crate::pin_win::PartView;
use crate::{PartHost, corrupt, le};

pub use sift_abi::format::{
    SIFT_ZONE_ALL_INT_EXACT, SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_KEY_ALL_ABSENT,
    SIFT_ZONE_KEY_ALL_PRESENT, SIFT_ZONE_KEY_EXACT, SIFT_ZONE_NONE, SIFT_ZONE_PROMO,
    SIFT_ZONE_PROMO_EXC,
};

/// 16-byte exception summary entry (`SEC_VARIANT_EXC`, `SiftVariantExcSummary`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftVariantExcSummary {
    pub granule: u32,
    pub col: u16,
    pub class_flags: u16,
    pub n_entries: u32,
    pub pad2: u32,
}

const _: () = assert!(core::mem::size_of::<SiftVariantExcSummary>() == 16);

impl SiftVariantExcSummary {
    pub const WIRE_SIZE: usize = 16;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftVariantExcSummary truncated"));
        }
        Ok(Self {
            granule: le::u32_at(b, 0),
            col: le::u16_at(b, 4),
            class_flags: le::u16_at(b, 6),
            n_entries: le::u32_at(b, 8),
            pad2: le::u32_at(b, 12),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.granule);
        le::put_u16_at(dst, 4, self.col);
        le::put_u16_at(dst, 6, self.class_flags);
        le::put_u32_at(dst, 8, self.n_entries);
        le::put_u32_at(dst, 12, self.pad2);
    }
}

/// 24-byte per-(column, granule) zone map entry (`SEC_ZONES`, `SiftZone`).
///
/// The raw 64-bit `min_raw`/`max_raw` fields hold either little-endian `i64`
/// (integer columns) or IEEE-754 `f64` bits (when `SIFT_ZONE_FLOAT` is set).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftZone {
    pub min_raw: i64,
    pub max_raw: i64,
    pub nnull: u32,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<SiftZone>() == 24);

impl SiftZone {
    pub const WIRE_SIZE: usize = 24;

    pub fn from_ints(vals: &[i64], isnull: Option<&[bool]>) -> Self {
        let mut nnull = 0u32;
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        for (i, &v) in vals.iter().enumerate() {
            if isnull.is_some_and(|n| i < n.len() && n[i]) {
                nnull += 1;
            } else {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
        if lo > hi {
            Self {
                min_raw: 0,
                max_raw: 0,
                nnull,
                flags: SIFT_ZONE_NONE,
            }
        } else {
            Self {
                min_raw: lo,
                max_raw: hi,
                nnull,
                flags: 0,
            }
        }
    }

    pub fn from_floats(vals: &[f64], isnull: Option<&[bool]>) -> Self {
        let mut nnull = 0u32;
        let mut has_nan = false;
        let mut has_fin = false;
        let mut all_int_exact = true;
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for (i, &v) in vals.iter().enumerate() {
            if isnull.is_some_and(|n| i < n.len() && n[i]) {
                nnull += 1;
                continue;
            }
            if v.is_nan() {
                has_nan = true;
                all_int_exact = false;
                continue;
            }
            if !has_fin || v < lo {
                lo = v;
            }
            if !has_fin || v > hi {
                hi = v;
            }
            has_fin = true;
            if !f8_exact_int(v) {
                all_int_exact = false;
            }
        }
        let mut flags = SIFT_ZONE_FLOAT;
        if has_nan {
            flags |= SIFT_ZONE_HAS_NAN;
        }
        if !has_fin {
            flags |= SIFT_ZONE_NONE;
            Self {
                min_raw: 0,
                max_raw: 0,
                nnull,
                flags,
            }
        } else {
            if all_int_exact {
                flags |= SIFT_ZONE_ALL_INT_EXACT;
            }
            Self {
                min_raw: lo.to_bits() as i64,
                max_raw: hi.to_bits() as i64,
                nnull,
                flags,
            }
        }
    }

    /// Converts a `sift-granule::MinMaxZone` (integer domain) into a [`SiftZone`].
    pub fn from_min_max_int(z: &MinMaxZone) -> Self {
        if z.all_null() || z.min_i64 > z.max_i64 {
            Self {
                min_raw: 0,
                max_raw: 0,
                nnull: z.nnull,
                flags: SIFT_ZONE_NONE,
            }
        } else {
            Self {
                min_raw: z.min_i64,
                max_raw: z.max_i64,
                nnull: z.nnull,
                flags: 0,
            }
        }
    }

    #[inline]
    pub const fn min_i64(&self) -> i64 {
        self.min_raw
    }

    #[inline]
    pub const fn max_i64(&self) -> i64 {
        self.max_raw
    }

    #[inline]
    pub const fn min_f64(&self) -> f64 {
        f64::from_bits(self.min_raw as u64)
    }

    #[inline]
    pub const fn max_f64(&self) -> f64 {
        f64::from_bits(self.max_raw as u64)
    }

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftZone truncated"));
        }
        Ok(Self {
            min_raw: le::i64_at(b, 0),
            max_raw: le::i64_at(b, 8),
            nnull: le::u32_at(b, 16),
            flags: le::u32_at(b, 20),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_i64_at(dst, 0, self.min_raw);
        le::put_i64_at(dst, 8, self.max_raw);
        le::put_u32_at(dst, 16, self.nnull);
        le::put_u32_at(dst, 20, self.flags);
    }
}

/// Encodes per-column zone slices (`[col][granule]`) into `SEC_ZONES` bytes.
pub fn encode_zones(cols: &[&[SiftZone]]) -> Vec<u8> {
    let total: usize = cols.iter().map(|c| c.len() * SiftZone::WIRE_SIZE).sum();
    let mut out = vec![0u8; total];
    let mut off = 0usize;
    for col in cols {
        for z in *col {
            z.encode(&mut out[off..off + SiftZone::WIRE_SIZE]);
            off += SiftZone::WIRE_SIZE;
        }
    }
    out
}

/// Decodes one column's `ngranules` `SiftZone` entries from bytes.
pub fn decode_zones(bytes: &[u8], ngranules: u32) -> Result<Vec<SiftZone>, SiftError> {
    let need = (ngranules as usize) * SiftZone::WIRE_SIZE;
    if bytes.len() < need {
        return Err(corrupt("SEC_ZONES slice truncated"));
    }
    let mut out = Vec::with_capacity(ngranules as usize);
    for g in 0..(ngranules as usize) {
        let off = g * SiftZone::WIRE_SIZE;
        out.push(SiftZone::decode(&bytes[off..off + SiftZone::WIRE_SIZE])?);
    }
    Ok(out)
}

/// Three-valued granule pruning verdict (`ZoneVerdict`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ZoneVerdict {
    /// Every row in the granule satisfies the predicate (skip chunk evaluation).
    AllMatch,
    /// Zero rows in the granule can satisfy the predicate (skip granule I/O).
    AllSkip,
    /// Some rows may satisfy the predicate (must evaluate granule).
    Partial,
}

#[derive(Copy, Clone)]
struct FloatSat {
    none: bool,
    all: bool,
    nan: bool,
}

/// PostgreSQL float total order: `-Inf < finite < +Inf < NaN`, `NaN == NaN`.
fn float_sat(op: ColOp, c: f64, lo: f64, hi: f64) -> FloatSat {
    let cnan = c.is_nan();
    match op {
        ColOp::Eq => FloatSat {
            none: cnan || c < lo || c > hi,
            all: !cnan && lo == c && hi == c,
            nan: cnan,
        },
        ColOp::Ne => FloatSat {
            none: !cnan && lo == c && hi == c,
            all: cnan || c < lo || c > hi,
            nan: !cnan,
        },
        ColOp::Lt => FloatSat {
            none: !cnan && lo >= c,
            all: cnan || hi < c,
            nan: false,
        },
        ColOp::Le => FloatSat {
            none: !cnan && lo > c,
            all: cnan || hi <= c,
            nan: cnan,
        },
        ColOp::Gt => FloatSat {
            none: cnan || hi <= c,
            all: !cnan && lo > c,
            nan: !cnan,
        },
        ColOp::Ge => FloatSat {
            none: cnan || hi < c,
            all: !cnan && lo >= c,
            nan: true,
        },
        _ => FloatSat {
            none: false,
            all: false,
            nan: false,
        },
    }
}

fn float_verdict(p: &ColPred, z: &SiftZone, nrows: u32) -> ZoneVerdict {
    let has_nan = (z.flags & SIFT_ZONE_HAS_NAN) != 0;
    let has_range = (z.flags & SIFT_ZONE_NONE) == 0;
    if (z.flags & SIFT_ZONE_FLOAT) == 0 {
        return if nrows > 0 && z.nnull >= nrows {
            ZoneVerdict::AllSkip
        } else {
            ZoneVerdict::Partial
        };
    }
    let lo = if has_range { z.min_f64() } else { 0.0 };
    let hi = if has_range { z.max_f64() } else { 0.0 };
    let misses_ints = |c: f64| (z.flags & SIFT_ZONE_ALL_INT_EXACT) != 0 && !f8_exact_int(c);

    let (none, all) = match p.op {
        ColOp::In => {
            let mut n = true;
            let mut a = false;
            for v in &p.vals {
                let Some(c) = pred_as_f64(v) else { continue };
                if misses_ints(c) {
                    continue;
                }
                let s = float_sat(ColOp::Eq, c, lo, hi);
                n &= (!has_range || s.none) && (!has_nan || !s.nan);
                a |= (!has_range || s.all) && (!has_nan || s.nan) && (has_range || has_nan);
            }
            (n, a)
        }
        ColOp::Eq | ColOp::Ne => {
            let Some(c) = p.vals.first().and_then(pred_as_f64) else {
                return ZoneVerdict::Partial;
            };
            if misses_ints(c) {
                let n = p.op == ColOp::Eq;
                (n, !n)
            } else {
                let s = float_sat(p.op, c, lo, hi);
                (
                    (!has_range || s.none) && (!has_nan || !s.nan),
                    (!has_range || s.all) && (!has_nan || s.nan),
                )
            }
        }
        ColOp::Lt | ColOp::Le | ColOp::Gt | ColOp::Ge => {
            let Some(c) = p.vals.first().and_then(pred_as_f64) else {
                return ZoneVerdict::Partial;
            };
            let s = float_sat(p.op, c, lo, hi);
            (
                (!has_range || s.none) && (!has_nan || !s.nan),
                (!has_range || s.all) && (!has_nan || s.nan),
            )
        }
        _ => return ZoneVerdict::Partial,
    };
    if none {
        ZoneVerdict::AllSkip
    } else if all && z.nnull == 0 {
        ZoneVerdict::AllMatch
    } else {
        ZoneVerdict::Partial
    }
}

fn pred_as_f64(v: &PredVal) -> Option<f64> {
    match *v {
        PredVal::Float(f) => Some(f),
        PredVal::Int(i) => Some(i as f64),
        PredVal::Str(_) => None,
    }
}

fn pred_as_i64(v: &PredVal) -> Option<i64> {
    match *v {
        PredVal::Int(i) => Some(i),
        PredVal::Float(_) | PredVal::Str(_) => None,
    }
}

fn int_verdict(p: &ColPred, z: &SiftZone) -> ZoneVerdict {
    if (z.flags & SIFT_ZONE_NONE) != 0 {
        return if p.op != ColOp::IsNull {
            ZoneVerdict::AllSkip
        } else {
            ZoneVerdict::Partial
        };
    }
    let every = z.nnull == 0;
    let zmin = z.min_i64();
    let zmax = z.max_i64();
    match p.op {
        ColOp::Eq => {
            let Some(c) = p.vals.first().and_then(pred_as_i64) else {
                return ZoneVerdict::AllSkip;
            };
            if c < zmin || c > zmax {
                ZoneVerdict::AllSkip
            } else if every && zmin == zmax {
                ZoneVerdict::AllMatch
            } else {
                ZoneVerdict::Partial
            }
        }
        ColOp::Ne => {
            let Some(c) = p.vals.first().and_then(pred_as_i64) else {
                return ZoneVerdict::Partial;
            };
            if zmin == zmax && zmin == c {
                ZoneVerdict::AllSkip
            } else if every && (c < zmin || c > zmax) {
                ZoneVerdict::AllMatch
            } else {
                ZoneVerdict::Partial
            }
        }
        ColOp::Lt => {
            let Some(c) = p.vals.first().and_then(pred_as_i64) else {
                return ZoneVerdict::Partial;
            };
            if zmin >= c {
                ZoneVerdict::AllSkip
            } else if every && zmax < c {
                ZoneVerdict::AllMatch
            } else {
                ZoneVerdict::Partial
            }
        }
        ColOp::Le => {
            let Some(c) = p.vals.first().and_then(pred_as_i64) else {
                return ZoneVerdict::Partial;
            };
            if zmin > c {
                ZoneVerdict::AllSkip
            } else if every && zmax <= c {
                ZoneVerdict::AllMatch
            } else {
                ZoneVerdict::Partial
            }
        }
        ColOp::Gt => {
            let Some(c) = p.vals.first().and_then(pred_as_i64) else {
                return ZoneVerdict::Partial;
            };
            if zmax <= c {
                ZoneVerdict::AllSkip
            } else if every && zmin > c {
                ZoneVerdict::AllMatch
            } else {
                ZoneVerdict::Partial
            }
        }
        ColOp::Ge => {
            let Some(c) = p.vals.first().and_then(pred_as_i64) else {
                return ZoneVerdict::Partial;
            };
            if zmax < c {
                ZoneVerdict::AllSkip
            } else if every && zmin >= c {
                ZoneVerdict::AllMatch
            } else {
                ZoneVerdict::Partial
            }
        }
        ColOp::In => {
            let mut vals: Vec<i64> = p.vals.iter().filter_map(pred_as_i64).collect();
            if vals.is_empty() {
                return ZoneVerdict::AllSkip;
            }
            vals.sort_unstable();
            vals.dedup();
            let lo = vals.partition_point(|&v| v < zmin);
            let any = vals.get(lo).is_some_and(|&v| v <= zmax);
            if !any {
                return ZoneVerdict::AllSkip;
            }
            let covers = every && {
                let span = i128::from(zmax) - i128::from(zmin) + 1;
                if span > vals.len() as i128 {
                    false
                } else {
                    let span_usize = span as usize;
                    lo + span_usize <= vals.len() && vals[lo + span_usize - 1] == zmax
                }
            };
            if covers {
                ZoneVerdict::AllMatch
            } else {
                ZoneVerdict::Partial
            }
        }
        _ => ZoneVerdict::Partial,
    }
}

/// Evaluates [`ZoneVerdict`] for predicate `p` on column `def` against granule
/// zone `z` (`sift_f2_zone_verdict`).
pub fn zone_verdict(
    def: &ColDef,
    p: &ColPred,
    z: &SiftZone,
    nrows: u32,
    has_exceptions: bool,
) -> ZoneVerdict {
    if has_exceptions {
        return ZoneVerdict::Partial;
    }
    match p.op {
        ColOp::IsNull => {
            if z.nnull >= nrows {
                ZoneVerdict::AllMatch
            } else if z.nnull == 0 {
                ZoneVerdict::AllSkip
            } else {
                ZoneVerdict::Partial
            }
        }
        ColOp::IsNotNull => {
            if z.nnull >= nrows {
                ZoneVerdict::AllSkip
            } else if z.nnull == 0 {
                ZoneVerdict::AllMatch
            } else {
                ZoneVerdict::Partial
            }
        }
        _ => match def.store {
            ColStore::F4 | ColStore::F8 => float_verdict(p, z, nrows),
            ColStore::Int => int_verdict(p, z),
            ColStore::Str => {
                if nrows > 0 && z.nnull >= nrows {
                    ZoneVerdict::AllSkip
                } else {
                    ZoneVerdict::Partial
                }
            }
        },
    }
}

/// Counters tracking granules skipped by each pruning stage (`SiftF2PullStats`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PullPruneStats {
    pub granules_key_skipped: u64,
    pub granules_zone_skipped: u64,
    pub granules_daymask_skipped: u64,
    pub granules_bloom_skipped: u64,
    pub granules_skip_skipped: u64,
    pub subgran_frames_pruned: u64,
}

/// Predicate pushdown specification for [`PullPrune`].
#[derive(Clone, Debug, Default)]
pub struct PullPruneSpec {
    pub col_defs: Vec<ColDef>,
    pub preds: Vec<ColPred>,
    pub key_spec: Option<SiftKeySpec>,
    pub key_ranges: Vec<SiftMarkRange>,
    /// Optional time range `(lo, hi)` checked against `SEC_TIME_DAYMASK` and
    /// v2 subgranule `time_col` bounds.
    pub time_window: Option<(i64, i64)>,
    /// Optional per-granule `MinMaxZone` overrides `(col, zones[ngranules])`.
    pub extra_minmax: Vec<(usize, Vec<MinMaxZone>)>,
}

/// Granule and subgranule pruner combining `SEC_KEY_MARKS` ver 1/2, `SEC_ZONES` /
/// `MinMaxZone`, `SEC_TIME_DAYMASK`, `SKP2` skip indexes, and `SEC_VARIANT_EXC`
/// (`src/col/f2/pull_prune.c`).
#[derive(Debug)]
pub struct PullPrune {
    spec: PullPruneSpec,
    ngranules: u32,
    granule_rows: Vec<u32>,
    zones: Vec<Option<Vec<SiftZone>>>,
    exceptions: Vec<SiftVariantExcSummary>,
    daymask_blob: Option<Vec<u8>>,
    key_marks_blob: Option<Vec<u8>>,
    skip_blob: Option<Vec<u8>>,
    /// Candidate granule IDs surviving key-mark span pruning.
    candidates: Vec<u32>,
    cursor: usize,
    pub stats: PullPruneStats,
}

impl PullPrune {
    /// Opens a [`PullPrune`] cursor over `view`, eagerly computing key-mark
    /// granule spans and loading only the zone slices for predicate columns.
    pub fn open<H: PartHost>(
        view: &PartView<'_, H>,
        spec: PullPruneSpec,
    ) -> Result<Self, SiftError> {
        let gdir = view.granule_dir()?;
        let ngranules = view.part().hdr.ngranules;
        let granule_rows: Vec<u32> = if gdir.len() == ngranules as usize {
            gdir.iter().map(|d| u32::from(d.nrows)).collect()
        } else {
            vec![view.part().hdr.granule_rows; ngranules as usize]
        };

        let mut exceptions = view.variant_exceptions()?;
        exceptions.sort_by_key(|e| (e.granule, e.col));

        let mut zones = Vec::with_capacity(spec.preds.len());
        for p in &spec.preds {
            let z = view.column_zones(p.col as u16)?;
            zones.push(z);
        }

        let daymask_blob = if spec.time_window.is_some() {
            view.daymask_bytes()?
        } else {
            None
        };
        let key_marks_blob = match &spec.key_spec {
            Some(ks) => view.key_marks_bytes(ks)?,
            None => None,
        };
        let skip_blob = if !spec.preds.is_empty() {
            view.skip_index_bytes()?
        } else {
            None
        };

        let mut stats = PullPruneStats::default();
        let mut candidates = Vec::with_capacity(ngranules as usize);

        if let (Some(ks), Some(km_blob)) = (&spec.key_spec, &key_marks_blob)
            && !spec.key_ranges.is_empty()
        {
            let km = KeyMarks::open(km_blob, ks, ngranules)?;
            for g in 0..ngranules {
                let lo = km.lo(g);
                let hi = km.hi(g).unwrap_or(lo);
                if mark_ranges_overlap(&spec.key_ranges, lo, hi) {
                    candidates.push(g);
                } else {
                    stats.granules_key_skipped += 1;
                }
            }
        } else {
            candidates.extend(0..ngranules);
        }

        Ok(Self {
            spec,
            ngranules,
            granule_rows,
            zones,
            exceptions,
            daymask_blob,
            key_marks_blob,
            skip_blob,
            candidates,
            cursor: 0,
            stats,
        })
    }

    fn has_exception(&self, g: u32, col: u16) -> bool {
        self.exceptions
            .binary_search_by_key(&(g, col), |e| (e.granule, e.col))
            .is_ok()
    }

    /// Evaluates the combined [`ZoneVerdict`] for granule `g` across all
    /// predicates, daymask, `MinMaxZone` overrides, and `SKP2` skip indexes.
    pub fn evaluate_granule(&mut self, g: u32) -> Result<ZoneVerdict, SiftError> {
        if g >= self.ngranules {
            return Ok(ZoneVerdict::AllSkip);
        }
        let nrows = self.granule_rows[g as usize];
        let mut all_match = !self.spec.preds.is_empty();

        // 1. SEC_ZONES per-predicate verdicts.
        for (k, p) in self.spec.preds.iter().enumerate() {
            let Some(def) = self.spec.col_defs.get(p.col) else {
                all_match = false;
                continue;
            };
            let exc = self.has_exception(g, p.col as u16);
            if let Some(Some(zvec)) = self.zones.get(k) {
                let v = zone_verdict(def, p, &zvec[g as usize], nrows, exc);
                match v {
                    ZoneVerdict::AllSkip => {
                        self.stats.granules_zone_skipped += 1;
                        return Ok(ZoneVerdict::AllSkip);
                    }
                    ZoneVerdict::Partial => all_match = false,
                    ZoneVerdict::AllMatch => {}
                }
            } else {
                all_match = false;
            }
        }

        // 2. Extra MinMaxZone overrides (supports string minmax pruning too).
        for (col, mm_vec) in &self.spec.extra_minmax {
            if let Some(mm) = mm_vec.get(g as usize) {
                for p in self.spec.preds.iter().filter(|p| p.col == *col) {
                    if self.has_exception(g, *col as u16) {
                        all_match = false;
                        continue;
                    }
                    let v = match self.spec.col_defs.get(*col).map(|d| d.store) {
                        Some(ColStore::Str) => mm.prune_str(p),
                        Some(ColStore::Int) => {
                            let sz = SiftZone::from_min_max_int(mm);
                            let def = &self.spec.col_defs[*col];
                            match zone_verdict(def, p, &sz, nrows, false) {
                                ZoneVerdict::AllSkip => SkipVerdict::Prune,
                                ZoneVerdict::AllMatch => SkipVerdict::AllMatch,
                                ZoneVerdict::Partial => SkipVerdict::MayMatch,
                            }
                        }
                        _ => SkipVerdict::MayMatch,
                    };
                    match v {
                        SkipVerdict::Prune => {
                            self.stats.granules_zone_skipped += 1;
                            return Ok(ZoneVerdict::AllSkip);
                        }
                        SkipVerdict::MayMatch => all_match = false,
                        SkipVerdict::AllMatch => {}
                    }
                }
            }
        }

        // 3. SEC_TIME_DAYMASK pruning.
        if let (Some((tlo, thi)), Some(dm_blob)) = (self.spec.time_window, &self.daymask_blob) {
            let dm = Daymask::open(dm_blob, self.ngranules)?;
            if !self.has_exception(g, dm.col()) && !dm.overlaps(g, tlo, thi) {
                self.stats.granules_daymask_skipped += 1;
                return Ok(ZoneVerdict::AllSkip);
            }
        }

        // 4. SKP2 skip index probing.
        if let Some(skip_blob) = &self.skip_blob {
            let reader =
                SkipIndexReader::open(skip_blob, self.spec.col_defs.len(), self.ngranules)?;
            for (k, p) in self.spec.preds.iter().enumerate() {
                if self.has_exception(g, p.col as u16) {
                    continue;
                }
                let Some(def) = self.spec.col_defs.get(p.col) else {
                    continue;
                };
                if let Some(q) = SkipQuery::prepare(&reader, def.store, p, None) {
                    let no_nulls = self
                        .zones
                        .get(k)
                        .and_then(|opt| opt.as_ref())
                        .is_some_and(|zv| zv[g as usize].nnull == 0);
                    let (verdict, kind) = reader.probe_kind(&q, g as usize, no_nulls)?;
                    if verdict == SkipVerdict::Prune {
                        if kind.is_some_and(|kd| kd.is_bloom()) {
                            self.stats.granules_bloom_skipped += 1;
                        } else {
                            self.stats.granules_skip_skipped += 1;
                        }
                        return Ok(ZoneVerdict::AllSkip);
                    }
                }
            }
        }

        Ok(if all_match {
            ZoneVerdict::AllMatch
        } else {
            ZoneVerdict::Partial
        })
    }

    /// Advances to the next surviving granule, returning `(granule_id, verdict)`
    /// (`sift_f2_pull_prune_next`).
    pub fn next_granule(&mut self) -> Result<Option<(u32, ZoneVerdict)>, SiftError> {
        while self.cursor < self.candidates.len() {
            let g = self.candidates[self.cursor];
            self.cursor += 1;
            let verdict = self.evaluate_granule(g)?;
            if verdict != ZoneVerdict::AllSkip {
                return Ok(Some((g, verdict)));
            }
        }
        Ok(None)
    }

    /// Prunes 256-row subgranule frames in `active_bits` for granule `g` using
    /// `SEC_KEY_MARKS` v2 (`prune_granule_frames`), returning frames pruned.
    pub fn prune_subgranule_frames(
        &mut self,
        g: u32,
        active_bits: &mut [u64],
    ) -> Result<u32, SiftError> {
        let (Some(ks), Some(km_blob)) = (&self.spec.key_spec, &self.key_marks_blob) else {
            return Ok(0);
        };
        let km = KeyMarks::open(km_blob, ks, self.ngranules)?;
        if !km.has_sub() {
            return Ok(0);
        }
        let key_ranges = if self.spec.key_ranges.is_empty() {
            None
        } else {
            Some(self.spec.key_ranges.as_slice())
        };
        let pruned = km.prune_granule_frames(
            g,
            self.granule_rows[g as usize],
            key_ranges,
            self.spec.time_window,
            active_bits,
        );
        self.stats.subgran_frames_pruned += u64::from(pruned);
        Ok(pruned)
    }
}
