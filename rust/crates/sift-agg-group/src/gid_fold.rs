//! GID-mapped scatter folding (`gid_fold.rs`) and pre-aggregated cell batch
//! merging (`CellBatch`, `cells.rs`).
//!
//! Mirrors `src/agg/group/gid_fold.c` and `src/agg/group/cells.c`.

use sift_host::SiftError;
use sift_vec::{BatchSel, ColVec};

use crate::ext_aggs::{GroupAggState, TextArena};
use crate::filter::GroupFilterState;
use crate::spec::AggCallSpec;

/// Folds batch rows `sel[0..n]` mapped to group state indices `gids[0..n]` into
/// `group_states` (`group_gid_fold_slice` in `src/agg/group/gid_fold.c`).
///
/// Honors per-aggregate `FILTER` bitmaps in `filters`.
pub fn fold_gid_batch(
    agg_specs: &[AggCallSpec],
    cols: &[ColVec<'_>],
    sel: &[u16],
    gids: &[usize],
    group_states: &mut [Vec<GroupAggState>],
    filters: &GroupFilterState,
    text_arena: &mut TextArena,
) -> Result<(), SiftError> {
    let n = sel.len().min(gids.len());
    for (agg_idx, spec) in agg_specs.iter().enumerate() {
        if spec.kind.is_distinct() || matches!(spec.kind, crate::spec::AggKind::Grouping) {
            continue;
        }
        for k in 0..n {
            let row = usize::from(sel[k]);
            if !filters.row_passes(spec.filter_idx, row) {
                continue;
            }
            let gid = gids[k];
            group_states[gid][agg_idx].fold_row(spec, cols, row, text_arena)?;
        }
    }
    Ok(())
}

/// Pre-aggregated batch of partial group states (e.g. from Format 2 pre-aggregates
/// or a parallel worker stage) ready for [`crate::group::AggGroup::merge_cells`].
#[derive(Clone, Debug)]
pub struct CellBatch {
    /// One vector of `GroupAggState`s (length == `spec.aggs.len()`) per cell row.
    pub cell_states: Vec<Vec<GroupAggState>>,
    pub sel: BatchSel,
}

impl CellBatch {
    pub fn new(cell_states: Vec<Vec<GroupAggState>>) -> Self {
        let n = cell_states.len() as u16;
        Self {
            cell_states,
            sel: BatchSel::all(n),
        }
    }

    pub fn with_sel(cell_states: Vec<Vec<GroupAggState>>, sel: BatchSel) -> Self {
        Self { cell_states, sel }
    }
}
