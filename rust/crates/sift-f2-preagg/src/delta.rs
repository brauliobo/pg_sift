//! Preagg delta subtraction (`src/col/f2/preagg/{merge_subtract.c,delta.c}`):
//! - Exact cell-level subtraction (`subtract_cell`) with integer extrema-count checks
//! - Section-level subtraction (`subtract_sections`) dropping empty cells and
//!   rejecting saturated distinct retractions (`SIFT_PDIST_SAT_TOUCHED`)
//! - Granule-level deleted-row retraction (`apply_row_deletes`) for int, float,
//!   bins, and distinct sets.

use crate::wire::{PreaggBins, PreaggCell, PreaggCubeDesc, PreaggMeasure, SIFT_PAG_NBINS};

fn subtract_bins(dst: &mut PreaggBins, src: &PreaggBins) -> bool {
    for b in 0..SIFT_PAG_NBINS {
        if dst.n[b] < src.n[b] {
            return false;
        }
        dst.n[b] -= src.n[b];
    }
    true
}

fn subtract_enum(cd: &PreaggCubeDesc, dst: &mut PreaggCell, src: &PreaggCell) -> bool {
    crate::merge::combine_enum_slots(cd, dst, src, false)
}

/// Subtracts `delta` cell from `target` cell (`sift_preagg_cell_subtract`).
/// Returns `false` if any count underflows, float measure cannot be subtracted
/// cell-to-cell, or an integer extremum count would become ambiguous.
pub fn subtract_cell(cd: &PreaggCubeDesc, target: &mut PreaggCell, delta: &PreaggCell) -> bool {
    let sub_u64 = |a: &mut u64, b: u64| {
        let Some(v) = a.checked_sub(b) else {
            return false;
        };
        *a = v;
        true
    };
    crate::merge::combine_cell_parts(
        cd,
        target,
        delta,
        sub_u64,
        PreaggMeasure::subtract_i64,
        subtract_bins,
        subtract_enum,
    )
}
