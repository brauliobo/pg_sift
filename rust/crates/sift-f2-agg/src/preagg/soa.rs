//! PAG2 v8/v9 SoA cell folding, `SIFT_PCUBE_ELEM_ENUM` filtering, and 5-bin +
//! overflow bin folding (`src/col/f2/agg/{preagg_soa.c,preagg_cells.c,preagg_elem.c}`).

use sift_agg_group::{AggCallSpec, AggGroup, AggKind, CellBatch, GroupAggState};
use sift_f2_preagg::wire::{
    SIFT_PAG_ENUM_SLOTS, SIFT_PAG_NBINS, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN,
    SIFT_PM_IS_FLOAT,
};
use sift_f2_preagg::{
    DimKind, MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggMeasure, PreaggSoaGran,
};
use sift_host::{Host, SiftError};
use sift_vec::{
    AggAcc, AvgAcc, BatchSel, BitMask2048, ColData, ColVec, FloatSumAcc, MinMaxAcc, MinMaxVal,
    NanOp, VEC_LEN, Validity,
};

/// Mapping of one query aggregate to a pre-aggregate cube measure, bin mask, or enum slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreaggAggSource {
    /// `COUNT(*)` from cell `row_count` (or `fact_count` when `per_fact`).
    RowCount { per_fact: bool },
    /// Standard measure index `m` (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`).
    Measure { meas_idx: usize, per_fact: bool },
    /// 5-bin + overflow (`bit 5`) count from `PreaggBins` (`two_bin_count_sum`).
    BinMask { bin_mask: u8, per_fact: bool },
    /// `SIFT_PCUBE_ELEM_ENUM` count matching `enum_hash` (or non-null count if `nonnull_only`).
    ElemEnum { enum_hash: u64, nonnull_only: bool },
}

/// Specification mapping a cube's dimensions and measures into an [`AggGroup`].
#[derive(Clone, Debug)]
pub struct PreaggFoldPlan {
    /// Cube dimension index for each query `GROUP BY` key (in `GroupSpec.keys` order).
    pub key_dims: Vec<usize>,
    /// Source of each query aggregate (in `GroupSpec.aggs` order).
    pub agg_sources: Vec<PreaggAggSource>,
    /// Optional predicate mask over `PreaggSoaGran` / `&[PreaggCell]` rows.
    pub enum_filter_hash: Option<u64>,
}

/// Statistics from folding pre-aggregate cells.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PreaggFoldStats {
    pub cells_seen: u64,
    pub cells_folded: u64,
    pub batches_merged: u64,
}

/// Sums bin counts selected by `mask` (`bits 0..5` = bins `0..5`, `bit 5` = overflow `total - sum(bins)`).
#[inline]
pub fn preagg_bin_count_sum(bins: &PreaggBins, mask: u8, total_count: u64) -> u64 {
    let mut sum = 0u64;
    let mut tot = 0u64;
    for b in 0..SIFT_PAG_NBINS {
        let bn = u64::from(bins.n[b]);
        tot = tot.saturating_add(bn);
        if ((mask >> b) & 1) != 0 {
            sum = sum.saturating_add(bn);
        }
    }
    if (mask & (1u8 << SIFT_PAG_NBINS)) != 0 {
        sum = sum.saturating_add(total_count.saturating_sub(tot));
    }
    sum
}

/// Looks up the count for `enum_hash` inside a `SIFT_PCUBE_ELEM_ENUM` cell.
#[inline]
pub fn preagg_enum_count(
    cd: &PreaggCubeDesc,
    cell: &PreaggCell,
    enum_hash: u64,
    nonnull_only: bool,
) -> u64 {
    if (cd.flags & SIFT_PCUBE_ELEM_ENUM) == 0 || enum_hash == 0 {
        return 0;
    }
    let Some(ee) = cell.fact_enum else {
        return 0;
    };
    for i in 0..SIFT_PAG_ENUM_SLOTS {
        if ee.hash[i] == enum_hash {
            if nonnull_only && (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
                return u64::from(cell.fact_enum_nn.map_or(ee.cnt[i], |nn| nn[i]));
            }
            return u64::from(ee.cnt[i]);
        }
    }
    0
}

