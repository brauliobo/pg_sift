//! Preagg cube specification, calendar truncation transforms, rollup prefixes,
//! `per_fact` rollups with fact-level shredded JSONB dimensions (`6e3157b1fd`),
//! cube family metadata (`SEC_PREAGG_FAMILY_META` `"PAFM"` ver 1/2), and
//! `SEC_PREAGG_CELL_COUNTS` (`"PACC"` v1).

use std::cell::Cell;

use sift_codec::fmix64;
use sift_host::SiftError;

use crate::path::{ColSchema, ColType, MeasureFn, PreaggPathSpec, dimension_kind, validate_paths};
use crate::wire::{
    DimKind, MeasKind, PreaggCubeDesc, PreaggSketchSpec, SIFT_DERIVED_LEAF_BASE,
    SIFT_PAG_HAS_PACKED_DIST, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS,
    SIFT_PCUBE_LIST, SIFT_PCUBE_PER_FACT, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS,
    SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS,
};

pub const SIFT_TS_MIN_VALID: i64 = -211_813_488_000_000_000;
pub const SIFT_TS_END_VALID: i64 = 9_223_371_331_200_000_000;
pub const SIFT_DATEBIN_MINUTE: i64 = 60_000_000;
pub const SIFT_DATEBIN_HOUR: i64 = 3_600_000_000;
pub const SIFT_DATEBIN_DAY: i64 = 86_400_000_000;
pub const SIFT_DATEBIN_MONTH: i64 = -1;
pub const SIFT_DATEBIN_WEEK: i64 = -2;
pub const SIFT_DATEBIN_QUARTER: i64 = -3;
pub const SIFT_DATEBIN_YEAR: i64 = -4;

pub const SIFT_PAG_FAMILY_META_MAGIC: u32 = 0x4D46_4150; // "PAFM"
pub const SIFT_PAG_FAMILY_META_VERSION_1: u16 = 1;
pub const SIFT_PAG_FAMILY_META_VERSION: u16 = 2;

pub const SIFT_CFAM_CAP_ROW_COUNT: u32 = 1 << 0;
pub const SIFT_CFAM_CAP_MEASURES: u32 = 1 << 1;
pub const SIFT_CFAM_CAP_DISTINCT: u32 = 1 << 2;
pub const SIFT_CFAM_CAP_SKETCHES: u32 = 1 << 3;
pub const SIFT_CFAM_CAP_ELEMENTS: u32 = 1 << 4;
pub const SIFT_CFAM_CAP_LIST: u32 = 1 << 5;
pub const SIFT_CFAM_CAP_PER_FACT: u32 = 1 << 6;
pub const SIFT_CFAM_CAP_COND_STREAMS: u32 = 1 << 7;
pub const SIFT_CFAM_CAP_EXTREMA: u32 = 1 << 8;
pub const SIFT_CFAM_CAP_PACKED_DIST: u32 = 1 << 9;

pub const SIFT_CFAM_CAL_DAY: u16 = 1 << 0;
pub const SIFT_CFAM_CAL_WEEK: u16 = 1 << 1;
pub const SIFT_CFAM_CAL_MONTH: u16 = 1 << 2;
pub const SIFT_CFAM_CAL_QUARTER: u16 = 1 << 3;
pub const SIFT_CFAM_CAL_YEAR: u16 = 1 << 4;
pub const SIFT_CFAM_CAL_MINUTE: u16 = 1 << 5;
pub const SIFT_CFAM_CAL_HOUR: u16 = 1 << 6;
pub const SIFT_CFAM_CAL_DATE_SRC: u16 = 1 << 7;
pub const SIFT_CFAM_CAL_TS_SRC: u16 = 1 << 8;

pub const SIFT_CFAM_DICT_BASE_REF: u16 = 1 << 0;
pub const SIFT_CFAM_DICT_OWN: u16 = 1 << 1;
pub const SIFT_CFAM_DICT_IMAGE32: u16 = 1 << 2;

pub const SIFT_PAG_CELL_COUNTS_MAGIC: u32 = 0x4343_4150; // "PACC"
pub const SIFT_PAG_CELL_COUNTS_VERSION: u16 = 1;

/// Calendar floor division, month id, and month start matching `sift_pag_*`.
pub use sift_abi::calendar::{date_month, floor_div, month_first_day};

