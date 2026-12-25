#![forbid(unsafe_code)]

//! Composable `F1UnitSinkChain` (`DictCountSink` -> `RangeCountSink` -> `KtabSink` -> `CubeSink`)
//! mirroring `src/col/f1_engine/store_ops_{dict_count,range_count,ktab,preagg}.c`.

use std::collections::{BTreeMap, HashMap, HashSet};

use sift_col_api::{ColOp, ColPred, ColSource, ColStore, ColTest, ColUnit, str_matches_op};
use sift_f1_store::f1_preagg::{CubeMeasureData, F1CubeDim};
use sift_host::{Host, SiftError};
use sift_vec::f8_quiet;

use crate::scan::F1ColSource;

/// Supported pre-aggregate computation kinds.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum F1AggKind {
    CountStar,
    CountCol(usize),
    SumInt(usize),
    MinInt(usize),
    MaxInt(usize),
    SumFloat(usize),
}

/// Analytical aggregation request evaluated over an [`F1ColSource`].
#[derive(Clone, Debug)]
pub struct F1AggQuery {
    /// Optional `GROUP BY` dimension leaf (`None` = global aggregate).
    pub group_col: Option<usize>,
    pub agg: F1AggKind,
    pub preds: Vec<ColPred>,
}

/// Exact aggregate state for one group (or the global group).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct F1AggState {
    pub count: u64,
    pub sum_i: i128,
    pub sum_f: f64,
    pub min_i: Option<i64>,
    pub max_i: Option<i64>,
}

impl F1AggState {
    pub fn add_count(&mut self, n: u64) {
        self.count += n;
    }

    pub fn add_int(&mut self, count: u64, sum: i128, mn: Option<i64>, mx: Option<i64>) {
        self.count += count;
        self.sum_i += sum;
        if let Some(lo) = mn {
            self.min_i = Some(self.min_i.map_or(lo, |cur| cur.min(lo)));
        }
        if let Some(hi) = mx {
            self.max_i = Some(self.max_i.map_or(hi, |cur| cur.max(hi)));
        }
    }

    pub fn add_float(&mut self, count: u64, sum: f64) {
        self.count += count;
        self.sum_f = f8_quiet(self.sum_f + sum);
    }
}

/// Telemetry counters showing which fast-path sink answered each unit/segment.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1SinkStats {
    pub dict_count_hits: u64,
    pub range_count_hits: u64,
    pub ktab_hits: u64,
    pub cube_hits: u64,
    pub fallback_units: u64,
}

/// Aggregated query result map (`None` key = NULL group / global group; `Some(k)` = group key).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct F1AggResult {
    pub groups: BTreeMap<Option<i64>, F1AggState>,
    pub stats: F1SinkStats,
}

/// Optional segment-level precomputed metadata (`Ktab` histograms per `(seg_gen, leaf)`).
#[derive(Clone, Debug, Default)]
pub struct F1SegmentPreaggCache {
    pub ktabs: HashMap<(u64, usize), F1CubeDim>,
    /// Generations whose every unit is exact (`all_visible && !dirty && !tomb`).
    pub exact_segments: HashSet<u64>,
}

/// Composable unit sink trait (`SiftF1UnitSink`).
pub trait F1UnitSink<H: Host> {
    /// Offers `unit` to this sink. Returns `Ok(true)` if the unit was completely answered
    /// (so row decoding is skipped), or `Ok(false)` to pass to the next sink / fallback scan.
    fn offer(
        &mut self,
        src: &F1ColSource<'_, H>,
        unit: &ColUnit,
        query: &F1AggQuery,
        cache: &F1SegmentPreaggCache,
        out: &mut F1AggResult,
    ) -> Result<bool, SiftError>;
}

/// Answers global `COUNT(*)` / `COUNT(col)` with a single string predicate directly from
/// `DICT_LOOKUP_COUNT` (`store_ops_dict_count.c`), once per exact segment.
#[derive(Debug, Default)]
pub struct DictCountSink {
    answered_segs: HashSet<u64>,
}

