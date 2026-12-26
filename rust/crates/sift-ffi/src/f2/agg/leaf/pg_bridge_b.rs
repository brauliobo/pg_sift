//! Rust leaf bridge adapters (Part B: ordered scan, AM, tuplesort, datum,
//! preagg_live_elem, map_dim) backed by `sift_f2as_pg_op` and `sift_f2as_pg_ext_op`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use core::sync::atomic::Ordering;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::map_preagg::kmap::pag_enum_hash;
use sift_f2_agg::preagg::live_engine::{pag_bin_f8, pag_bin_i64};
use sift_f2_preagg::fold::exact::{measure_add_f8_exact, nan_fold};
use sift_f2_preagg::wire::measure::PreaggMeasure;
use sift_f2_preagg::wire::{
    SIFT_PM_HAS_NAN, SIFT_PM_HAS_NINF, SIFT_PM_HAS_PINF, SIFT_PM_SUM_OVERFLOW,
};

use crate::agg_core::exec::CSiftGranuleDict;
use crate::agg_core::exec::CSiftVec;
use crate::f2::agg::compat::f2_source::pg_req::{
    SiftF2AsPgReq, cbs_ext, cbs_main, cbs_main2, f2_ext_err, f2_ext1, f2_mcxt_switch, f2_op_err,
    f2_palloc_in, f2_rel_fields, ptr_off_mut, rd_off, wr_off,
};
use crate::f2::agg::compat::f2_source::two_core::abi_ops::{
    pag_bins, pag_cell_size, pag_fact_bins, pag_fact_enum, pag_fact_enum_nn, pag_fact_meas,
    pag_fact_off, pag_measure,
};
use crate::f2_part_l0_ffi::zone_verdict::SiftZone;
use crate::f2_storage::col_delta::srv_scan::sift_cdi_map_granule;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftPart, CSiftPartDesc, CSiftPartTailView,
    CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_ops_api::sift_col_v2_ops;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftPreaggGroupHdr;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::scan_zones::sift_f2_scan_set_dyn_preds;
use crate::f2e_f2agg_ffi::sink_ext_image::CSiftStrCell;
use crate::flip7_core_root::nan_fold::sift_nan_next;
use crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_f2_pin_release;
use crate::r3_f2_gp_ffi::scan_ffi::sift_f2_bound_excludes;

unsafe extern "C" {
    fn qsort_arg(base: *mut c_void, nel: usize, width: usize, cmp: *const c_void, arg: *mut c_void);
}

#[inline]
fn nan_next_table() -> [u8; 4] {
    [
        sift_nan_next[0].load(Ordering::Relaxed),
        sift_nan_next[1].load(Ordering::Relaxed),
        sift_nan_next[2].load(Ordering::Relaxed),
        sift_nan_next[3].load(Ordering::Relaxed),
    ]
}

#[inline]
unsafe fn sift_scan_mask_empty(mask: *const u64, nrows: c_int) -> bool {
    let words = ((nrows.max(0) as usize) + 63) / 64;
    for w in 0..words {
        if unsafe { *mask.add(w) } != 0 {
            return false;
        }
    }
    true
}

#[inline]
unsafe fn sift_f2_pin_slot_detach(s: *mut c_void) {
    let pin: *mut c_void = unsafe { rd_off(s, 0) };
    if pin.is_null() {
        return;
    }
    let prev: *mut c_void = unsafe { rd_off(s, 16) };
    let next: *mut c_void = unsafe { rd_off(s, 24) };
    unsafe {
        if !prev.is_null() {
            wr_off(prev, 8, next);
        }
        if !next.is_null() {
            wr_off(next, 0, prev);
        }
        let slot: *mut *mut c_void = rd_off(s, 8);
        if !slot.is_null() {
            *slot = ptr::null_mut();
        }
        wr_off(s, 0, ptr::null_mut::<c_void>());
        wr_off(s, 8, ptr::null_mut::<c_void>());
    }
}

/* ---- Ordered scan & AM leaves (for pg_leaf_ext.rs) ---- */