#[inline(always)]
pub const fn ts_finite(t: i64) -> bool {
    t != i64::MIN && t != i64::MAX
}

#[inline(always)]
pub const fn date_to_timestamp(day: i64) -> Option<i64> {
    const MIN_DAY: i64 = SIFT_TS_MIN_VALID / SIFT_DATEBIN_DAY;
    const END_DAY: i64 = SIFT_TS_END_VALID / SIFT_DATEBIN_DAY;
    match day {
        d if d == i32::MIN as i64 => Some(i64::MIN),
        d if d == i32::MAX as i64 => Some(i64::MAX),
        MIN_DAY..END_DAY => Some(day * SIFT_DATEBIN_DAY),
        _ => None,
    }
}

#[inline(always)]
pub const fn calendar_trunc(ts: i64, stride: i64) -> Option<i64> {
    let out = if !ts_finite(ts) {
        ts
    } else if stride > 0 {
        ts.div_euclid(stride) * stride
    } else {
        let day = ts.div_euclid(SIFT_DATEBIN_DAY);
        let first = match stride {
            SIFT_DATEBIN_WEEK => (day + 5).div_euclid(7) * 7 - 5,
            SIFT_DATEBIN_YEAR => {
                let month = (date_month(day as i32) as i64).div_euclid(12) * 12;
                month_first_day(month as i32) as i64
            }
            SIFT_DATEBIN_QUARTER => {
                let month = (date_month(day as i32) as i64).div_euclid(3) * 3;
                month_first_day(month as i32) as i64
            }
            _ => month_first_day(date_month(day as i32)) as i64,
        };
        first * SIFT_DATEBIN_DAY
    };
    if !ts_finite(out) || (out >= SIFT_TS_MIN_VALID && out < SIFT_TS_END_VALID) {
        Some(out)
    } else {
        None
    }
}

thread_local! {
    /// Last truncated calendar interval `(stride, lo, hi)` where every `ts` in `[lo, hi)`
    /// truncates to `lo`. Initialized to an empty interval `(0, 1, 0)`.
    static LAST_CAL_TRUNC: Cell<(i64, i64, i64)> = const { Cell::new((0, 1, 0)) };
}

/// Fast cached wrapper around [`calendar_trunc`] for hot preagg cell scans where consecutive
/// cells repeat the same date/month/week bucket.
#[inline(always)]
pub fn calendar_trunc_cached(ts: i64, stride: i64) -> Option<i64> {
    if !ts_finite(ts) {
        return Some(ts);
    }
    if let Some(hit) = LAST_CAL_TRUNC.with(|c| {
        let (cs, lo, hi) = c.get();
        (cs == stride && ts >= lo && ts < hi).then_some(lo)
    }) {
        return Some(hit);
    }
    calendar_trunc_slow(ts, stride)
}

#[inline(never)]
fn calendar_trunc_slow(ts: i64, stride: i64) -> Option<i64> {
    let lo = calendar_trunc(ts, stride)?;
    if (SIFT_TS_MIN_VALID..SIFT_TS_END_VALID).contains(&ts) {
        let hi_opt = if stride > 0 {
            lo.checked_add(stride)
        } else {
            let day = lo.div_euclid(SIFT_DATEBIN_DAY);
            let next_day = if stride == SIFT_DATEBIN_WEEK {
                day.checked_add(7)
            } else {
                let step = match stride {
                    SIFT_DATEBIN_YEAR => 12i32,
                    SIFT_DATEBIN_QUARTER => 3i32,
                    _ => 1i32,
                };
                date_month(day as i32)
                    .checked_add(step)
                    .map(|nm| i64::from(month_first_day(nm)))
            };
            next_day.and_then(|nd| nd.checked_mul(SIFT_DATEBIN_DAY))
        };
        if let Some(hi) = hi_opt
            && hi > lo
            && hi <= SIFT_TS_END_VALID
        {
            LAST_CAL_TRUNC.with(|c| c.set((stride, lo, hi)));
        }
    }
    Some(lo)
}