impl<H: Host> F1UnitSink<H> for DictCountSink {
    fn offer(
        &mut self,
        src: &F1ColSource<'_, H>,
        unit: &ColUnit,
        query: &F1AggQuery,
        cache: &F1SegmentPreaggCache,
        out: &mut F1AggResult,
    ) -> Result<bool, SiftError> {
        if unit.in_wbuf
            || query.group_col.is_some()
            || !matches!(query.agg, F1AggKind::CountStar | F1AggKind::CountCol(_))
            || query.preds.len() != 1
            || !cache.exact_segments.contains(&unit.seg_gen)
            || !src.unit_exact(unit)
        {
            return Ok(false);
        }
        let pred = &query.preds[0];
        if src.schema().cols[pred.col].store != ColStore::Str
            || !matches!(
                pred.op,
                ColOp::Eq | ColOp::Prefix | ColOp::Lt | ColOp::Le | ColOp::Gt | ColOp::Ge
            )
        {
            return Ok(false);
        }
        if let F1AggKind::CountCol(c) = query.agg
            && c != pred.col
        {
            return Ok(false);
        }
        if self.answered_segs.contains(&unit.seg_gen) {
            out.stats.dict_count_hits += 1;
            return Ok(true);
        }
        let Some(dict) = src.segment_dict(unit.seg_gen, pred.col) else {
            return Ok(false);
        };
        let Some(counts) = &dict.row_counts else {
            return Ok(false);
        };
        let mut matched = 0u64;
        for (code, &cnt) in counts.iter().enumerate() {
            if let Some(s) = dict.get(code as u32)
                && str_matches_op(pred.op, s, &pred.vals)
            {
                matched += u64::from(cnt);
            }
        }
        out.groups.entry(None).or_default().add_count(matched);
        self.answered_segs.insert(unit.seg_gen);
        out.stats.dict_count_hits += 1;
        Ok(true)
    }
}

/// Answers global aggregates (`COUNT`, `SUM`, `MIN`, `MAX`) directly from unit zone maps
/// when the unit is exact and every predicate provably holds for all rows (`store_ops_range_count.c`).
#[derive(Debug, Default)]
pub struct RangeCountSink;

impl<H: Host> F1UnitSink<H> for RangeCountSink {
    fn offer(
        &mut self,
        src: &F1ColSource<'_, H>,
        unit: &ColUnit,
        query: &F1AggQuery,
        _cache: &F1SegmentPreaggCache,
        out: &mut F1AggResult,
    ) -> Result<bool, SiftError> {
        if query.group_col.is_some() || !src.unit_exact(unit) {
            return Ok(false);
        }
        for pred in &query.preds {
            let z = src.zone(unit, pred.col)?;
            let dict = src.segment_dict(unit.seg_gen, pred.col);
            let test = ColTest::compile(&src.schema().cols[pred.col], dict, pred);
            if !test.zone_all_pass(&z) {
                return Ok(false);
            }
        }
        let st = out.groups.entry(None).or_default();
        match query.agg {
            F1AggKind::CountStar => st.add_count(u64::from(unit.nrows)),
            F1AggKind::CountCol(c) => {
                let z = src.zone(unit, c)?;
                if z.has_ovf {
                    return Ok(false);
                }
                st.add_count(u64::from(z.nvals - z.nnull));
            }
            F1AggKind::SumInt(c) => {
                let z = src.zone(unit, c)?;
                if z.has_ovf || z.nosum {
                    return Ok(false);
                }
                let nn = u64::from(z.nvals - z.nnull);
                st.add_int(
                    nn,
                    i128::from(z.sum_i),
                    (nn > 0).then_some(z.min),
                    (nn > 0).then_some(z.max),
                );
            }
            F1AggKind::MinInt(c) | F1AggKind::MaxInt(c) => {
                let z = src.zone(unit, c)?;
                if z.has_ovf {
                    return Ok(false);
                }
                let nn = u64::from(z.nvals - z.nnull);
                st.add_int(nn, 0, (nn > 0).then_some(z.min), (nn > 0).then_some(z.max));
            }
            F1AggKind::SumFloat(c) => {
                let z = src.zone(unit, c)?;
                if z.has_ovf || z.has_nan {
                    return Ok(false);
                }
                st.add_float(u64::from(z.nvals - z.nnull), z.sum_f);
            }
        }
        out.stats.range_count_hits += 1;
        Ok(true)
    }
}

/// Answers whole exact segments from their precomputed segment-level key table (`store_ops_ktab.c`).
#[derive(Debug, Default)]
pub struct KtabSink {
    answered_segs: HashSet<u64>,
}