pub unsafe fn sift_f2as_pg_am_beginscan(
    index: *mut c_void,
    nkeys: c_int,
    norderbys: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let s = unsafe { f2_palloc_in(ptr::null_mut(), 5544, true, err) };
    if crate::f2::agg::compat::f2_source::err_failed(err) {
        return ptr::null_mut();
    }
    let mut r = SiftF2AsPgReq::sub(0)
        .i(1, nkeys)
        .i(2, norderbys)
        .p(0, index);
    if unsafe { f2_ext_err(2, &mut r, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let scan = r.p[1];
    let mut cr = SiftF2AsPgReq::sub(1)
        .i(1, 1)
        .p(1, c"sift f2 scan".as_ptr().cast_mut().cast());
    if unsafe { f2_op_err(0, &mut cr, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let (_, ir) = unsafe { f2_rel_fields(index, false, err) };
    let desc = ir.p[1];
    unsafe {
        wr_off(s, 0, (&raw const sift_col_v2_ops).cast::<c_void>());
        wr_off(s, 128, cr.p[2]); // cx
        wr_off(scan, 56, s); // opaque
        wr_off(
            scan,
            crate::table::pg_leaf::dispatch::pg_off::get(
                crate::table::pg_leaf::dispatch::pg_off::ISCAN_HITUPDESC,
            ),
            desc,
        ); // xs_hitupdesc
        wr_off(s, 2048, desc); // itupdesc
    }
    let mut ioss = SiftF2AsPgReq::sub(1)
        .p(0, index)
        .p(1, unsafe { ptr_off_mut(s, 2064) });
    if unsafe { f2_ext_err(2, &mut ioss, err) } == SiftStatus::Ok {
        unsafe { wr_off(s, 2072, ioss.b[0]) }; // project
    }
    scan
}

pub unsafe fn sift_f2as_pg_am_replay_check(
    rel: *mut c_void,
    snap: *const c_void,
    last_curcid: u32,
    last_cmdid: u32,
    last_mver: u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(2).p(0, snap.cast_mut());
    if unsafe { f2_ext_err(2, &mut r, err) } != SiftStatus::Ok {
        return false;
    }
    if !r.b[0] || r.u32s[0] != last_curcid || r.u32s[1] != last_cmdid {
        return false;
    }
    let mut sr = SiftF2AsPgReq::sub(2).p(0, rel);
    if unsafe { f2_op_err(4, &mut sr, err) } != SiftStatus::Ok || sr.b[0] {
        return false;
    }
    let mut mr = SiftF2AsPgReq::sub(11).b(0, true).p(0, rel);
    unsafe { f2_op_err(4, &mut mr, err) == SiftStatus::Ok && mr.u64s[0] == last_mver }
}

pub unsafe fn sift_f2as_pg_am_endscan_free(
    s: *mut c_void,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) {
    let want: *mut c_void = unsafe { rd_off(s, 2064) };
    if !want.is_null() {
        unsafe { crate::f2::agg::compat::f2_source::pg_bridge_a::sift_r3_pg_bms_free(want) };
    }
    unsafe {
        crate::f2::agg::compat::f2_source::pg_bridge_a::sift_f2as_pg_mcxt_delete(cx, err);
        crate::f2::agg::compat::f2_source::pg_bridge_a::sift_f2as_pg_pfree(s);
    }
}

pub unsafe fn sift_f2as_pg_scan_errctx(scan: *mut c_void, ctx_buf: *mut c_void, push: bool) {
    if push {
        if scan.is_null() {
            return;
        }
        let rel: *mut c_void = unsafe { rd_off(scan, 8) };
        let mut eb = SiftErrBuf::zeroed();
        let (_, r) = unsafe {
            crate::f2::agg::compat::f2_source::pg_req::f2_rel_fields(rel, false, &mut eb)
        };
        unsafe { crate::r3_core_ffi::errctx_extlock::sift_errctx_push(ctx_buf.cast(), r.u32s[0]) };
    } else {
        unsafe { crate::r3_core_ffi::errctx_extlock::sift_errctx_pop(ctx_buf.cast()) };
    }
}

pub unsafe fn sift_f2as_pg_scan_count(scan: *mut c_void, err: *mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(0).p(0, scan);
    let _ = unsafe { f2_ext_err(3, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_scan_prepare_run(
    scan: *mut c_void,
    s: *mut c_void,
    err: *mut SiftErrBuf,
) {
    unsafe { crate::f2::agg::compat::f2_source::preagg_ord::f2_scan_prepare_err(scan, s, err) };
}
pub unsafe fn sift_f2as_pg_scan_collect(scan: *mut c_void, s: *mut c_void, err: *mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(1).p(0, scan).p(1, s);
    let _ = unsafe { f2_ext_err(3, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_scan_emit_tid(
    scan: *mut c_void,
    s: *mut c_void,
    t: u64,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(2).p(0, scan).p(1, s).u64v(0, t);
    let _ = unsafe { f2_ext_err(3, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_tuplesort_get_tid(
    sort: *mut c_void,
    get: *mut c_void,
    fwd: bool,
    t_out: *mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(2).b(0, fwd).p(0, sort).p(1, get);
    if unsafe { f2_ext_err(1, &mut r, err) } != SiftStatus::Ok || !r.b[1] {
        return false;
    }
    let mut gr = SiftF2AsPgReq::sub(5).i(1, 4).p(0, get);
    let _ = unsafe { f2_ext_err(0, &mut gr, err) };
    let (_, sr) = unsafe { f2_ext1(0, 10, get, err) };
    let vals = sr.p[2].cast::<u64>();
    unsafe { *t_out = *vals };
    true
}
pub unsafe fn sift_f2as_pg_tuplesort_op(sort: *mut c_void, op: c_int, err: *mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(3).i(1, op).p(0, sort);
    let _ = unsafe { f2_ext_err(1, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_cdi_map_granule(cd_map: *const c_void, g: u32) -> *const c_void {
    unsafe { sift_cdi_map_granule(cd_map.cast(), g).cast() }
}
pub unsafe fn sift_f2as_pg_cdi_map_patch(
    cd_map: *const c_void,
    schema: *const c_void,
    g: u32,
    views: *mut CColView,
    nrows: c_int,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(3)
        .i(1, nrows)
        .u(0, g)
        .p(0, cd_map.cast_mut())
        .p(1, schema.cast_mut())
        .p(2, views.cast())
        .p(3, cx.cast());
    let _ = unsafe { f2_op_err(6, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_zone_bound_excludes(
    bound: *const c_void,
    bz: *const SiftZone,
    has_exc: bool,
) -> bool {
    unsafe { sift_f2_bound_excludes(bound.cast(), bz, has_exc) }
}
pub unsafe fn sift_f2as_pg_row_mask_empty(
    row_mask: *const c_void,
    pgen: u64,
    g: u32,
    nrows: c_int,
    has_mask_out: *mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    let fn_p: *mut c_void = unsafe { rd_off(row_mask, 0) };
    let arg: *mut c_void = unsafe { rd_off(row_mask, 8) };
    let mut r = SiftF2AsPgReq::sub(10)
        .p(0, fn_p)
        .p(1, arg)
        .u64v(0, pgen)
        .u(0, g);
    if unsafe { f2_ext_err(10, &mut r, err) } != SiftStatus::Ok {
        return false;
    }
    let mask = r.p[2].cast::<u64>();
    unsafe { *has_mask_out = !mask.is_null() };
    !mask.is_null() && unsafe { sift_scan_mask_empty(mask, nrows) }
}
pub unsafe fn sift_f2as_pg_part_dict_load(
    rel: *mut c_void,
    part: *const CSiftPart,
    leaf: c_int,
    out: *mut CSiftGranuleDict,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(13)
        .i(1, leaf)
        .p(0, rel)
        .p(1, part.cast_mut().cast())
        .p(2, out.cast());
    let _ = unsafe { f2_op_err(5, &mut r, err) };
}
unsafe fn pa_call_sink_at(
    s: *mut c_void,
    fn_off: usize,
    d: *const c_void,
    payload: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let caller_cx: *mut c_void = unsafe { rd_off(s, 144) };
    let fn_p: *mut c_void = unsafe { rd_off(s, fn_off) };
    let arg: *mut c_void = unsafe { rd_off(s, 16) };
    let old = if !caller_cx.is_null() {
        unsafe { f2_mcxt_switch(caller_cx) }
    } else {
        ptr::null_mut()
    };
    let mut r = SiftF2AsPgReq::sub(9).ps(&[fn_p, arg, d.cast_mut(), payload]);
    let ok = unsafe { f2_ext_err(10, &mut r, err) == SiftStatus::Ok && r.b[0] };
    if !caller_cx.is_null() {
        let _ = unsafe { f2_mcxt_switch(old) };
    }
    ok
}
pub unsafe fn sift_f2as_pg_pa_call_part_dict_sink(
    s: *mut c_void,
    d: *const c_void,
    dicts: *const CSiftGranuleDict,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe { pa_call_sink_at(s, 32, d, dicts.cast_mut().cast(), err) }
}
pub unsafe fn sift_f2as_pg_pa_call_zone_sink(
    s: *mut c_void,
    d: *const c_void,
    zone: *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe { pa_call_sink_at(s, 40, d, zone.cast_mut(), err) }
}
pub unsafe fn sift_f2as_pg_work_mem_kb() -> usize {
    unsafe { cbs_ext().u64s[0] as usize }
}
pub unsafe fn sift_f2as_pg_ord_check_interrupts(err: *mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(3);
    let _ = unsafe { f2_ext_err(2, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_ord_native_order_matches(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(20).p(0, unsafe { rd_off(scan, 8) });
    unsafe { f2_ext_err(3, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
pub unsafe fn sift_f2as_pg_ord_sort_begin(s: *mut c_void, os: *const c_void, err: *mut SiftErrBuf) {
    unsafe { crate::f2::agg::compat::f2_source::preagg_ord::f2_sort_begin_err(s, os, err) };
}
pub unsafe fn sift_f2as_pg_ord_sink_fn() -> *const c_void {
    unsafe { cbs_main()[0] }
}
pub unsafe fn sift_f2as_pg_view_datum_idx(
    d: *const c_void,
    cv: *const CColView,
    r: c_int,
    val: *mut u64,
    tupdesc: *const c_void,
    att_idx: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut ar = SiftF2AsPgReq::sub(11)
        .i(1, att_idx)
        .p(0, tupdesc.cast_mut());
    if unsafe { f2_ext_err(0, &mut ar, err) } != SiftStatus::Ok {
        return false;
    }
    unsafe {
        crate::f2::agg::compat::f2_source::preagg_ord::f2_view_datum_err(
            d.cast(),
            cv,
            r,
            val.cast(),
            ar.b[0],
            ar.i32s[4] as i16,
            err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_ord_scan_slab(
    rel: *mut c_void,
    s: *mut c_void,
    f: *const CSiftF2Rel,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
    px: *const c_void,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(23)
        .ps(&[
            rel,
            s,
            f.cast_mut().cast(),
            schema.cast_mut().cast(),
            e.cast_mut().cast(),
            px.cast_mut(),
            snap,
        ])
        .u(0, l0_head);
    let _ = unsafe { f2_ext_err(3, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_ord_qsort_rows(
    rows: *mut c_void,
    nrows: usize,
    stride: usize,
    os: *mut c_void,
) {
    let cmp = unsafe { cbs_main2()[2] }; // f2as_ord_row_qcmp
    unsafe { qsort_arg(rows, nrows, stride, cmp, os) };
}
pub unsafe fn sift_f2as_pg_ord_reg_release(
    pcx: *mut HostMemCtx,
    os: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let cb = unsafe { f2_palloc_in(pcx.cast(), 24, false, err) };
    if crate::f2::agg::compat::f2_source::err_failed(err) {
        return;
    }
    let cbs = unsafe { cbs_main() };
    unsafe {
        wr_off(cb, 0, cbs[7]); // f2as_ord_release_cb
        wr_off(cb, 8, os);
        wr_off(cb, 16, ptr::null_mut::<c_void>());
    }
    let mut mr = SiftF2AsPgReq::sub(7).p(0, pcx.cast()).p(1, cb);
    let _ = unsafe { f2_op_err(0, &mut mr, err) };
}
pub unsafe fn sift_f2as_pg_slab_wanted(
    rel: *mut c_void,
    s: *const c_void,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(11)
        .p(0, rel)
        .p(1, s.cast_mut())
        .p(2, e.cast_mut().cast())
        .p(3, tv.cast_mut().cast());
    unsafe { f2_ext_err(3, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
pub unsafe fn sift_f2as_pg_ord_part_open(
    os: *mut c_void,
    c: *mut c_void,
    pin: *mut CSiftF2PartPin,
    d: *const CSiftPartDesc,
    pcx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> c_int {
    let mut ar = SiftF2AsPgReq::sub(6)
        .p(0, pin.cast())
        .p(1, unsafe { ptr_off_mut(c, 16) })
        .p(2, unsafe { ptr_off_mut(c, 8) });
    if unsafe { f2_op_err(5, &mut ar, err) } != SiftStatus::Ok {
        return 0;
    }
    let s: *mut c_void = unsafe { rd_off(os, 0) };
    unsafe { wr_off(s, 80, d) }; // s->part = d
    let mut sr = SiftF2AsPgReq::sub(10)
        .p(0, unsafe { rd_off(os, 8) })
        .p(1, unsafe { (*pin).part.cast() })
        .p(2, unsafe { rd_off(os, 32) })
        .p(3, unsafe { ptr_off_mut(s, 176) })
        .p(4, unsafe { ptr_off_mut(s, 2576) })
        .p(5, unsafe { ptr_off_mut(c, 320) })
        .p(6, pcx.cast());
    let nspans = if unsafe { f2_op_err(8, &mut sr, err) } == SiftStatus::Ok {
        sr.i32s[1]
    } else {
        0
    };
    unsafe { wr_off(c, 464, nspans) };
    nspans
}
pub unsafe fn sift_f2as_pg_ord_part_slot_open(
    os: *mut c_void,
    c: *mut c_void,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    mver: u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(25)
        .p(0, unsafe { rd_off(os, 8) })
        .p(1, unsafe { rd_off(os, 0) })
        .p(2, unsafe { ptr_off_mut(c, 568) })
        .p(3, unsafe { rd_off(os, 40) })
        .p(4, e.cast_mut().cast())
        .p(5, tv.cast_mut().cast())
        .p(6, unsafe { rd_off(c, 8) })
        .p(7, unsafe { rd_off(os, 16) })
        .p(8, unsafe { ptr_off_mut(c, 48) })
        .u64v(0, mver);
    unsafe { f2_ext_err(3, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
pub unsafe fn sift_f2as_pg_pin_slot_detach(slot: *mut c_void, pin: *mut c_void) {
    unsafe {
        sift_f2_pin_slot_detach(slot);
        (*pin.cast::<CSiftF2PartPin>()).ext_holds -= 1;
        sift_f2_pin_release(pin.cast());
    }
}
pub unsafe fn sift_f2as_pg_active_snap(err: *mut SiftErrBuf) -> *mut c_void {
    let mut r = SiftF2AsPgReq::sub(2);
    let _ = unsafe { f2_ext_err(2, &mut r, err) };
    r.p[1]
}
pub unsafe fn sift_f2as_pg_tupdesc_byval(td: *const c_void, att_idx: c_int) -> bool {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 11;
    r.i32s[1] = att_idx;
    r.p[0] = td.cast_mut();
    let _ = unsafe { f2_ext_err(0, &mut r, &mut eb) };
    r.b[0]
}
pub unsafe fn sift_f2as_pg_compile_preds(
    s: *mut c_void,
    schema: *const CSiftColSchema,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(22)
        .p(0, s)
        .p(1, schema.cast_mut().cast());
    let _ = unsafe { f2_ext_err(3, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_scan_plan_get(
    rel: *mut c_void,
    s: *mut c_void,
    plo_out: *mut c_int,
    phi_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut r = SiftF2AsPgReq::sub(4).p(0, rel).p(1, s);
    if unsafe { f2_ext_err(3, &mut r, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    let plan = r.p[2];
    let has_lo: bool = unsafe { rd_off(s, 176 + 1768) };
    let has_hi: bool = unsafe { rd_off(s, 176 + 1769) };
    let lo = if has_lo {
        unsafe { ptr_off_mut(s, 176 + 1688) }
    } else {
        ptr::null_mut()
    };
    let hi = if has_hi {
        unsafe { ptr_off_mut(s, 176 + 1728) }
    } else {
        ptr::null_mut()
    };
    let mut r1 = SiftF2AsPgReq::sub(5).b(0, true).p(0, plan).p(1, lo);
    let _ = unsafe { f2_ext_err(3, &mut r1, err) };
    let plo = r1.i32s[1];
    let mut r2 = SiftF2AsPgReq::sub(5)
        .b(0, false)
        .i(2, plo)
        .p(0, plan)
        .p(1, hi);
    let _ = unsafe { f2_ext_err(3, &mut r2, err) };
    unsafe {
        *plo_out = plo;
        *phi_out = r2.i32s[1];
    }
    plan
}
pub unsafe fn sift_f2as_pg_scan_sort_drain_begin(s: *mut c_void, err: *mut SiftErrBuf) {
    unsafe {
        crate::f2::agg::compat::f2_source::preagg_ord::f2_sort_begin_err(s, ptr::null(), err)
    };
    if crate::f2::agg::compat::f2_source::err_failed(err) {
        return;
    }
    let cbs = unsafe { cbs_main() };
    let mut r = SiftF2AsPgReq::sub(21).p(0, s).p(1, cbs[11]);
    let _ = unsafe { f2_ext_err(3, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_scan_sort_end_pg(
    sort: *mut c_void,
    put: *mut c_void,
    get: *mut c_void,
    err: *mut SiftErrBuf,
) {
    unsafe { sift_f2as_pg_tuplesort_op(sort, 4, err) };
    let mut r = SiftF2AsPgReq::sub(4).p(0, put);
    let _ = unsafe { f2_ext_err(0, &mut r, err) };
    r.p[0] = get;
    let _ = unsafe { f2_ext_err(0, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_scan_survey(scan: *mut c_void, err: *mut SiftErrBuf) -> u64 {
    let s: *mut c_void = unsafe { rd_off(scan, 56) };
    unsafe { wr_off(s, 4038, true) };
    let mut ctx = [0u64; 32];
    unsafe { sift_f2as_pg_scan_errctx(scan, ctx.as_mut_ptr().cast(), true) };
    unsafe { sift_f2as_pg_scan_prepare_run(scan, s, err) };
    if !crate::f2::agg::compat::f2_source::err_failed(err) {
        unsafe { sift_f2as_pg_scan_collect(scan, s, err) };
    }
    unsafe { sift_f2as_pg_scan_errctx(scan, ctx.as_mut_ptr().cast(), false) };
    if crate::f2::agg::compat::f2_source::err_failed(err) {
        0
    } else {
        unsafe { rd_off(s, 4040) }
    }
}

/* ---- preagg_live_elem pure-Rust helpers (migrated from f2_agg_pg_f2as.c) ---- */

pub unsafe fn sift_r3_pg_live_elem_is_group_replace(p: *const c_void) -> bool {
    let flags: u8 = unsafe { rd_off(p, 4) }; // SiftColDeltaPatch.flags
    (flags & 0x20) != 0 // SIFT_CDCOL_GROUP_REPLACE == (1 << 5)
}
pub unsafe fn sift_r3_pg_live_elem_part_ncols(o: *const CSiftF2GranOffer) -> c_int {
    let part = unsafe { (*o).part.cast::<CSiftPart>() };
    unsafe { (*part).hdr.ncols as c_int }
}
pub unsafe fn sift_r3_pg_live_elem_pag_cell_size(cd: *const CSiftPreaggCubeDesc) -> u32 {
    unsafe { pag_cell_size(&*cd) as u32 }
}
pub unsafe fn sift_r3_pg_live_elem_walk_group(
    p: *const c_void,
    cb: unsafe extern "C" fn(
        u16,
        u32,
        bool,
        u32,
        u32,
        *const crate::agg_core::exec::f2_proj::CSiftCell,
        *mut c_void,
    ),
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(4)
        .p(0, p.cast_mut())
        .p(1, (cb as *const ()).cast_mut().cast())
        .p(2, ctx);
    let _ = unsafe { f2_op_err(6, &mut r, err) };
}
pub unsafe fn sift_r3_pg_live_elem_walk_row_patches(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    row: u16,
    cb: unsafe extern "C" fn(
        u16,
        u32,
        bool,
        u32,
        u32,
        *const crate::agg_core::exec::f2_proj::CSiftCell,
        *mut c_void,
    ),
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(5)
        .u(0, u32::from(row))
        .p(0, unsafe { (*o).patch.cast_mut() })
        .p(1, o.cast_mut().cast())
        .p(2, cd.cast_mut().cast())
        .p(3, (cb as *const ()).cast_mut().cast())
        .p(4, ctx);
    let _ = unsafe { f2_op_err(6, &mut r, err) };
}
pub unsafe fn sift_r3_pg_live_elem_point_str(
    v: *const c_void,
    leaf: c_int,
    row: u16,
    out: *mut CSiftStrCell,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(2)
        .i(1, 10)
        .i(2, leaf)
        .u(0, u32::from(row))
        .p(0, v.cast_mut())
        .p(1, out.cast());
    let _ = unsafe { f2_op_err(7, &mut r, err) };
}
pub unsafe fn sift_r3_pg_live_elem_point_int(
    v: *const c_void,
    leaf: c_int,
    row: u16,
    val_out: *mut i64,
    isnull_out: *mut bool,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(2)
        .i(1, 11)
        .i(2, leaf)
        .u(0, u32::from(row))
        .p(0, v.cast_mut())
        .p(1, val_out.cast())
        .p(2, isnull_out.cast());
    let _ = unsafe { f2_op_err(7, &mut r, err) };
}
pub unsafe fn sift_r3_pg_live_elem_enum_add(
    cd: *const CSiftPreaggCubeDesc,
    grp: *mut CSiftPreaggGroupHdr,
    bytes: *const c_char,
    len: u32,
    eslot_out: *mut c_int,
) -> bool {
    let ee = unsafe { pag_fact_enum(&*cd, grp).cast_mut().cast::<c_void>() };
    let slice = if len == 0 || bytes.is_null() {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(bytes.cast::<u8>(), len as usize) }
    };
    let h = pag_enum_hash(slice);
    for s in 0..4usize {
        let eh: u64 = unsafe { rd_off(ee, s * 8) };
        if eh == h || eh == 0 {
            let ec: u32 = unsafe { rd_off(ee, 32 + s * 4) };
            unsafe {
                wr_off(ee, s * 8, h);
                wr_off(ee, 32 + s * 4, ec + 1);
                *eslot_out = s as c_int;
            }
            return true;
        }
    }
    false
}
unsafe fn live_note_bin(
    cd: *const CSiftPreaggCubeDesc,
    grp: *mut CSiftPreaggGroupHdr,
    m: c_int,
    bin_idx: usize,
    eslot: c_int,
) {
    let cdr = unsafe { &*cd };
    if i32::from(cdr.bin_meas) != m + 1 {
        return;
    }
    let bins = unsafe { pag_bins(cdr, grp).cast_mut().cast::<c_void>() };
    let c: u32 = unsafe { rd_off(bins, bin_idx * 4) };
    unsafe { wr_off(bins, bin_idx * 4, c + 1) };
    if eslot >= 0 && (cdr.flags & sift_abi::format::SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
        let nn = unsafe { pag_fact_enum_nn(cdr, grp).cast_mut().cast::<u32>() };
        unsafe { *nn.add(eslot as usize) += 1 };
    }
}
fn pag_fact_add_f8_rs(sum: &mut f64, comp: &mut f64, flags: &mut u32, n: u32, v: f64, is_f4: bool) {
    if v.is_nan() {
        *sum = if (*flags & SIFT_PM_HAS_NAN) != 0 {
            nan_fold(nan_next_table(), true, is_f4, *sum, v)
        } else {
            v
        };
        *flags |= SIFT_PM_HAS_NAN;
    } else if (*flags & SIFT_PM_HAS_NAN) != 0 {
        return;
    } else if v.is_infinite() {
        *flags |= if v > 0.0 {
            SIFT_PM_HAS_PINF
        } else {
            SIFT_PM_HAS_NINF
        };
    } else if (*flags & SIFT_PM_SUM_OVERFLOW) != 0 {
        *sum += v / f64::from(n) - *sum / f64::from(n);
    } else {
        let t = *sum + v;
        if t.is_finite() {
            *comp += if sum.abs() >= v.abs() {
                (*sum - t) + v
            } else {
                (v - t) + *sum
            };
            *sum = t;
        } else {
            let n1 = f64::from(n - 1);
            let mean = *sum / n1 + *comp / n1;
            *sum = mean + (v / f64::from(n) - mean / f64::from(n));
            *comp = 0.0;
            *flags |= SIFT_PM_SUM_OVERFLOW;
        }
    }
}
#[inline]
unsafe fn load_pm(p: *const c_void) -> PreaggMeasure {
    unsafe {
        PreaggMeasure {
            count_nonnull: rd_off(p, 0),
            flags: rd_off(p, 8),
            scale_or_special: rd_off(p, 12),
            words: [rd_off(p, 16), rd_off(p, 24), rd_off(p, 32), rd_off(p, 40)],
        }
    }
}

#[inline]
unsafe fn store_pm(p: *mut c_void, pm: &PreaggMeasure) {
    unsafe {
        wr_off(p, 0, pm.count_nonnull);
        wr_off(p, 8, pm.flags);
        wr_off(p, 12, pm.scale_or_special);
        wr_off(p, 16, pm.words[0]);
        wr_off(p, 24, pm.words[1]);
        wr_off(p, 32, pm.words[2]);
        wr_off(p, 40, pm.words[3]);
    }
}

pub unsafe fn sift_r3_pg_live_elem_meas_add_f8(
    cd: *const CSiftPreaggCubeDesc,
    grp: *mut CSiftPreaggGroupHdr,
    m: c_int,
    fv: f64,
    is_f4: bool,
    eslot: c_int,
    facts_buf: *mut c_void,
) {
    unsafe {
        let pm_p = pag_measure(grp, m).cast_mut().cast::<c_void>();
        let mut pm = load_pm(pm_p);
        measure_add_f8_exact(&mut pm, fv, is_f4, nan_next_table());
        store_pm(pm_p, &pm);
        let b = pag_bin_f8((*cd).bin_cut, fv);
        live_note_bin(cd, grp, m, b, eslot);
        if !facts_buf.is_null() {
            let mu = m as usize;
            let cnt: u32 = rd_off::<u32>(facts_buf, mu * 4) + 1;
            wr_off(facts_buf, mu * 4, cnt);
            let mut sum: f64 = rd_off(facts_buf, 128 + mu * 8);
            let mut comp: f64 = rd_off(facts_buf, 256 + mu * 8);
            let mut fl: u32 = rd_off(facts_buf, 64 + mu * 4);
            pag_fact_add_f8_rs(&mut sum, &mut comp, &mut fl, cnt, fv, is_f4);
            wr_off(facts_buf, 128 + mu * 8, sum);
            wr_off(facts_buf, 256 + mu * 8, comp);
            wr_off(facts_buf, 64 + mu * 4, fl);
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pg_live_elem_meas_add_i64(
    cd: *const CSiftPreaggCubeDesc,
    grp: *mut CSiftPreaggGroupHdr,
    m: c_int,
    iv: i64,
    is_num64: bool,
    scale: i16,
    eslot: c_int,
    facts_buf: *mut c_void,
) {
    unsafe {
        let pm_p = pag_measure(grp, m).cast_mut().cast::<c_void>();
        let mut pm = load_pm(pm_p);
        pm.add_i64(iv);
        if is_num64 {
            pm.flags |= 32u32; // SIFT_PM_IS_NUM64 == (1 << 5)
            pm.scale_or_special = scale as u32;
        }
        store_pm(pm_p, &pm);
        let b = pag_bin_i64((*cd).bin_cut, iv);
        live_note_bin(cd, grp, m, b, eslot);
        if !facts_buf.is_null() {
            let mu = m as usize;
            let hi: i64 = rd_off(facts_buf, 512 + mu * 8);
            let lo: u64 = rd_off(facts_buf, 384 + mu * 8);
            let sum = ((i128::from(hi) << 64) | i128::from(lo)).wrapping_add(i128::from(iv));
            wr_off(facts_buf, 512 + mu * 8, (sum >> 64) as i64);
            wr_off(facts_buf, 384 + mu * 8, sum as u64);
            let cnt: u32 = rd_off(facts_buf, mu * 4);
            wr_off(facts_buf, mu * 4, cnt + 1);
        }
    }
}
pub unsafe fn sift_r3_pg_live_elem_finish_facts(
    cd: *const CSiftPreaggCubeDesc,
    grp: *mut CSiftPreaggGroupHdr,
    facts_buf: *const c_void,
) {
    unsafe {
        let cdr = &*cd;
        let fc_ptr = grp.cast::<u8>().add(pag_fact_off(cdr)).cast::<u64>();
        *fc_ptr += 1;
        let nm = usize::from(cdr.nmeasures);
        for m in 0..nm {
            let cnt: u32 = rd_off(facts_buf, m * 4);
            if cnt == 0 {
                continue;
            }
            let mk = cdr.meas_kind[m];
            let favg = if mk >= 3 {
                let fl: u32 = rd_off(facts_buf, 64 + m * 4);
                let sum: f64 = rd_off(facts_buf, 128 + m * 8);
                let comp: f64 = rd_off(facts_buf, 256 + m * 8);
                if (fl & SIFT_PM_HAS_NAN) != 0 {
                    f64::from_bits(sum.to_bits() | (1u64 << 51))
                } else if (fl & SIFT_PM_HAS_PINF) != 0 && (fl & SIFT_PM_HAS_NINF) != 0 {
                    f64::INFINITY - f64::INFINITY
                } else if (fl & (SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF)) != 0 {
                    if (fl & SIFT_PM_HAS_PINF) != 0 {
                        f64::INFINITY
                    } else {
                        f64::NEG_INFINITY
                    }
                } else if (fl & SIFT_PM_SUM_OVERFLOW) != 0 {
                    sum
                } else {
                    sum / f64::from(cnt) + comp / f64::from(cnt)
                }
            } else {
                let hi: i64 = rd_off(facts_buf, 512 + m * 8);
                let lo: u64 = rd_off(facts_buf, 384 + m * 8);
                let sum = (i128::from(hi) << 64) | i128::from(lo);
                (sum as f64) / f64::from(cnt)
            };
            let fpm_p = pag_fact_meas(cdr, grp, m as c_int)
                .cast_mut()
                .cast::<c_void>();
            let mut fpm = load_pm(fpm_p);
            measure_add_f8_exact(&mut fpm, favg, mk == 3, nan_next_table());
            store_pm(fpm_p, &fpm);
            if usize::from(cdr.bin_meas) == m + 1 {
                let b = pag_bin_f8(cdr.bin_cut, favg);
                let fb = pag_fact_bins(cdr, grp).cast_mut().cast::<c_void>();
                let c: u32 = rd_off(fb, b * 4);
                wr_off(fb, b * 4, c + 1);
            }
        }
    }
}

/* ---- Map dim & dyn preds leaves (for agg_qual_dim.rs) ---- */

pub unsafe fn sift_f2as_pg_scan_set_dyn_preds(
    scan: *mut c_void,
    d: *const c_void,
    nd: c_int,
    _err: *mut SiftErrBuf,
) {
    unsafe { sift_f2_scan_set_dyn_preds(scan, d.cast(), nd) };
}
pub unsafe fn sift_f2as_pg_map_em_out(m: *const c_void) -> *const *const CSiftVec {
    let u: *const c_void = unsafe { rd_off(m, 0) };
    unsafe { rd_off(u, 43_064 + 144) }
}
pub unsafe fn sift_f2as_pg_pgexpr_eval(
    pg: *mut c_void,
    in_vecs: *const *const CSiftVec,
    bs: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(17)
        .i(1, 2)
        .p(0, pg)
        .p(1, in_vecs.cast_mut().cast())
        .p(2, bs);
    let _ = unsafe { f2_op_err(12, &mut r, err) };
}