/// Returns the calendar truncation stride for `kind`, or `0` if non-truncated (`sift_preagg_trunc_stride`).
#[inline]
pub const fn trunc_stride(kind: DimKind) -> i64 {
    match kind {
        DimKind::TsDay | DimKind::DateDay => SIFT_DATEBIN_DAY,
        DimKind::TsMonth | DimKind::DateMonth => SIFT_DATEBIN_MONTH,
        DimKind::TsMinute | DimKind::DateMinute => SIFT_DATEBIN_MINUTE,
        DimKind::TsHour | DimKind::DateHour => SIFT_DATEBIN_HOUR,
        DimKind::TsWeek | DimKind::DateWeek => SIFT_DATEBIN_WEEK,
        DimKind::TsQuarter | DimKind::DateQuarter => SIFT_DATEBIN_QUARTER,
        DimKind::TsYear | DimKind::DateYear => SIFT_DATEBIN_YEAR,
        _ => 0,
    }
}

/// True when `source` calendar truncation refines `target` (`sift_preagg_trunc_refines`).
#[inline]
pub const fn trunc_refines(source: i64, target: i64) -> bool {
    if source == target {
        return true;
    }
    if source > 0 && target > 0 {
        return target % source == 0;
    }
    if source > 0 {
        return SIFT_DATEBIN_DAY % source == 0;
    }
    (source == SIFT_DATEBIN_MONTH
        && (target == SIFT_DATEBIN_QUARTER || target == SIFT_DATEBIN_YEAR))
        || (source == SIFT_DATEBIN_QUARTER && target == SIFT_DATEBIN_YEAR)
}

/// Truncates a raw timestamp/date integer using `kind` (`sift_preagg_trunc_value`).
#[inline]
pub const fn trunc_value(kind: DimKind, raw: i64) -> Option<i64> {
    let ts = if kind.is_date_trunc() {
        match date_to_timestamp(raw) {
            Some(v) => v,
            None => return None,
        }
    } else {
        raw
    };
    calendar_trunc(ts, trunc_stride(kind))
}

/// True when `raw` already sits on a `kind` truncation boundary (`sift_preagg_trunc_aligned`).
#[inline]
pub const fn trunc_aligned(kind: DimKind, raw: i64) -> bool {
    let ts = if kind.is_date_trunc() {
        match date_to_timestamp(raw) {
            Some(v) => v,
            None => return false,
        }
    } else {
        raw
    };
    if !ts_finite(ts) {
        return false;
    }
    matches!(calendar_trunc(ts, trunc_stride(kind)), Some(t) if t == ts)
}

/// Complete multi-cube build plan (`SiftPreaggPlan`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PreaggPlan {
    pub ncols: usize,
    pub cubes: Vec<PreaggCubeDesc>,
    pub sketches: Vec<Vec<PreaggSketchSpec>>,
    pub group_leaf: Option<usize>,
    pub packed_distinct: bool,
    pub extrema_counts: bool,
    pub keep_rollups_mask: u64,
    pub exempt_mask: u64,
}

impl PreaggPlan {
    pub fn add_cube(
        &mut self,
        cd: PreaggCubeDesc,
        sketches: Vec<PreaggSketchSpec>,
    ) -> Result<usize, SiftError> {
        if self.cubes.len() >= SIFT_PREAGG_MAX_CUBES {
            return Err(SiftError::Limit {
                msg: "too many preagg cubes in plan".to_owned(),
                detail: String::new(),
                hint: format!("A preagg plan supports at most {SIFT_PREAGG_MAX_CUBES} cubes."),
            });
        }
        let idx = self.cubes.len();
        self.cubes.push(cd);
        self.sketches.push(sketches);
        Ok(idx)
    }
}