/// Converts a single [`PreaggMeasure`] into a [`GroupAggState`] matching `spec`.
pub fn measure_to_group_state(
    spec: &AggCallSpec,
    pm: &PreaggMeasure,
    mk: MeasKind,
) -> Result<GroupAggState, SiftError> {
    let mut st = GroupAggState::new(spec, 0, 0)?;
    let nn = pm.count_nonnull;
    if nn == 0 {
        return Ok(st);
    }
    let is_float = mk.is_float() || (pm.flags & SIFT_PM_IS_FLOAT) != 0;
    let fsum = pm.sum_hi_f() + pm.sum_lo_f();

    match spec.kind {
        AggKind::Count | AggKind::CountStar => {
            st = GroupAggState::Acc(AggAcc::Count {
                count: nn as i64,
                nan_count: 0,
            });
        }
        AggKind::CountRows => {
            st = GroupAggState::CountRows(nn as i64);
        }
        AggKind::Sum => {
            if is_float || spec.arg_type == sift_vec::VecTag::F64 {
                let mut fs =
                    FloatSumAcc::new(spec.float_mode, NanOp::for_agg(false, spec.is_float4));
                fs.add(fsum)?;
                fs.count = nn as i64;
                st = GroupAggState::Acc(AggAcc::SumF64(fs));
            } else if spec.arg_type == sift_vec::VecTag::Num128 {
                st = GroupAggState::Acc(AggAcc::SumI128 {
                    count: nn as i64,
                    sum: pm.sum_i128(),
                    nan_count: 0,
                });
            } else {
                st = GroupAggState::Acc(AggAcc::SumI64 {
                    count: nn as i64,
                    sum: pm.sum_i128(),
                    nan_count: 0,
                });
            }
        }
        AggKind::Avg => {
            if is_float {
                let mut fs =
                    FloatSumAcc::new(spec.float_mode, NanOp::for_agg(true, spec.is_float4));
                fs.add(fsum)?;
                fs.count = nn as i64;
                st = GroupAggState::Acc(AggAcc::Avg(AvgAcc::F64(fs)));
            } else {
                st = GroupAggState::Acc(AggAcc::Avg(AvgAcc::Int {
                    count: nn as i64,
                    sum: pm.sum_i128(),
                    nan_count: 0,
                }));
            }
        }
        k @ (AggKind::Min | AggKind::Max) => {
            let is_min = k == AggKind::Min;
            let mm = MinMaxAcc {
                is_min,
                count: nn as i64,
                nan_count: 0,
                val: Some(if is_float {
                    MinMaxVal::F64(if is_min { pm.min_f() } else { pm.max_f() })
                } else {
                    MinMaxVal::I64(if is_min { pm.min_i() } else { pm.max_i() })
                }),
            };
            st = GroupAggState::Acc(if is_min {
                AggAcc::Min(mm)
            } else {
                AggAcc::Max(mm)
            });
        }
        _ => {}
    }
    Ok(st)
}

/// Folds a columnar PAG2 v8/v9 [`PreaggSoaGran`] directly into `group` in `<= 2048`-cell
/// chunks via [`AggGroup::merge_cells`].
pub fn fold_soa_granule<H: Host>(
    host: &H,
    cd: &PreaggCubeDesc,
    soa: &PreaggSoaGran,
    plan: &PreaggFoldPlan,
    group: &mut AggGroup,
) -> Result<PreaggFoldStats, SiftError> {
    let mut stats = PreaggFoldStats {
        cells_seen: soa.ncells as u64,
        ..PreaggFoldStats::default()
    };
    if soa.ncells == 0 {
        return Ok(stats);
    }

    let aggs = group.spec().aggs.clone();
    let mut off = 0usize;
    while off < soa.ncells {
        let len = (soa.ncells - off).min(VEC_LEN);

        // Build owned key slices + validity masks for this batch.
        let mut i64_bufs: Vec<Vec<i64>> = Vec::with_capacity(plan.key_dims.len());
        let mut val_masks: Vec<Option<BitMask2048>> = Vec::with_capacity(plan.key_dims.len());
        for &d in &plan.key_dims {
            let dk = cd.dim_kind_at(d).unwrap_or(DimKind::Int64);
            let mut vals = Vec::with_capacity(len);
            let mut vm = BitMask2048::ZERO;
            let mut has_null = false;
            for r in 0..len {
                let c = off + r;
                let is_null = soa
                    .dim_null_mask
                    .as_ref()
                    .is_some_and(|m| ((m[c] >> d) & 1) != 0);
                if is_null {
                    vals.push(0);
                    has_null = true;
                } else {
                    let v = if dk.is_dict() {
                        i64::from(soa.dim_u32[d][c])
                    } else {
                        soa.dim_i64[d][c]
                    };
                    vals.push(v);
                    vm.set(r);
                }
            }
            i64_bufs.push(vals);
            val_masks.push(has_null.then_some(vm));
        }

        let mut cell_states: Vec<Vec<GroupAggState>> = Vec::with_capacity(len);
        for r in 0..len {
            let c = off + r;
            let mut row_states = Vec::with_capacity(aggs.len());
            for (ai, a) in aggs.iter().enumerate() {
                let st = match plan.agg_sources[ai] {
                    PreaggAggSource::RowCount { .. } => GroupAggState::Acc(AggAcc::Count {
                        count: soa.row_count[c] as i64,
                        nan_count: 0,
                    }),
                    PreaggAggSource::Measure { meas_idx, .. } => {
                        let mk = cd.meas_kind_at(meas_idx).unwrap_or(MeasKind::Int64);
                        measure_to_group_state(a, &soa.meas[meas_idx][c], mk)?
                    }
                    PreaggAggSource::BinMask { .. } | PreaggAggSource::ElemEnum { .. } => {
                        GroupAggState::new(a, 0, 0)?
                    }
                };
                row_states.push(st);
            }
            cell_states.push(row_states);
        }

        let key_cols = build_i64_key_cols(&i64_bufs, &val_masks, len);

        let cb = CellBatch {
            sel: BatchSel::all(len as u16),
            cell_states,
        };
        group.merge_cells(host, &key_cols, &cb)?;
        stats.cells_folded += len as u64;
        stats.batches_merged += 1;
        off += len;
    }

    Ok(stats)
}

