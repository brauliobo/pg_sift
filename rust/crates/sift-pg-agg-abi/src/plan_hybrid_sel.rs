//! C-ABI data shared by the aggregate planner and `sift-ffi` (plan hybrid sel).

use sift_cost::SIFT_GSEL_SPARSE_MAX;

/// Layout-compatible `SiftGranuleSel` matching `src/agg/hybrid/hybrid.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftGranuleSelC {
    pub kind: u32,
    pub nrows: u32,
    pub nselected: u32,
    pub nexcluded: u32,
    pub snapshot_exact: bool,
    pub scope_covered: bool,
    pub pred_covered: bool,
    pub text_covered: bool,
    pub derived_covered: bool,
    pub offsets: [u16; SIFT_GSEL_SPARSE_MAX],
}