/// Builds a `PreaggPlan` from a base schema, key dimensions, and `PreaggPathSpec`,
/// implementing the exact two-pass fact-before-element dimension ordering and
/// `per_fact_rollups` generation from `spec.c` + commit `6e3157b1fd`.
pub fn build_plan_from_spec(
    base: &ColSchema,
    key_dims: &[(usize, DimKind)],
    spec: &PreaggPathSpec,
    rollup_prefixes: bool,
) -> Result<PreaggPlan, SiftError> {
    let paths = validate_paths(base, spec)?;
    let mut plan = PreaggPlan {
        ncols: base.cols.len(),
        group_leaf: paths.group,
        packed_distinct: true,
        extrema_counts: true,
        ..PreaggPlan::default()
    };

    let mut cd = PreaggCubeDesc::default();
    let ncols = base.cols.len();
    for &(leaf, kind) in key_dims {
        push_cube_dim(&mut cd, ncols, leaf, kind)?;
    }

    // Two-pass ordering matching `6e3157b1fd`: fact-level dimensions (`parent == None`,
    // including shredded JSONB `doc2.k`) are added first; element-level dimensions
    // (under `unnest` or virtual lookup outputs) are added second and tracked in `elem_dims`.
    let mut elem_dims: Vec<usize> = Vec::new();
    for pass in 0..2 {
        for &leaf in &paths.dims {
            let is_fact = leaf < base.cols.len() && base.cols[leaf].parent.is_none();
            if is_fact != (pass == 0) {
                continue;
            }
            let kind = if leaf < base.cols.len() {
                dimension_kind(&base.cols[leaf]).unwrap_or(DimKind::Int64)
            } else {
                DimKind::Dict32
            };
            push_cube_dim(&mut cd, ncols, leaf, kind)?;
            if !is_fact {
                elem_dims.push(leaf);
            }
        }
    }

    // Attach measures and distinct leaves.
    for (i, m) in spec.measures.iter().enumerate() {
        let Some(leaf) = paths.measures[i] else {
            continue;
        };
        if m.func == MeasureFn::CountDistinct {
            if !cd.dist_leaf[..usize::from(cd.ndistinct)].contains(&(leaf as u16)) {
                if usize::from(cd.ndistinct) >= SIFT_PREAGG_MAX_DIST {
                    return Err(SiftError::InvalidParam {
                        msg: "Too many distinct columns.".to_owned(),
                    });
                }
                let idx = usize::from(cd.ndistinct);
                cd.dist_leaf[idx] = leaf as u16;
                cd.ndistinct += 1;
            }
            continue;
        }
        let mk = match base.cols[leaf].col_type {
            ColType::Float4 => MeasKind::F4,
            ColType::Float8 => MeasKind::F8,
            ColType::Numeric => MeasKind::Num64,
            _ => MeasKind::Int64,
        };
        if !cd.meas_leaf[..usize::from(cd.nmeasures)].contains(&(leaf as u16)) {
            if usize::from(cd.nmeasures) >= SIFT_PREAGG_MAX_MEAS {
                return Err(SiftError::InvalidParam {
                    msg: "Too many measures.".to_owned(),
                });
            }
            let idx = usize::from(cd.nmeasures);
            cd.meas_leaf[idx] = leaf as u16;
            cd.meas_kind[idx] = mk as u8;
            cd.nmeasures += 1;
        }
    }

    if let Some(bucket_leaf) = paths.bucket {
        let pos = cd.meas_leaf[..usize::from(cd.nmeasures)]
            .iter()
            .position(|&l| usize::from(l) == bucket_leaf);
        let m_idx = match pos {
            Some(p) => p,
            None => {
                if usize::from(cd.nmeasures) >= SIFT_PREAGG_MAX_MEAS {
                    return Err(SiftError::InvalidParam {
                        msg: "Too many measures for bucket.".to_owned(),
                    });
                }
                let idx = usize::from(cd.nmeasures);
                cd.meas_leaf[idx] = bucket_leaf as u16;
                cd.meas_kind[idx] = match base.cols[bucket_leaf].col_type {
                    ColType::Float4 => MeasKind::F4 as u8,
                    ColType::Float8 => MeasKind::F8 as u8,
                    ColType::Numeric => MeasKind::Num64 as u8,
                    _ => MeasKind::Int64 as u8,
                };
                cd.nmeasures += 1;
                idx
            }
        };
        cd.bin_meas = (m_idx + 1) as u8;
        cd.bin_cut = spec.cuts;
    }

    if let Some(group_idx) = paths.group {
        let npre_map = cd.ndims;
        for (leaf, col) in base.cols.iter().enumerate() {
            if col.parent == Some(group_idx) && col.is_map_key {
                push_cube_dim(&mut cd, ncols, leaf, DimKind::Dict32)?;
            }
        }
        if elem_dims.is_empty() && cd.nmeasures == 0 && cd.ndims == npre_map {
            return Err(SiftError::InvalidParam {
                msg: "UNNEST requires an element dimension or measure.".to_owned(),
            });
        }
        cd.flags |= SIFT_PCUBE_ELEMENTS;
        let last_is_map_key = cd.ndims > 0
            && usize::from(cd.dim_leaf[usize::from(cd.ndims - 1)]) < base.cols.len()
            && base.cols[usize::from(cd.dim_leaf[usize::from(cd.ndims - 1)])].is_map_key;
        if spec.list_lookup.is_some() || !last_is_map_key {
            cd.flags |= SIFT_PCUBE_LIST;
        }
        if spec.per_fact {
            cd.flags |= SIFT_PCUBE_PER_FACT;
        }
        if let Some(el) = paths.enum_leaf {
            cd.flags |= SIFT_PCUBE_ELEM_ENUM;
            if cd.bin_meas != 0 {
                cd.flags |= SIFT_PCUBE_ELEM_ENUM_NN;
            }
            cd.enum_leaf = el as u16;
        }
    }

    plan.add_cube(cd, Vec::new())?;

    // Per-fact rollups drop trailing element dims one at a time, preserving all
    // leading key + fact-level shredded JSONB dimensions (`6e3157b1fd`).
    if (cd.flags & SIFT_PCUBE_PER_FACT) != 0
        && spec.per_fact
        && !elem_dims.is_empty()
        && cd.nmeasures > 0
        && base.cols[usize::from(cd.meas_leaf[0])].parent == paths.group
    {
        add_per_fact_rollups(&mut plan, elem_dims.len())?;
    } else if rollup_prefixes && cd.ndims > 1 {
        add_rollup_prefixes(&mut plan)?;
    }

    Ok(plan)
}

