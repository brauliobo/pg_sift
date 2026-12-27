use super::*;

pub use crate::pagg::unit::{
    col_unit_src_presence, sift_rs_col_unit_agg, sift_rs_col_unit_hist, sift_rs_col_unit_hll,
    sift_rs_col_unit_keeps_except, sift_rs_col_unit_rollup,
};

pub(crate) use crate::pagg::unit::sift_rs_col_unit_except;

pub(crate) use crate::core::wide::sift_col_numimg_digits;
pub(crate) use crate::core::wide::sift_col_numimg_to_text;
pub(crate) use crate::scan::source::ops::{sift_col_sel_count, sift_col_sel_idx};
pub(crate) use crate::scan::unit::seg::sift_col_unit_stored;
pub(crate) use crate::scan::view_mem::sift_col_view_size;

pub(crate) use crate::scan::read::ops::sift_col_unit_lazy_dict;
pub(crate) use crate::scan::source::ops::sift_col_heap_sbs;
pub(crate) use crate::scan::source::ops::sift_col_set_bound;
pub(crate) use crate::scan::source::ops::sift_col_super;

pub(crate) use crate::scan::filter::sift_rs_col_filter_tids;
pub(crate) use crate::scan::point_scope::sift_rs_col_point_narrow;
pub(crate) use crate::scan::read::ops::sift_rs_col_read;
pub(crate) use crate::scan::read::ops::sift_rs_col_read_idx;
pub(crate) use crate::scan::read::ops::sift_rs_col_read_lane;
pub(crate) use crate::scan::source::ops::sift_rs_col_sel_all;
pub(crate) use crate::scan::source::ops::sift_rs_col_sel_alloc;
pub(crate) use crate::scan::unit::seg::sift_rs_col_unit_allvisible;
/// # Safety
/// Caller upholds `sift_rs_col_vet` pointer contracts.
#[inline]
pub unsafe fn col_vet_try(
    cu: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut dummy = false;
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe { crate::scan::filter::sift_rs_col_vet(cu, sel, &mut dummy, err) }
}
/// # Safety
/// Caller upholds `sift_rs_col_filter_types` pointer contracts.
#[inline]
pub unsafe fn col_filter_types_try(
    cu: *const SiftColUnitC,
    col: c_int,
    tagmask: u32,
    deftag: u8,
    astext: bool,
    sel: *mut SiftColSelC,
    known: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut dummy = false;
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::scan::filter::sift_rs_col_filter_types(
            cu, col, tagmask, deftag, astext, sel, known, &mut dummy, err,
        )
    }
}
pub(crate) use crate::scan::filter::sift_rs_col_filter;
pub(crate) use crate::scan::filter::sift_rs_col_filter_lane;
pub(crate) use crate::scan::read::ops::sift_rs_col_group_offsets;
pub(crate) use crate::scan::unit::seg::sift_rs_col_zone;
pub(crate) use crate::wbuf::core_wbuf::sift_rs_cwbuf_invalidate_plans;
/// # Safety
/// Caller upholds `sift_rs_cseg_prune` pointer contracts.
#[inline]
pub unsafe fn cseg_prune_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    t: *const SiftCTestC,
    keep: *mut u64,
    from: u32,
    to: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust segment prune.
    unsafe {
        let st = sift_pg_base::guard::run_ffi(err, || {
            crate::seg::prune::sift_rs_cseg_prune(
                seg,
                col,
                t,
                keep,
                from,
                to,
                core::ptr::null_mut(),
                true,
            )
        });
        crate::seg::hooks::seg_direct_status(seg, st)
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_zone` pointer contracts.
#[inline]
pub unsafe fn cseg_zone_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    u: u32,
    z: *mut SiftCZoneC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust segment zone.
    unsafe {
        let st = sift_pg_base::guard::run_ffi(err, || {
            crate::seg::zone_prune::sift_rs_cseg_zone(seg, col, u, z)
        });
        crate::seg::hooks::seg_direct_status(seg, st)
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_run` pointer contracts.
#[inline]
pub unsafe fn cseg_run_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    u: u32,
    r: *mut SiftCRunC,
    at: &mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust segment run.
    unsafe {
        let st = sift_pg_base::guard::run_ffi(err, || {
            crate::seg::sets_exports::sift_rs_cseg_run(seg, col, u, r, at, out)
        });
        crate::seg::hooks::seg_direct_status(seg, st)
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_run_heads` pointer contracts.
#[inline]
pub unsafe fn cseg_run_heads_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    at: u64,
    r: *const SiftCRunC,
    e: *mut SiftCHeadEntC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust segment run heads.
    unsafe {
        let st = sift_pg_base::guard::run_ffi(err, || {
            crate::seg::sets_exports::sift_rs_cseg_run_heads(seg, at, r, e)
        });
        crate::seg::hooks::seg_direct_status(seg, st)
    }
}
pub(crate) use crate::scan::read::ops::sift_rs_col_lane_n;
pub(crate) use crate::scan::read::ops::sift_rs_col_row_tids;
pub(crate) use crate::scan::read::ops::sift_rs_col_unit_dict_match;
pub(crate) use crate::scan::read::ops::sift_rs_col_unit_filter_inline_text;
pub(crate) use crate::scan::source::ops::sift_rs_col_begin_zones;
pub(crate) use crate::scan::source::ops::sift_rs_col_close;
pub(crate) use crate::scan::source::ops::sift_rs_col_next;
pub(crate) use crate::scan::source::ops::sift_rs_col_open;
pub(crate) use crate::scan::unit::seg::sift_rs_col_unit_seg_count;
pub(crate) use crate::scan::unit::seg::sift_rs_col_unit_seg_elems;
pub(crate) use crate::scan::unit::seg::sift_rs_col_unit_seg_ktab;
pub(crate) use crate::scan::unit::seg::sift_rs_col_unit_seg_range;
