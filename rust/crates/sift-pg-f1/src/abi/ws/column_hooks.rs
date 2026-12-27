//! Direct Rust forwarding replacing former `reader_pg.c` / `store_ops_pg.c` C↔Rust bounces.

use super::*;
use crate::scan::SiftColCountersC;

pub use crate::pagg::unit::{
    col_unit_src_presence as r3_a_unit_presence_try, sift_rs_col_unit_agg as r3_a_unit_agg_try,
    sift_rs_col_unit_hist as r3_a_unit_hist_try, sift_rs_col_unit_hll as r3_a_col_unit_hll_try,
    sift_rs_col_unit_keeps_except as r3_a_col_unit_keeps_except_try,
    sift_rs_col_unit_rollup as r3_a_unit_rollup_try,
};

pub(crate) use crate::pagg::unit::sift_rs_col_unit_except as r3_a_col_unit_except_try;

pub(crate) use crate::core::wide::sift_col_numimg_digits as r3_a_numimg_digits;
/// # Safety
/// Caller upholds `sift_col_numimg_to_text` pointer contracts.
#[inline]
pub unsafe fn r3_a_numimg_to_text(
    img: *const u8,
    len: u32,
    dscale: i32,
    out: *mut c_char,
    cap: usize,
) -> usize {
    // SAFETY: caller upholds `sift_col_numimg_to_text` contract.
    (unsafe { crate::core::wide::sift_col_numimg_to_text(img, len, dscale, out, cap as u32) })
        as usize
}
pub(crate) use crate::scan::source::ops::sift_col_sel_count as r3_a_col_sel_count;
/// # Safety
/// Caller upholds `sift_col_sel_idx` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_sel_idx(sel: *const SiftColSelC, idx: *mut u32) {
    // SAFETY: caller upholds `sift_col_sel_idx` contract.
    let _ = unsafe { crate::scan::source::ops::sift_col_sel_idx(sel.cast(), idx) };
}
/// # Safety
/// Caller upholds `sift_col_def` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_def(src: *const c_void, col: c_int) -> *const SiftColDef {
    // SAFETY: caller upholds `sift_col_def` contract.
    unsafe { crate::scan::source::ops::sift_col_def(src, col).cast() }
}
pub(crate) use crate::scan::unit::seg::sift_col_unit_stored as r3_a_unit_stored;
pub(crate) use crate::scan::view_mem::sift_col_view_size as r3_a_col_view_size;
/// # Safety
/// Caller upholds `sift_col_counters` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_counters(cs: *const c_void) -> *const SiftColCountersC {
    // SAFETY: caller upholds `sift_col_counters` contract.
    unsafe { crate::scan::source::ops::sift_col_counters(cs).cast() }
}
pub(crate) use crate::scan::read::ops::sift_col_unit_lazy_dict as r3_a_col_unit_lazy_dict;
pub(crate) use crate::scan::source::ops::sift_col_heap_sbs as r3_a_col_heap_sbs;
pub(crate) use crate::scan::source::ops::sift_col_set_bound as r3_a_col_set_bound;
pub(crate) use crate::scan::source::ops::sift_col_super as r3_a_col_super;