/// Appends per-fact rollup cubes dropping `1..=nelem_dims` trailing element dimensions.
pub fn add_per_fact_rollups(plan: &mut PreaggPlan, nelem_dims: usize) -> Result<(), SiftError> {
    let Some(base_cd) = plan.cubes.first().copied() else {
        return Ok(());
    };
    let base_ndims = usize::from(base_cd.ndims);
    let max_drop = nelem_dims.min(base_ndims);
    for drop_n in 1..=max_drop {
        let mut r = base_cd;
        let kept = base_ndims - drop_n;
        r.ndims = kept as u8;
        for d in kept..SIFT_PREAGG_MAX_DIMS {
            r.dim_leaf[d] = 0;
            r.dim_kind[d] = 0;
        }
        if plan.cubes.iter().any(|c| c.same_shape(&r)) {
            continue;
        }
        let idx = plan.add_cube(r, Vec::new())?;
        if idx < 64 {
            plan.keep_rollups_mask |= 1u64 << idx;
        }
    }
    Ok(())
}

/// Appends strict dimension-prefix rollup cubes (`ndims - 1` down to `0`).
pub fn add_rollup_prefixes(plan: &mut PreaggPlan) -> Result<(), SiftError> {
    let Some(base_cd) = plan.cubes.first().copied() else {
        return Ok(());
    };
    for kept in (0..usize::from(base_cd.ndims)).rev() {
        let mut r = base_cd;
        r.ndims = kept as u8;
        for d in kept..SIFT_PREAGG_MAX_DIMS {
            r.dim_leaf[d] = 0;
            r.dim_kind[d] = 0;
        }
        if !plan.cubes.iter().any(|c| c.same_shape(&r)) {
            plan.add_cube(r, Vec::new())?;
        }
    }
    Ok(())
}

