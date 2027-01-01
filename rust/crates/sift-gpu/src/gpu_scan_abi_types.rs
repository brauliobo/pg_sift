//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-exec` (`#![forbid(unsafe_code)]`).

use crate::scan_plan::GpuTopnCand;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftGpuCand {
    pub key: i64,
    pub isnull: bool,
    pub part_id: u32,
    pub part_gen: u64,
    pub granule: u32,
    pub row: u32,
}

impl From<GpuTopnCand> for CSiftGpuCand {
    fn from(row: GpuTopnCand) -> Self {
        let GpuTopnCand { key, isnull, part_id, part_gen, granule, row } = row;
        Self { key, isnull, part_id, part_gen, granule, row }
    }
}
