//! Direct Rust forwarding replacing former `reader_pg.c` / `store_ops_pg.c` C↔Rust bounces.

use super::*;
use sift_abi::ffi::CItemPointerData;

pub use crate::r3_f1_ws_ffi::pagg_unit::{
    col_unit_src_presence as r3_a_unit_presence_try, sift_rs_col_unit_agg as r3_a_unit_agg_try,
    sift_rs_col_unit_hist as r3_a_unit_hist_try, sift_rs_col_unit_hll as r3_a_col_unit_hll_try,
    sift_rs_col_unit_keeps_except as r3_a_col_unit_keeps_except_try,
    sift_rs_col_unit_rollup as r3_a_unit_rollup_try,
};

/// # Safety
/// Caller upholds `sift_rs_col_unit_except` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_unit_except_try(
    unit: *const SiftColUnitC,
    leaf: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `unit` points to mutable `SiftColUnit` in C/Rust caller.
    unsafe {
        crate::r3_f1_ws_ffi::pagg_unit::sift_rs_col_unit_except(unit.cast_mut(), leaf, out, err)
    }
}

/// Direct Rust calls replacing former `reader_pg.c` / `store_ops_pg.c` pure C bounces.
///
/// # Safety
/// Caller upholds `sift_col_numimg_digits` pointer contracts.
#[inline]
pub unsafe fn r3_a_numimg_digits(
    img: *const u8,
    len: u32,
    neg: *mut bool,
    exp10: *mut i32,
    dig: *mut u8,
    max: u32,
    nd: *mut u32,
) -> c_int {
    // SAFETY: caller upholds `sift_col_numimg_digits` contract.
    unsafe { crate::flip2_f1::wide::sift_col_numimg_digits(img, len, neg, exp10, dig, max, nd) }
}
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
    (unsafe { crate::flip2_f1::wide::sift_col_numimg_to_text(img, len, dscale, out, cap as u32) })
        as usize
}
/// # Safety
/// Caller upholds `sift_col_sel_count` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_sel_count(sel: *mut SiftColSelC) -> u32 {
    // SAFETY: caller upholds `sift_col_sel_count` contract.
    unsafe { crate::r3_f1_ws_ffi::scan::source::ops::sift_col_sel_count(sel.cast()) }
}
/// # Safety
/// Caller upholds `sift_col_sel_idx` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_sel_idx(sel: *const SiftColSelC, idx: *mut u32) {
    // SAFETY: caller upholds `sift_col_sel_idx` contract.
    let _ = unsafe { crate::r3_f1_ws_ffi::scan::source::ops::sift_col_sel_idx(sel.cast(), idx) };
}
/// # Safety
/// Caller upholds `sift_col_def` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_def(src: *const c_void, col: c_int) -> *const SiftColDef {
    // SAFETY: caller upholds `sift_col_def` contract.
    unsafe { crate::r3_f1_ws_ffi::scan::source::ops::sift_col_def(src, col).cast() }
}
/// # Safety
/// Caller upholds `sift_col_unit_stored` pointer contracts.
#[inline]
pub unsafe fn r3_a_unit_stored(
    unit: *const SiftColUnitC,
    seg: *mut *mut c_void,
    u: *mut u32,
) -> bool {
    // SAFETY: caller upholds `sift_col_unit_stored` contract.
    unsafe { crate::r3_f1_ws_ffi::scan::unit::seg::sift_col_unit_stored(unit.cast(), seg, u) }
}
/// # Safety
/// Caller upholds `sift_col_view_size` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_view_size(cs: *const c_void) -> usize {
    // SAFETY: caller upholds `sift_col_view_size` contract.
    unsafe { crate::r3_f1_ws_ffi::scan::view_mem::sift_col_view_size(cs) }
}
/// # Safety
/// Caller upholds `sift_col_counters` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_counters(cs: *const c_void) -> *const SiftColCountersC {
    // SAFETY: caller upholds `sift_col_counters` contract.
    unsafe { crate::r3_f1_ws_ffi::scan::source::ops::sift_col_counters(cs).cast() }
}
/// # Safety
/// Caller upholds `sift_col_heap_sbs` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_heap_sbs(cs: *const c_void) -> u32 {
    // SAFETY: caller upholds `sift_col_heap_sbs` contract.
    unsafe { crate::r3_f1_ws_ffi::scan::source::ops::sift_col_heap_sbs(cs) }
}
/// # Safety
/// Caller upholds `sift_col_unit_lazy_dict` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_unit_lazy_dict(unit: *const SiftColUnitC, on: bool) {
    // SAFETY: caller upholds `sift_col_unit_lazy_dict` contract.
    unsafe { crate::r3_f1_ws_ffi::scan::read::ops::sift_col_unit_lazy_dict(unit.cast(), on) }
}
/// # Safety
/// Caller upholds `sift_col_super` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_super(cs: *mut c_void, on: bool) {
    // SAFETY: caller upholds `sift_col_super` contract.
    unsafe { crate::r3_f1_ws_ffi::scan::source::ops::sift_col_super(cs, on) }
}
/// # Safety
/// Caller upholds `sift_col_set_bound` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_set_bound(cs: *mut c_void, leaf: c_int, bound: *const c_void) {
    // SAFETY: caller upholds `sift_col_set_bound` contract.
    unsafe { crate::r3_f1_ws_ffi::scan::source::ops::sift_col_set_bound(cs, leaf, bound.cast()) }
}

