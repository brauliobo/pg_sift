//! C-ABI data shared by aggregate execution and `sift-ffi` (exec).

use crate::shared::exec_consts::SIFT_AMEM_COUNT;

/// C-ABI mirror of `SiftAggBudget` (`src/agg/budget.h`, size 120).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggBudget {
    pub total: u64,
    pub reserved: u64,
    pub peak_total: u64,
    pub comp_cur: [u64; SIFT_AMEM_COUNT],
    pub comp_peak: [u64; SIFT_AMEM_COUNT],
}