impl<H: Host> F1UnitSink<H> for KtabSink {
    fn offer(
        &mut self,
        src: &F1ColSource<'_, H>,
        unit: &ColUnit,
        query: &F1AggQuery,
        cache: &F1SegmentPreaggCache,
        out: &mut F1AggResult,
    ) -> Result<bool, SiftError> {
        let Some(gcol) = query.group_col else {
            return Ok(false);
        };
        if unit.in_wbuf
            || !cache.exact_segments.contains(&unit.seg_gen)
            || !src.unit_exact(unit)
            || !query.preds.iter().all(|p| p.col == gcol)
        {
            return Ok(false);
        }
        if self.answered_segs.contains(&unit.seg_gen) {
            out.stats.ktab_hits += 1;
            return Ok(true);
        }
        let Some(dim) = cache.ktabs.get(&(unit.seg_gen, gcol)) else {
            return Ok(false);
        };
        if !fold_cube_dim(src, unit.seg_gen, dim, query, out) {
            return Ok(false);
        }
        self.answered_segs.insert(unit.seg_gen);
        out.stats.ktab_hits += 1;
        Ok(true)
    }
}

/// Answers exact units from their per-unit `F1CubeBlob` mini-cube (`store_ops_preagg.c`).
#[derive(Debug, Default)]
pub struct CubeSink;

impl<H: Host> F1UnitSink<H> for CubeSink {
    fn offer(
        &mut self,
        src: &F1ColSource<'_, H>,
        unit: &ColUnit,
        query: &F1AggQuery,
        _cache: &F1SegmentPreaggCache,
        out: &mut F1AggResult,
    ) -> Result<bool, SiftError> {
        let Some(gcol) = query.group_col else {
            return Ok(false);
        };
        if !src.unit_exact(unit) {
            return Ok(false);
        }
        // Any predicate not on `gcol` must provably pass all rows of this unit.
        for pred in &query.preds {
            if pred.col == gcol {
                continue;
            }
            let z = src.zone(unit, pred.col)?;
            let dict = src.segment_dict(unit.seg_gen, pred.col);
            let test = ColTest::compile(&src.schema().cols[pred.col], dict, pred);
            if !test.zone_all_pass(&z) {
                return Ok(false);
            }
        }
        let Some(cube) = src.unit_cube(unit.seg_gen, unit.unit_idx as usize) else {
            return Ok(false);
        };
        let Some(dim) = cube.dims.iter().find(|d| d.leaf == gcol as u32) else {
            return Ok(false);
        };
        if !fold_cube_dim(src, unit.seg_gen, dim, query, out) {
            return Ok(false);
        }
        out.stats.cube_hits += 1;
        Ok(true)
    }
}

fn fold_cube_dim<H: Host>(
    src: &F1ColSource<'_, H>,
    seg_gen: u64,
    dim: &F1CubeDim,
    query: &F1AggQuery,
    out: &mut F1AggResult,
) -> bool {
    let gcol = dim.leaf as usize;
    let dict = src.segment_dict(seg_gen, gcol);
    let dim_tests: Vec<(ColOp, ColTest)> = query
        .preds
        .iter()
        .filter(|p| p.col == gcol)
        .map(|p| (p.op, ColTest::compile(&src.schema().cols[gcol], dict, p)))
        .collect();

    // Locate requested measure in `dim.measures` (if needed).
    let meas = match query.agg {
        F1AggKind::CountStar => None,
        F1AggKind::CountCol(m)
        | F1AggKind::SumInt(m)
        | F1AggKind::MinInt(m)
        | F1AggKind::MaxInt(m)
        | F1AggKind::SumFloat(m) => {
            let found = dim.measures.iter().find(|md| match md {
                CubeMeasureData::Int { leaf, .. } | CubeMeasureData::Float { leaf, .. } => {
                    usize::from(*leaf) == m
                }
            });
            if found.is_none() {
                return false;
            }
            found
        }
    };

    let nval_groups = dim.counts.len() - usize::from(dim.has_null);
    for r in 0..dim.counts.len() {
        let is_null_grp = dim.has_null && r == nval_groups;
        let grp_key = if is_null_grp { None } else { Some(dim.keys[r]) };
        let keep = dim_tests.iter().all(|(op, t)| {
            if is_null_grp {
                *op == ColOp::IsNull
            } else {
                t.eval_i64(dim.keys[r])
            }
        });
        if !keep {
            continue;
        }
        let st = out.groups.entry(grp_key).or_default();
        match (query.agg, meas) {
            (F1AggKind::CountStar, _) => st.add_count(u64::from(dim.counts[r])),
            (F1AggKind::CountCol(_), Some(CubeMeasureData::Int { nn, .. }))
            | (F1AggKind::CountCol(_), Some(CubeMeasureData::Float { nn, .. })) => {
                st.add_count(u64::from(nn[r]));
            }
            (
                F1AggKind::SumInt(_) | F1AggKind::MinInt(_) | F1AggKind::MaxInt(_),
                Some(CubeMeasureData::Int {
                    nn, sum, min, max, ..
                }),
            ) => {
                let c = u64::from(nn[r]);
                let mn = min.as_ref().filter(|_| c > 0).map(|v| v[r]);
                let mx = max.as_ref().filter(|_| c > 0).map(|v| v[r]);
                st.add_int(c, sum[r], mn, mx);
            }
            (F1AggKind::SumFloat(_), Some(CubeMeasureData::Float { nn, sum, .. })) => {
                st.add_float(u64::from(nn[r]), sum[r]);
            }
            _ => return false,
        }
    }
    true
}