/// # Safety
/// Caller upholds `sift_rs_col_sel_alloc` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_sel_alloc_try(
    src: *mut c_void,
    n: u32,
    sel: *mut SiftColSelC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::source::ops::sift_rs_col_sel_alloc(src, n, sel.cast(), err)
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_sel_all` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_sel_all_try(
    cu: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::source::ops::sift_rs_col_sel_all(cu.cast(), sel.cast(), err)
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_filter_tids` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_filter_tids_try(
    cu: *const SiftColUnitC,
    keep: *const c_void,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::filter::sift_rs_col_filter_tids(
            cu.cast(),
            keep,
            sel.cast(),
            out,
            err,
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_read_idx` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_read_idx_try(
    cu: *const SiftColUnitC,
    col: c_int,
    idx: *const u32,
    m: u32,
    vec: *mut SiftColVecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::read::ops::sift_rs_col_read_idx(
            cu.cast(),
            col,
            idx,
            m,
            vec.cast(),
            err,
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_read` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_read_try(
    cu: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    vec: *mut SiftColVecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::read::ops::sift_rs_col_read(
            cu.cast(),
            col,
            sel.cast(),
            vec.cast(),
            err,
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_read_lane` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_read_lane_try(
    cu: *const SiftColUnitC,
    col: c_int,
    lane: c_int,
    dst: *mut c_void,
    isnull: *mut u8,
    info: *mut SiftColLaneInfoC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::read::ops::sift_rs_col_read_lane(
            cu.cast(),
            col,
            lane,
            dst,
            isnull,
            info.cast(),
            err,
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_point_narrow` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_point_narrow_try(
    cu: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::point_scope::sift_rs_col_point_narrow(cu.cast(), sel.cast(), err)
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_unit_allvisible` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_unit_allvisible_try(
    cu: *const SiftColUnitC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::unit::seg::sift_rs_col_unit_allvisible(cu.cast(), out, err)
    }
}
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
    unsafe {
        crate::r3_f1_ws_ffi::scan::filter::sift_rs_col_vet(cu.cast(), sel.cast(), &mut dummy, err)
    }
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
        crate::r3_f1_ws_ffi::scan::filter::sift_rs_col_filter_types(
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
/// # Safety
/// Caller upholds `sift_rs_col_group_offsets` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_group_offsets_try(
    cu: *const SiftColUnitC,
    col: c_int,
    out: *mut *const u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::read::ops::sift_rs_col_group_offsets(cu.cast(), col, out, err)
    }
}
/// # Safety
/// Caller upholds `sift_rs_cwbuf_invalidate_plans` pointer contracts.
#[inline]
pub unsafe fn r3_a_cwbuf_invalidate_plans_try(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: forwards caller-validated err pointer directly to Rust implementation.
    unsafe { crate::r3_f1_ws_ffi::wbuf::core_wbuf::sift_rs_cwbuf_invalidate_plans(heapoid, err) }
}
/// # Safety
/// Caller upholds `sift_rs_col_filter_lane` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_filter_lane_try(
    unit: *const SiftColUnitC,
    p: *const SiftColPredC,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::filter::sift_rs_col_filter_lane(
            unit.cast(),
            p.cast(),
            sel.cast(),
            out,
            err,
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_filter` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_filter_try(
    unit: *const SiftColUnitC,
    p: *const SiftColPredC,
    npreds: c_int,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::filter::sift_rs_col_filter(
            unit.cast(),
            p.cast(),
            npreds,
            sel.cast(),
            out,
            err,
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_zone` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_zone_try(
    unit: *const SiftColUnitC,
    col: c_int,
    z: *mut SiftColZoneC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::unit::seg::sift_rs_col_zone(unit.cast(), col, z.cast(), err)
    }
}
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
        let st = crate::r3_f1_bm_ffi::seg::prune::sift_rs_cseg_prune(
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
        crate::r3_f1_bm_ffi::seg::hooks::seg_direct_status(seg, st)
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
        let st = crate::r3_f1_bm_ffi::seg::zone_prune::sift_rs_cseg_zone(
            seg.cast(),
            col,
            u,
            z.cast(),
            err,
        );
        crate::r3_f1_bm_ffi::seg::hooks::seg_direct_status(seg, st)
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
        let st = crate::r3_f1_bm_ffi::seg::sets_ffi::sift_rs_cseg_run(
            seg.cast(),
            col,
            u,
            r.cast(),
            at,
            out,
            err,
        );
        crate::r3_f1_bm_ffi::seg::hooks::seg_direct_status(seg, st)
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
        let st = crate::r3_f1_bm_ffi::seg::sets_ffi::sift_rs_cseg_run_heads(
            seg.cast(),
            at,
            r.cast(),
            e.cast(),
            err,
        );
        crate::r3_f1_bm_ffi::seg::hooks::seg_direct_status(seg, st)
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_unit_seg_ktab` pointer contracts.
#[inline]
pub unsafe fn r3_a_unit_seg_ktab_try(
    unit: *const SiftColUnitC,
    col: c_int,
    out: *mut *const SiftCHistDimC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::unit::seg::sift_rs_col_unit_seg_ktab(
            unit.cast(),
            col,
            out.cast(),
            err,
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_open` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_open_try(
    heap: *mut c_void,
    index: *mut c_void,
    snapshot: *mut c_void,
    mcxt: *mut HostMemCtx,
    flags: u32,
    view: *const c_void,
    keys: *const SiftKeyRangeC,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::source::ops::sift_rs_col_open(
            heap,
            index,
            snapshot,
            mcxt,
            flags,
            view,
            keys.cast(),
            out,
            err,
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_close` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_close_try(cs: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe { crate::r3_f1_ws_ffi::scan::source::ops::sift_rs_col_close(cs, err) }
}
/// # Safety
/// Caller upholds `sift_rs_col_begin_zones` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_begin_zones_try(
    cs: *mut c_void,
    preds: *const SiftColPredC,
    npreds: c_int,
    zones: *const SiftColPruneC,
    nzones: c_int,
    sb_lo: u32,
    sb_hi: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::source::ops::sift_rs_col_begin_zones(
            cs,
            preds.cast(),
            npreds,
            zones.cast(),
            nzones,
            sb_lo,
            sb_hi,
            err,
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_next` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_next_try(
    cs: *mut c_void,
    unit: *mut SiftColUnitC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe { crate::r3_f1_ws_ffi::scan::source::ops::sift_rs_col_next(cs, unit.cast(), out, err) }
}
/// # Safety
/// Caller upholds `sift_rs_col_row_tids` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_row_tids_try(
    unit: *const SiftColUnitC,
    ords: *const u32,
    n: u32,
    tids: *mut CItemPointerData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::read::ops::sift_rs_col_row_tids(unit.cast(), ords, n, tids, err)
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_lane_n` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_lane_n_try(
    unit: *const SiftColUnitC,
    leaf: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe { crate::r3_f1_ws_ffi::scan::read::ops::sift_rs_col_lane_n(unit.cast(), leaf, out, err) }
}
/// # Safety
/// Caller upholds `sift_rs_col_unit_dict_match` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_unit_dict_match_try(
    unit: *const SiftColUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    lut: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::read::ops::sift_rs_col_unit_dict_match(
            unit.cast(),
            leaf,
            op,
            c.cast(),
            lut,
            out,
            err,
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_unit_filter_inline_text` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_unit_filter_inline_text_try(
    unit: *const SiftColUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    negate: bool,
    bits: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::read::ops::sift_rs_col_unit_filter_inline_text(
            unit.cast(),
            leaf,
            op,
            c.cast(),
            negate,
            bits,
            out,
            err,
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_unit_seg_count` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_unit_seg_count_try(
    unit: *const SiftColUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    rows: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::unit::seg::sift_rs_col_unit_seg_count(
            unit.cast(),
            leaf,
            op,
            c.cast(),
            rows,
            out,
            err,
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_unit_seg_elems` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_unit_seg_elems_try(
    unit: *const SiftColUnitC,
    p: *const SiftColPredC,
    rows: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::unit::seg::sift_rs_col_unit_seg_elems(
            unit.cast(),
            p.cast(),
            rows,
            out,
            err,
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_col_unit_seg_range` pointer contracts.
#[inline]
pub unsafe fn r3_a_col_unit_seg_range_try(
    unit: *const SiftColUnitC,
    leaf: c_int,
    range: *const c_void,
    cx: *mut HostMemCtx,
    rows: *mut u64,
    read: *mut *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust implementation.
    unsafe {
        crate::r3_f1_ws_ffi::scan::unit::seg::sift_rs_col_unit_seg_range(
            unit.cast(),
            leaf,
            range.cast(),
            cx,
            rows,
            read,
            out,
            err,
        )
    }
}
