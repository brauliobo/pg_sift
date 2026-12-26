//! C-ABI data shared by aggregate execution and `sift-ffi` (plan join series).

use crate::shared::exec_abi_vec::CSiftVec;

/// C-ABI mirror of `SiftSeriesIn` (`src/agg/join/series.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSeriesIn {
    pub lo: *const CSiftVec,
    pub hi: *const CSiftVec,
    pub active: *const u64,
    pub n: u16,
    pub step: i64,
    pub min: i64,
    pub max: i64,
    pub left: bool,
}
