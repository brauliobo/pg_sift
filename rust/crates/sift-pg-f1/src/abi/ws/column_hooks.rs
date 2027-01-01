use super::*;
pub(crate) use crate::core::wide::sift_col_numimg_to_text;
pub use crate::pagg::unit::{
    col_unit_src_presence, sift_rs_col_unit_agg, sift_rs_col_unit_hist, sift_rs_col_unit_keeps_except,
    sift_rs_col_unit_rollup,
};
pub(crate) use crate::pagg::unit::{sift_rs_col_unit_except, sift_rs_col_unit_hll};
pub(crate) use crate::scan::filter::sift_rs_col_filter_tids;
pub(crate) use crate::scan::point_scope::sift_rs_col_point_narrow;
pub(crate) use crate::scan::read::ops::{
    sift_col_unit_lazy_dict, sift_rs_col_read, sift_rs_col_read_idx, sift_rs_col_read_lane,
};
pub(crate) use crate::scan::source::ops::{sift_col_heap_sbs, sift_col_set_bound, sift_col_super, sift_rs_col_sel_all};
pub(crate) use crate::scan::source::ops::{sift_col_sel_count, sift_col_sel_idx};
pub(crate) use crate::scan::source::sift_rs_col_sel_alloc;
pub(crate) use crate::scan::unit::seg::{sift_col_unit_stored, sift_rs_col_unit_allvisible};
pub(crate) use crate::scan::view_mem::sift_col_view_size;
use crate::seg::hooks::seg_checked;
use crate::seg::segment::Segment;
use crate::seg::sets::unit_run;
use crate::seg::sets_exports::{read_run_heads, run_head_count};

pub(crate) use crate::scan::filter::{sift_rs_col_filter, sift_rs_col_filter_lane};
pub(crate) use crate::scan::read::ops::sift_rs_col_group_offsets;
pub(crate) use crate::scan::unit::seg::sift_rs_col_zone;
pub(crate) use crate::wbuf::core_wbuf::sift_rs_cwbuf_invalidate_plans;
/// The zone of leaf `col` in unit `u`.
#[inline]
pub(crate) fn cseg_zone(seg: Segment<'_>, col: c_int, u: u32) -> Result<SiftCZoneC, sift_host::SiftError> {
    seg_checked(seg, |seg| crate::seg::zone_prune::leaf_zone(seg, col, u))
}
/// The sorted run of leaf `col` in unit `u`, and where it is in the stream.
#[inline]
pub(crate) unsafe fn cseg_run_try(
    seg: &sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    u: u32,
) -> Result<Option<(SiftCRunC, u64)>, sift_host::SiftError> {
    seg_checked(unsafe { Segment::from_ref(&*seg) }, |seg| unit_run(seg, col, u))
}
/// Reads the heads of a run to `e`, which has room for all.
#[inline]
pub(crate) unsafe fn cseg_run_heads_try(
    seg: &sift_pg_col::host::types::SiftColSegmentC,
    at: u64,
    run: &SiftCRunC,
    e: &mut [SiftCHeadEntC],
) -> Result<(), sift_host::SiftError> {
    let seg = unsafe { Segment::from_ref(&*seg) };
    let heads = &mut e[..run_head_count(run)];
    seg_checked(seg, |seg| read_run_heads(seg, at, run, heads))
}
pub(crate) use crate::scan::read::ops::{
    sift_rs_col_lane_n, sift_rs_col_row_tids, sift_rs_col_unit_dict_match, sift_rs_col_unit_filter_inline_text,
};
pub(crate) use crate::scan::source::ops::{
    SiftRsColBeginZonesArgs, SiftRsColOpenArgs, sift_rs_col_begin_zones, sift_rs_col_close, sift_rs_col_next,
    sift_rs_col_open,
};
pub(crate) use crate::scan::unit::seg::{
    sift_rs_col_unit_seg_count, sift_rs_col_unit_seg_elems, sift_rs_col_unit_seg_ktab, sift_rs_col_unit_seg_range,
};
