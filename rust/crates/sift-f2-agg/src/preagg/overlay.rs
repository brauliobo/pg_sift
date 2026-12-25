//! Stored + live L0 pre-aggregate overlay & cell patching
//! (`src/col/f2/agg/{preagg_stored.c,preagg_live.c,preagg_patch.c}`).
//!
//! Combines immutable committed `PAG2` cells with uncommitted L0 additions and
//! MVCC deletion retractions via `sift_f2_preagg::{merge_cell, subtract_cell}`.

use std::collections::BTreeMap;

use sift_f2_preagg::{PreaggCell, PreaggCubeDesc, merge_cell, subtract_cell};

/// Result of applying live L0 additions and MVCC deletions over committed cells.
#[derive(Clone, Debug, Default)]
pub struct PreaggOverlayResult {
    pub cells: Vec<PreaggCell>,
    /// True if any deletion failed exact cell subtraction (e.g. float/extrema ambiguity),
    /// signalling the caller to fall back to raw granule scan for the affected granule.
    pub needs_raw_fallback: bool,
    pub cells_added: u64,
    pub cells_subtracted: u64,
    pub cells_dropped_empty: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct CellKey {
    null_mask: u16,
    dims: Vec<i64>,
}

fn cell_key(cd: &PreaggCubeDesc, cell: &PreaggCell) -> CellKey {
    let nd = usize::from(cd.ndims);
    let mut dims = Vec::with_capacity(nd);
    for d in 0..nd {
        if ((cell.hdr.dim_null_mask >> d) & 1) != 0 {
            dims.push(0);
        } else {
            dims.push(cell.hdr.keys[d]);
        }
    }
    CellKey {
        null_mask: cell.hdr.dim_null_mask,
        dims,
    }
}

/// Applies uncommitted `live_adds` and MVCC `live_deletes` onto `committed` cells.
///
/// Deletions are subtracted via `sift_f2_preagg::subtract_cell`; cells whose `row_count`
/// drops to zero are pruned. If a deletion targets a missing cell or triggers an
/// ambiguous extremum retraction, `needs_raw_fallback` is set to `true`.
pub fn apply_live_preagg_overlay(
    cd: &PreaggCubeDesc,
    committed: &[PreaggCell],
    live_adds: &[PreaggCell],
    live_deletes: &[PreaggCell],
) -> PreaggOverlayResult {
    let mut map: BTreeMap<CellKey, PreaggCell> = BTreeMap::new();
    let mut out = PreaggOverlayResult::default();

    for c in committed {
        let k = cell_key(cd, c);
        map.entry(k)
            .and_modify(|dst| {
                merge_cell(cd, dst, c);
            })
            .or_insert_with(|| c.clone());
    }

    for add in live_adds {
        let k = cell_key(cd, add);
        map.entry(k)
            .and_modify(|dst| {
                merge_cell(cd, dst, add);
            })
            .or_insert_with(|| add.clone());
        out.cells_added += 1;
    }

    for del in live_deletes {
        let k = cell_key(cd, del);
        let Some(target) = map.get_mut(&k) else {
            out.needs_raw_fallback = true;
            continue;
        };
        if !subtract_cell(cd, target, del) {
            out.needs_raw_fallback = true;
            continue;
        }
        out.cells_subtracted += 1;
        if target.hdr.row_count == 0 {
            map.remove(&k);
            out.cells_dropped_empty += 1;
        }
    }

    out.cells = map.into_values().collect();
    out
}
