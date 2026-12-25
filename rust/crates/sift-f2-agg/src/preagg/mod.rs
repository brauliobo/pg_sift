//! Format 2 Pre-Aggregate Execution Engine (`src/col/f2/agg/preagg*.c`).
//!
//! Covers PAG2 v8/v9 SoA cell folding, `SIFT_PCUBE_ELEM_ENUM` & bin folding,
//! zone-map projected block reads (`PreaggReadSpec`), and stored + live L0 overlay.

pub mod core_bind;
pub mod cost_model;
pub mod live_engine;
pub mod meas_acc;
pub mod overlay;
pub mod plan_live;
pub mod soa;
pub mod source_rank;

pub use meas_acc::{
    FloatMeasInput, IntMeasInput, MeasAccResult, SIFT_PM_HAS_NAN, SIFT_PM_HAS_NINF,
    SIFT_PM_HAS_NONNAN, SIFT_PM_HAS_PINF, SIFT_PM_SUM_NEG_ZERO, dim_key_meas_acc,
    float_sum_acc_decision, float_sum_overflowed, strview_pack_inline, try_float_meas_acc,
    try_int_meas_acc, uuid_be_words,
};
pub use overlay::{PreaggOverlayResult, apply_live_preagg_overlay};
pub use soa::{
    PreaggAggSource, PreaggFoldPlan, PreaggFoldStats, fold_preagg_cells, fold_soa_granule,
    measure_to_group_state, preagg_bin_count_sum, preagg_enum_count,
};

use sift_agg_group::AggGroup;
use sift_f2_preagg::{PreaggGranCells, PreaggPartReader, PreaggPartSource, PreaggReadSpec};
use sift_host::{Host, SiftError};

/// Reads and folds all granules of `cube_idx` from a `PAG2` v2..v9 [`PreaggPartReader`]
/// using `read_spec` for v8/v9 SoA column projection and zone/Bloom block pruning.
pub fn run_preagg_part<H: Host, S: PreaggPartSource>(
    host: &H,
    reader: &mut PreaggPartReader<S>,
    cube_idx: usize,
    read_spec: Option<&PreaggReadSpec>,
    plan: &PreaggFoldPlan,
    group: &mut AggGroup,
) -> Result<PreaggFoldStats, SiftError> {
    let cd = *reader
        .cubes()
        .get(cube_idx)
        .ok_or_else(|| SiftError::InvalidParam {
            msg: format!("preagg cube index {cube_idx} out of range"),
        })?;
    let ngran = reader.hdr().ngranules;
    let mut total = PreaggFoldStats::default();

    for g in 0..ngran {
        let gran = match read_spec {
            Some(spec) => reader.read_granule_projected(cube_idx, g, spec, true)?,
            None => reader.read_granule(cube_idx, g)?,
        };
        if gran.pruned_all || gran.cells.is_empty() {
            continue;
        }
        let st = match &gran.cells {
            PreaggGranCells::Empty => PreaggFoldStats::default(),
            PreaggGranCells::Soa(soa) => fold_soa_granule(host, &cd, soa, plan, group)?,
            PreaggGranCells::Owned(v) => fold_preagg_cells(host, &cd, v, plan, group)?,
            PreaggGranCells::Shared { slab, range } => {
                let slice = slab.cells().get(range.clone()).unwrap_or(&[]);
                fold_preagg_cells(host, &cd, slice, plan, group)?
            }
        };
        total.cells_seen += st.cells_seen;
        total.cells_folded += st.cells_folded;
        total.batches_merged += st.batches_merged;
    }
    Ok(total)
}