/// True when `coarse` dimensions are a subset of `fine` dimensions (`sift_preagg_cube_dims_subset`).
pub fn cube_dims_subset(coarse: &PreaggCubeDesc, fine: &PreaggCubeDesc) -> bool {
    for d in 0..usize::from(coarse.ndims) {
        let leaf = coarse.dim_leaf[d];
        let kind = coarse.dim_kind[d];
        let mut found = false;
        for f in 0..usize::from(fine.ndims) {
            if fine.dim_leaf[f] == leaf && fine.dim_kind[f] == kind {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    true
}

/// Calendar capability mask of a cube (`sift_preagg_cube_cal_transforms`).
pub fn cube_cal_transforms(cd: &PreaggCubeDesc) -> u16 {
    let mut mask = 0u16;
    for d in 0..usize::from(cd.ndims) {
        let Some(kind) = cd.dim_kind_at(d) else {
            continue;
        };
        if kind == DimKind::Month {
            mask |= SIFT_CFAM_CAL_MONTH | SIFT_CFAM_CAL_DATE_SRC;
            continue;
        }
        let bit = match trunc_stride(kind) {
            SIFT_DATEBIN_DAY => SIFT_CFAM_CAL_DAY,
            SIFT_DATEBIN_WEEK => SIFT_CFAM_CAL_WEEK,
            SIFT_DATEBIN_MONTH => SIFT_CFAM_CAL_MONTH,
            SIFT_DATEBIN_QUARTER => SIFT_CFAM_CAL_QUARTER,
            SIFT_DATEBIN_YEAR => SIFT_CFAM_CAL_YEAR,
            SIFT_DATEBIN_MINUTE => SIFT_CFAM_CAL_MINUTE,
            SIFT_DATEBIN_HOUR => SIFT_CFAM_CAL_HOUR,
            _ => continue,
        };
        mask |= bit
            | if kind.is_date_trunc() {
                SIFT_CFAM_CAL_DATE_SRC
            } else {
                SIFT_CFAM_CAL_TS_SRC
            };
    }
    mask
}

/// Order-independent canonical hash of `(dim_leaf, dim_kind)` (`sift_preagg_cube_dims_hash`).
pub fn cube_dims_hash(cd: &PreaggCubeDesc) -> u64 {
    let mut h = fmix64(u64::from(cd.ndims).wrapping_add(0x9E37_79B9_7F4A_7C15));
    for d in 0..usize::from(cd.ndims) {
        let pair = (u64::from(cd.dim_leaf[d]) << 8) | u64::from(cd.dim_kind[d]);
        h ^= fmix64(pair.wrapping_add(1));
    }
    fmix64(h)
}

/// Semantic state capability mask (`sift_preagg_cube_state_caps`).
pub fn cube_state_caps(cd: &PreaggCubeDesc, pag_flags: u32, ncond_streams: u16) -> u32 {
    let mut caps = SIFT_CFAM_CAP_ROW_COUNT;
    if cd.nmeasures > 0 {
        caps |= SIFT_CFAM_CAP_MEASURES | SIFT_CFAM_CAP_EXTREMA;
    }
    if cd.ndistinct > 0 {
        caps |= SIFT_CFAM_CAP_DISTINCT;
    }
    if cd.nsketches > 0 {
        caps |= SIFT_CFAM_CAP_SKETCHES;
    }
    if (cd.flags & SIFT_PCUBE_ELEMENTS) != 0 {
        caps |= SIFT_CFAM_CAP_ELEMENTS;
    }
    if (cd.flags & SIFT_PCUBE_LIST) != 0 {
        caps |= SIFT_CFAM_CAP_LIST;
    }
    if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 {
        caps |= SIFT_CFAM_CAP_PER_FACT;
    }
    if ncond_streams > 0 {
        caps |= SIFT_CFAM_CAP_COND_STREAMS;
    }
    if (pag_flags & SIFT_PAG_HAS_PACKED_DIST) != 0 {
        caps |= SIFT_CFAM_CAP_PACKED_DIST;
    }
    caps
}

fn push_cube_dim(
    cd: &mut PreaggCubeDesc,
    ncols: usize,
    leaf: usize,
    kind: DimKind,
) -> Result<(), SiftError> {
    let leaf_u16 = if leaf < ncols {
        leaf as u16
    } else {
        SIFT_DERIVED_LEAF_BASE + (leaf - ncols) as u16
    };
    for d in 0..usize::from(cd.ndims) {
        if cd.dim_leaf[d] == leaf_u16 && cd.dim_kind[d] == kind as u8 {
            return Ok(());
        }
    }
    if usize::from(cd.ndims) >= SIFT_PREAGG_MAX_DIMS {
        return Err(SiftError::InvalidParam {
            msg: "Too many dimensions.".to_owned(),
        });
    }
    let d = usize::from(cd.ndims);
    cd.dim_leaf[d] = leaf_u16;
    cd.dim_kind[d] = kind as u8;
    cd.ndims += 1;
    Ok(())
}