pub(crate) use crate::scan::filter::sift_rs_col_filter_tids as r3_a_col_filter_tids_try;
pub(crate) use crate::scan::point_scope::sift_rs_col_point_narrow as r3_a_col_point_narrow_try;
pub(crate) use crate::scan::read::ops::sift_rs_col_read as r3_a_col_read_try;
pub(crate) use crate::scan::read::ops::sift_rs_col_read_idx as r3_a_col_read_idx_try;
pub(crate) use crate::scan::read::ops::sift_rs_col_read_lane as r3_a_col_read_lane_try;
pub(crate) use crate::scan::source::ops::sift_rs_col_sel_all as r3_a_col_sel_all_try;
pub(crate) use crate::scan::source::ops::sift_rs_col_sel_alloc as r3_a_col_sel_alloc_try;
pub(crate) use crate::scan::unit::seg::sift_rs_col_unit_allvisible as r3_a_col_unit_allvisible_try;
/// # Safety
/// Caller upholds `sift_rs_col_vet` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_vet_try(
    cu: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut dummy = false;
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe { crate::scan::filter::sift_rs_col_vet(cu.cast(), sel.cast(), &mut dummy, err) }
}
/// # Safety
/// Caller upholds `sift_rs_col_filter_types` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_filter_types_try(
    cu: *const SiftColUnitC,
    col: c_int,
    tagmask: u32,
    deftag: u8,
    astext: bool,
    sel: *mut SiftColSelC,
    known: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut dummy = false;
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::scan::filter::sift_rs_col_filter_types(
            cu.cast(),
            col,
            tagmask,
            deftag,
            astext,
            sel.cast(),
            known,
            &mut dummy,
            err,
        )
    }
}
pub(crate) use crate::scan::filter::sift_rs_col_filter as r3_a_col_filter_try;
pub(crate) use crate::scan::filter::sift_rs_col_filter_lane as r3_a_col_filter_lane_try;
pub(crate) use crate::scan::read::ops::sift_rs_col_group_offsets as r3_a_col_group_offsets_try;
pub(crate) use crate::scan::unit::seg::sift_rs_col_zone as r3_a_col_zone_try;
pub(crate) use crate::wbuf::core_wbuf::sift_rs_cwbuf_invalidate_plans as r3_a_cwbuf_invalidate_plans_try;
/// # Safety
/// Caller upholds `sift_rs_cseg_prune` pointer contracts.
#[inline]
pub unsafe fn r3_a_cseg_prune_try(
    seg: *mut c_void,
    col: c_int,
    t: *const SiftCTestC,
    keep: *mut u64,
    from: u32,
    to: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust segment prune.
    unsafe {
        let st = crate::seg::prune::sift_rs_cseg_prune(
            seg.cast(),
            col,
            t.cast(),
            keep,
            from,
            to,
            core::ptr::null_mut(),
            true,
            err,
        );
        crate::seg::hooks::seg_direct_status(seg, st)
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_zone` pointer contracts.
#[inline]
pub unsafe fn r3_a_cseg_zone_try(
    seg: *mut c_void,
    col: c_int,
    u: u32,
    z: *mut SiftCZoneC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust segment zone.
    unsafe {
        let st = crate::seg::zone_prune::sift_rs_cseg_zone(seg.cast(), col, u, z.cast(), err);
        crate::seg::hooks::seg_direct_status(seg, st)
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_run` pointer contracts.
#[inline]
pub unsafe fn r3_a_cseg_run_try(
    seg: *mut c_void,
    col: c_int,
    u: u32,
    r: *mut SiftCRunC,
    at: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust segment run.
    unsafe {
        let st =
            crate::seg::sets_exports::sift_rs_cseg_run(seg.cast(), col, u, r.cast(), at, out, err);
        crate::seg::hooks::seg_direct_status(seg, st)
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_run_heads` pointer contracts.
#[inline]
pub unsafe fn r3_a_cseg_run_heads_try(
    seg: *mut c_void,
    at: u64,
    r: *const SiftCRunC,
    e: *mut SiftCHeadEntC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust segment run heads.
    unsafe {
        let st = crate::seg::sets_exports::sift_rs_cseg_run_heads(
            seg.cast(),
            at,
            r.cast(),
            e.cast(),
            err,
        );
        crate::seg::hooks::seg_direct_status(seg, st)
    }
}
pub(crate) use crate::scan::read::ops::sift_rs_col_lane_n as r3_a_col_lane_n_try;
pub(crate) use crate::scan::read::ops::sift_rs_col_row_tids as r3_a_col_row_tids_try;
pub(crate) use crate::scan::read::ops::sift_rs_col_unit_dict_match as r3_a_col_unit_dict_match_try;
pub(crate) use crate::scan::read::ops::sift_rs_col_unit_filter_inline_text as r3_a_col_unit_filter_inline_text_try;
pub(crate) use crate::scan::source::ops::sift_rs_col_begin_zones as r3_a_col_begin_zones_try;
pub(crate) use crate::scan::source::ops::sift_rs_col_close as r3_a_col_close_try;
pub(crate) use crate::scan::source::ops::sift_rs_col_next as r3_a_col_next_try;
pub(crate) use crate::scan::source::ops::sift_rs_col_open as r3_a_col_open_try;
pub(crate) use crate::scan::unit::seg::sift_rs_col_unit_seg_count as r3_a_col_unit_seg_count_try;
pub(crate) use crate::scan::unit::seg::sift_rs_col_unit_seg_elems as r3_a_col_unit_seg_elems_try;
pub(crate) use crate::scan::unit::seg::sift_rs_col_unit_seg_ktab as r3_a_unit_seg_ktab_try;
pub(crate) use crate::scan::unit::seg::sift_rs_col_unit_seg_range as r3_a_col_unit_seg_range_try;
