pub(crate) mod cells_map;
pub(crate) mod cost_unit;
pub(crate) mod elem_soa;
pub(crate) mod flt_cells;
pub mod map_context;
pub(crate) mod preagg_metadata;
pub(crate) mod preagg_planning;
pub(crate) mod projection_sort;
pub(crate) mod scan_execution;
pub(crate) mod scan_filters;
pub(crate) mod scope_scan;
pub(crate) mod two_level_expressions;
pub(crate) mod two_level_plan_state;
pub(crate) mod two_level_storage;
pub(crate) mod zone_and_topn;
pub use map_context as map_a;
pub(crate) mod granule_filter;
pub(crate) mod map_candidates;
pub(crate) mod map_expressions;
pub(crate) mod scan_granules;
pub(crate) mod stats_syn;
pub(crate) mod stats_vis;
pub(crate) use cells_map::*;
pub(crate) use cost_unit::*;
pub(crate) use elem_soa::*;
pub(crate) use flt_cells::*;
pub(crate) use map_candidates::*;
pub(crate) use map_context::*;
pub(crate) use map_expressions::*;
pub(crate) use preagg_metadata::*;
pub(crate) use preagg_planning::*;
pub(crate) use projection_sort::*;
pub(crate) use scan_execution::*;
pub(crate) use scan_filters::*;
pub(crate) use scan_granules::*;
pub(crate) use stats_syn::*;
pub(crate) use stats_vis::*;
pub(crate) use two_level_expressions::*;
pub(crate) use two_level_plan_state::*;
pub(crate) use two_level_storage::*;
pub(crate) use zone_and_topn::*;
#[inline]
pub(super) fn ok_opt<T>(res: (sift_abi::SiftStatus, T)) -> Option<T> {
    (res.0 == sift_abi::SiftStatus::Ok).then_some(res.1)
}
unsafe fn store_expression_result(
    status: sift_abi::SiftStatus,
    output: *mut core::ffi::c_void,
    expression: *mut core::ffi::c_void,
    flag: bool,
) -> bool {
    if status != sift_abi::SiftStatus::Ok {
        return false;
    }
    unsafe { *output.cast::<*mut core::ffi::c_void>() = expression };
    flag
}
