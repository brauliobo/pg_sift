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
    sift_col_heap_sbs, sift_col_set_bound, sift_col_super, sift_rs_col_sel_all,
    sift_rs_col_sel_alloc,
};
pub(crate) use crate::scan::source::ops::{sift_col_sel_count, sift_col_sel_idx};
pub(crate) use crate::scan::unit::seg::{sift_col_unit_stored, sift_rs_col_unit_allvisible};
pub(crate) use crate::scan::view_mem::sift_col_view_size;
#[inline]
pub unsafe fn col_vet_try(
    cu: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut dummy = false;
    unsafe { crate::scan::filter::sift_rs_col_vet(cu, sel, &mut dummy, err) }
}
#[derive(Debug)]
pub struct ColFilterTypesTryArgs<'a0, 'a1> {
    pub cu: *const SiftColUnitC,
    pub col: c_int,
    pub tagmask: u32,
    pub deftag: u8,
    pub astext: bool,
    pub sel: *mut SiftColSelC,
    pub known: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
#[inline]
pub unsafe fn col_filter_types_try(
    ColFilterTypesTryArgs {
        cu,
        col,
        tagmask,
        deftag,
        astext,
        sel,
        known,
        err,
    }: ColFilterTypesTryArgs<'_, '_>,
) -> SiftStatus {
    let mut dummy = false;
    unsafe {
        crate::scan::filter::sift_rs_col_filter_types(
            crate::scan::filter::SiftRsColFilterTypesArgs {
                unit: cu,
                col,
                tagmask,
                deftag,
                mixed: astext,
                sel,
                known,
                out: &mut dummy,
                err,
            },
        )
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::guard::run_ffi(err, || {
            crate::seg::prune::sift_rs_cseg_prune(crate::seg::prune::SiftRsCsegPruneArgs {
                seg,
                col,
                tr: t,
                keep,
                ulo: from,
                uhi: to,
                setcut: core::ptr::null_mut(),
                sets: true,
            })
        });
        crate::seg::hooks::seg_direct_status(seg, st)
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
            crate::seg::zone_prune::sift_rs_cseg_zone(seg, col, u, z)
        });
        crate::seg::hooks::seg_direct_status(seg, st)
    }
}
#[inline]
pub unsafe fn cseg_run_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    u: u32,
    r: *mut SiftCRunC,
    at: &mut u64,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::guard::run_ffi(err, || {
            crate::seg::sets_exports::sift_rs_cseg_run(seg, col, u, r, at, out)
        });
        crate::seg::hooks::seg_direct_status(seg, st)
    }
}
#[inline]
pub unsafe fn cseg_run_heads_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    at: u64,
    r: &SiftCRunC,
    e: *mut SiftCHeadEntC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::guard::run_ffi(err, || {
            crate::seg::sets_exports::sift_rs_cseg_run_heads(seg, at, r, e)
        });
        crate::seg::hooks::seg_direct_status(seg, st)
    }
}
pub(crate) use crate::scan::read::ops::{
    SiftRsColUnitFilterInlineTextArgs, sift_rs_col_lane_n, sift_rs_col_row_tids,
    sift_rs_col_unit_dict_match, sift_rs_col_unit_filter_inline_text,
};
pub(crate) use crate::scan::source::ops::{
    SiftRsColBeginZonesArgs, SiftRsColOpenArgs, sift_rs_col_begin_zones, sift_rs_col_close,
    sift_rs_col_next, sift_rs_col_open,
};
pub(crate) use crate::scan::unit::seg::{
    SiftRsColUnitSegRangeArgs, sift_rs_col_unit_seg_count, sift_rs_col_unit_seg_elems,
    sift_rs_col_unit_seg_ktab, sift_rs_col_unit_seg_range,
};
