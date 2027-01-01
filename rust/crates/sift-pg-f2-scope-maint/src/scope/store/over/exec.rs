use crate::f2::scope::store::over::core::to_span_bounds as to_span;
use crate::scope::store::caches::CSiftScopeSpan;
use sift_f2_scope_store::over_exec::{compute_live_dv_sig, slab_meas_null_code, slab_row_in_span, span_meets_scaled};
pub(crate) fn sift_rs_f2b_span_meets_scaled(span: CSiftScopeSpan, time_min: i64, time_max: i64, unit: i64) -> bool {
    span_meets_scaled(to_span(span), time_min, time_max, unit)
}
pub(crate) fn sift_rs_f2b_slab_meas_null(is_null: bool, has_tag: bool, tag: u8) -> u8 {
    slab_meas_null_code(is_null, has_tag.then_some(tag))
}
#[derive(Copy, Clone, Debug, Default)]
pub struct DvSigStampFfi {
    pub part_gen: u64,
    pub dv_gen: u64,
    pub lsn: u64,
    pub count: u64,
    pub pages: u32,
    pub pad: u32,
}
pub(crate) fn sift_rs_f2b_live_dv_sig(stamps: &[DvSigStampFfi]) -> u64 {
    let tuples: Vec<(u64, u64, u64, u64, u32)> =
        stamps.iter().map(|s| (s.part_gen, s.dv_gen, s.lsn, s.count, s.pages)).collect();
    compute_live_dv_sig(&tuples)
}
pub(crate) fn sift_rs_f2b_slab_row_in_span(
    span: CSiftScopeSpan,
    has_time_leaf: bool,
    time_isnull: bool,
    raw_time: i64,
    time_unit: i64,
) -> bool {
    slab_row_in_span(to_span(span), has_time_leaf, time_isnull, raw_time, time_unit)
}