/// Composable zero-cost F1 unit sink chain:
/// `DictCountSink` -> `RangeCountSink` -> `KtabSink` -> `CubeSink` -> row scan fallback.
#[derive(Debug, Default)]
pub struct F1UnitSinkChain {
    pub dict_count: DictCountSink,
    pub range_count: RangeCountSink,
    pub ktab: KtabSink,
    pub cube: CubeSink,
}

impl F1UnitSinkChain {
    pub fn new() -> Self {
        Self::default()
    }

    /// Executes `query` over `src`, routing each candidate unit through the sink chain and
    /// falling back to exact row-by-row evaluation for non-exact / write-buffer / complex units.
    pub fn execute<H: Host>(
        &mut self,
        src: &mut F1ColSource<'_, H>,
        query: &F1AggQuery,
        cache: &F1SegmentPreaggCache,
    ) -> Result<F1AggResult, SiftError> {
        src.begin(&query.preds, 0, u32::MAX)?;
        let mut out = F1AggResult::default();

        while let Some(unit) = src.next_unit()? {
            if self.dict_count.offer(src, &unit, query, cache, &mut out)?
                || self.range_count.offer(src, &unit, query, cache, &mut out)?
                || self.ktab.offer(src, &unit, query, cache, &mut out)?
                || self.cube.offer(src, &unit, query, cache, &mut out)?
            {
                continue;
            }
            // Fallback: decode live rows, filter predicates, and fold directly.
            out.stats.fallback_units += 1;
            let mut sel = src.sel_all(&unit)?;
            if !src.filter(&unit, &query.preds, &mut sel)? {
                continue;
            }
            let grp_vec = match query.group_col {
                Some(gc) => Some(src.read_col(&unit, gc, Some(&sel))?),
                None => None,
            };
            let meas_vec = match query.agg {
                F1AggKind::CountStar => None,
                F1AggKind::CountCol(c)
                | F1AggKind::SumInt(c)
                | F1AggKind::MinInt(c)
                | F1AggKind::MaxInt(c)
                | F1AggKind::SumFloat(c) => Some(src.read_col(&unit, c, Some(&sel))?),
            };
            for i in 0..sel.count as usize {
                let gkey = match &grp_vec {
                    None => None,
                    Some(gv) if gv.is_null(i) => None,
                    Some(gv) => match gv.store {
                        ColStore::Int => Some(gv.ints[i]),
                        ColStore::Str => Some(i64::from(gv.codes[i])),
                        ColStore::F4 | ColStore::F8 => Some(sift_col_api::f8_to_key(gv.floats[i])),
                        ColStore::Var => None,
                    },
                };
                let st = out.groups.entry(gkey).or_default();
                match (query.agg, &meas_vec) {
                    (F1AggKind::CountStar, _) => st.add_count(1),
                    (F1AggKind::CountCol(_), Some(mv)) => {
                        if !mv.is_null(i) {
                            st.add_count(1);
                        }
                    }
                    (
                        F1AggKind::SumInt(_) | F1AggKind::MinInt(_) | F1AggKind::MaxInt(_),
                        Some(mv),
                    ) => {
                        if !mv.is_null(i) {
                            let v = mv.ints[i];
                            st.add_int(1, i128::from(v), Some(v), Some(v));
                        }
                    }
                    (F1AggKind::SumFloat(_), Some(mv)) if !mv.is_null(i) => {
                        st.add_float(1, mv.floats[i]);
                    }
                    _ => {}
                }
            }
        }
        Ok(out)
    }
}