pub(crate) fn build_i64_key_cols<'a>(
    i64_bufs: &'a [Vec<i64>],
    val_masks: &'a [Option<BitMask2048>],
    len: usize,
) -> Vec<ColVec<'a>> {
    i64_bufs
        .iter()
        .zip(val_masks.iter())
        .map(|(vals, vm)| {
            let valid = match vm {
                Some(m) => Validity::Bitmap(&m.words),
                None => Validity::AllValid,
            };
            ColVec::new(ColData::I64(vals.as_slice()), valid, len as u16)
        })
        .collect()
}

/// Folds AoS [`PreaggCell`] slices (including `PreaggBins`, `SIFT_PCUBE_ELEM_ENUM`,
/// and `per_fact` measures) into `group`.
pub fn fold_preagg_cells<H: Host>(
    host: &H,
    cd: &PreaggCubeDesc,
    cells: &[PreaggCell],
    plan: &PreaggFoldPlan,
    group: &mut AggGroup,
) -> Result<PreaggFoldStats, SiftError> {
    let mut stats = PreaggFoldStats {
        cells_seen: cells.len() as u64,
        ..PreaggFoldStats::default()
    };
    if cells.is_empty() {
        return Ok(stats);
    }

    let aggs = group.spec().aggs.clone();
    let mut off = 0usize;
    while off < cells.len() {
        let len = (cells.len() - off).min(VEC_LEN);

        let mut i64_bufs: Vec<Vec<i64>> = Vec::with_capacity(plan.key_dims.len());
        let mut val_masks: Vec<Option<BitMask2048>> = Vec::with_capacity(plan.key_dims.len());
        for &d in &plan.key_dims {
            let mut vals = Vec::with_capacity(len);
            let mut vm = BitMask2048::ZERO;
            let mut has_null = false;
            for r in 0..len {
                let cell = &cells[off + r];
                if ((cell.hdr.dim_null_mask >> d) & 1) != 0 {
                    vals.push(0);
                    has_null = true;
                } else {
                    vals.push(cell.hdr.keys[d]);
                    vm.set(r);
                }
            }
            i64_bufs.push(vals);
            val_masks.push(has_null.then_some(vm));
        }

        let mut sel_mask = BitMask2048::ZERO;
        let mut cell_states: Vec<Vec<GroupAggState>> = Vec::with_capacity(len);
        let mut kept = 0u64;

        for r in 0..len {
            let cell = &cells[off + r];
            let pass_enum = plan
                .enum_filter_hash
                .is_none_or(|h| preagg_enum_count(cd, cell, h, false) > 0);
            if pass_enum && cell.hdr.row_count > 0 {
                sel_mask.set(r);
                kept += 1;
            }
            let mut row_states = Vec::with_capacity(aggs.len());
            for (ai, a) in aggs.iter().enumerate() {
                row_states.push(cell_agg_state(cd, cell, a, plan.agg_sources[ai])?);
            }
            cell_states.push(row_states);
        }

        if kept > 0 {
            let key_cols = build_i64_key_cols(&i64_bufs, &val_masks, len);
            let cb = CellBatch {
                sel: BatchSel::from_mask(sel_mask, len as u16),
                cell_states,
            };
            group.merge_cells(host, &key_cols, &cb)?;
            stats.cells_folded += kept;
            stats.batches_merged += 1;
        }
        off += len;
    }

    Ok(stats)
}

pub(crate) fn cell_agg_state(
    cd: &PreaggCubeDesc,
    cell: &PreaggCell,
    a: &AggCallSpec,
    source: PreaggAggSource,
) -> Result<GroupAggState, SiftError> {
    let count_state = |cnt: u64| {
        GroupAggState::Acc(AggAcc::Count {
            count: cnt as i64,
            nan_count: 0,
        })
    };
    match source {
        PreaggAggSource::RowCount { per_fact } => Ok(count_state(if per_fact {
            cell.fact_count
        } else {
            cell.hdr.row_count
        })),
        PreaggAggSource::Measure { meas_idx, per_fact } => {
            let mk = cd.meas_kind_at(meas_idx).unwrap_or(MeasKind::Int64);
            let pm = if per_fact {
                &cell.fact_measures[meas_idx]
            } else {
                &cell.measures[meas_idx]
            };
            measure_to_group_state(a, pm, mk)
        }
        PreaggAggSource::BinMask { bin_mask, per_fact } => {
            let (bins, tot) = if per_fact {
                (cell.fact_bins.unwrap_or_default(), cell.fact_count)
            } else {
                (cell.bins.unwrap_or_default(), cell.hdr.row_count)
            };
            Ok(count_state(preagg_bin_count_sum(&bins, bin_mask, tot)))
        }
        PreaggAggSource::ElemEnum {
            enum_hash,
            nonnull_only,
        } => Ok(count_state(preagg_enum_count(
            cd,
            cell,
            enum_hash,
            nonnull_only,
        ))),
    }
}
