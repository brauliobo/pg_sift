use super::*;
pub(crate) use crate::core::wide::{sift_col_numimg_digits, sift_col_numimg_to_text};
pub(crate) use crate::pagg::unit::sift_rs_col_unit_except;
pub use crate::pagg::unit::{
    col_unit_src_presence, sift_rs_col_unit_agg, sift_rs_col_unit_hist, sift_rs_col_unit_hll,
    sift_rs_col_unit_keeps_except, sift_rs_col_unit_rollup,
};
pub(crate) use crate::scan::filter::sift_rs_col_filter_tids;
pub(crate) use crate::scan::point_scope::sift_rs_col_point_narrow;
pub(crate) use crate::scan::read::ops::{
    sift_col_unit_lazy_dict, sift_rs_col_read, sift_rs_col_read_idx, sift_rs_col_read_lane,
};
pub(crate) use crate::scan::source::ops::{
    sift_col_heap_sbs, sift_col_set_bound, sift_col_super, sift_rs_col_sel_all, sift_rs_col_sel_alloc,
};
pub(crate) use crate::scan::source::ops::{sift_col_sel_count, sift_col_sel_idx};
pub(crate) use crate::scan::unit::seg::{sift_col_unit_stored, sift_rs_col_unit_allvisible};
pub(crate) use crate::scan::view_mem::sift_col_view_size;
use crate::seg::hooks::seg_checked;
use crate::seg::segment::Segment;
use crate::seg::sets::unit_run;
use crate::seg::sets_exports::{read_run_heads, run_head_count};
use sift_pg_base::guard::opt_slice_mut;
#[inline]
pub unsafe fn col_vet_try(cu: *const SiftColUnitC, sel: *mut SiftColSelC, err: &mut SiftErrBuf) -> SiftStatus {
    let mut dummy = false;
    unsafe { crate::scan::filter::sift_rs_col_vet(cu, sel, &mut dummy, err) }
}
#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn col_filter_types_try(
    cu: *const SiftColUnitC,
    col: c_int,
    tagmask: u32,
    deftag: u8,
    astext: bool,
    sel: *mut SiftColSelC,
    known: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut dummy = false;
    unsafe {
        crate::scan::filter::sift_rs_col_filter_types(cu, col, tagmask, deftag, astext, sel, known, &mut dummy, err)
    }
}
pub(crate) use crate::scan::filter::{sift_rs_col_filter, sift_rs_col_filter_lane};
pub(crate) use crate::scan::read::ops::sift_rs_col_group_offsets;
pub(crate) use crate::scan::unit::seg::sift_rs_col_zone;
pub(crate) use crate::wbuf::core_wbuf::sift_rs_cwbuf_invalidate_plans;
#[inline]
pub unsafe fn cseg_prune_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    t: &SiftCTestC,
    keep: *mut u64,
    from: u32,
    to: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = crate::seg::segment::Segment::from_raw(seg);
        let words = (to.min(s.nsb) as usize).div_ceil(64);
        crate::seg::hooks::seg_checked(s, |s| {
            crate::seg::prune::prune_units(
                s,
                col,
                t,
                sift_pg_base::guard::opt_slice_mut(keep, words),
                from..to,
                &mut [],
                true,
            )
        })
    }
}
#[inline]
pub unsafe fn cseg_zone_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    u: u32,
    z: *mut SiftCZoneC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::guard::run_ffi(err, || {
            *z = crate::seg::zone_prune::leaf_zone(crate::seg::segment::Segment::from_raw(seg), col, u)?;
            Ok(())
        });
        crate::seg::hooks::seg_direct_status(seg, st)
    }
}
/// The sorted run of leaf `col` in unit `u`, and where it is in the stream.
#[inline]
pub(crate) unsafe fn cseg_run_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    u: u32,
) -> Result<Option<(SiftCRunC, u64)>, sift_host::SiftError> {
    seg_checked(unsafe { Segment::from_raw(seg) }, |seg| unit_run(seg, col, u))
}
/// Reads the heads of a run to `e`, which has room for all.
#[inline]
pub(crate) unsafe fn cseg_run_heads_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    at: u64,
    run: &SiftCRunC,
    e: *mut SiftCHeadEntC,
) -> Result<(), sift_host::SiftError> {
    let (seg, heads) = unsafe { (Segment::from_raw(seg), opt_slice_mut(e, run_head_count(run))) };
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
