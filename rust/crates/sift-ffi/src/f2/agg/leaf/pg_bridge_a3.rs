//! Rust leaf bridge adapters (Part A3: Frontier, Prefetch, Small, Plan, Store-schema)
//! backed by `sift_f2as_pg_op` and `sift_f2as_pg_ext_op`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg_core::exec::CSiftVec;
use crate::agg_core::exec::f2_bridge_stream::sift_f2_tid_range_excludes;
use crate::agg_plan_ffi::filter_adapt::sift_afilt_dense;
use crate::f2::agg::compat::f2_source::pg_bridge_a::{
    sift_f2as_pg_err_raise, sift_f2as_pg_pin_aux, sift_r3_pg_list_len, sift_r3_pg_list_nth,
};
use crate::f2::agg::compat::f2_source::pg_leaf::CSiftStoreScanOpts;
use crate::f2::agg::compat::f2_source::pg_req::{
    SiftF2AsPgReq, cbs_ext, cbs_main, f2_ext_err, f2_mcxt_create, f2_mcxt_switch, f2_op_err,
    f2_palloc_in, f2_rel_close, f2_rel_open, ptr_off_mut, rd_off, wr_off,
};
use crate::f2_source::scan_fetch_part::sift_f2_scan_set_scope_router;
use crate::f2_storage::key_plan_probe::sift_key_plan_overlaps;
use crate::f2_storage::store::scan::sift_f2_store_morsel_set_cdview;
use crate::f2_storage::store::scan_rows::sift_store_pred_likely_selective;
use crate::f2d_storage_ffi::abi::CColDef;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_root_scan_ffi::par::{
    sift_f2_scan_morsel_set_cdview, sift_f2_scan_morsel_set_view,
};
use crate::f2e_f2agg_ffi::colstat::sift_agg_vis_set_sparse;
use crate::flip7_core_root::tidbridge_probe::sift_tidbridge_granule_may_match;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;

#[inline]
unsafe fn scan_mask_empty_rs(mask: *const u64, nrows: c_int) -> bool {
    let words = ((nrows.max(0) as usize) + 63) / 64;
    for w in 0..words {
        if unsafe { *mask.add(w) } != 0 {
            return false;
        }
    }
    true
}

pub unsafe fn sift_f2as_pg_stat_add(kind: c_int, n: u64) {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 7;
    r.i32s[1] = kind;
    r.u64s[0] = n;
    let _ = unsafe { f2_ext_err(2, &mut r, &mut eb) };
}
pub unsafe fn sift_f2as_pg_stride_sub_count(km: *const c_void, g: u32) -> u32 {
    unsafe {
        let has_sub: bool = rd_off(km, 16);
        let ngran: u32 = rd_off(km, 8);
        if !has_sub || g >= ngran {
            return 0;
        }
        let off: *const u32 = rd_off(km, 32);
        *off.add(g as usize + 1) - *off.add(g as usize)
    }
}
pub unsafe fn sift_f2as_pg_stride_sub_overlaps(
    plan: *const c_void,
    km: *const c_void,
    g: u32,
    i: u32,
    kb: u8,
) -> bool {
    unsafe {
        let off: *const u32 = rd_off(km, 32);
        let base: *const u8 = rd_off(km, 40);
        let stride: u32 = rd_off(km, 28);
        let key_bytes: u8 = rd_off(km, 13);
        let lo = base.add((*off.add(g as usize) + i) as usize * stride as usize);
        let hi = lo.add(usize::from(key_bytes));
        sift_key_plan_overlaps(plan.cast(), lo, hi, kb)
    }
}
pub unsafe fn sift_f2as_pg_stride_sub_time(
    km: *const c_void,
    g: u32,
    i: u32,
    tmin: *mut i64,
    tmax: *mut i64,
) -> bool {
    unsafe {
        let has_sub: bool = rd_off(km, 16);
        let sub_time_col: u16 = rd_off(km, 20);
        if !has_sub || sub_time_col == 0 {
            return false;
        }
        let off: *const u32 = rd_off(km, 32);
        let base: *const u8 = rd_off(km, 40);
        let stride: u32 = rd_off(km, 28);
        let key_bytes: u8 = rd_off(km, 13);
        let p = base
            .add((*off.add(g as usize) + i) as usize * stride as usize)
            .add(usize::from(key_bytes) * 2);
        *tmin = ptr::read_unaligned(p.cast::<i64>());
        *tmax = ptr::read_unaligned(p.add(8).cast::<i64>());
        true
    }
}
pub unsafe fn sift_f2as_pg_stride_read_tstride(
    rel: *mut c_void,
    part: *const c_void,
    g: u32,
    nrows: c_int,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> *mut sift_abi::ffi::CSiftTimeStride {
    let mut r = SiftF2AsPgReq::sub(15)
        .p(0, rel)
        .p(1, part.cast_mut().cast())
        .u(0, g);
    if unsafe { f2_op_err(5, &mut r, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let n = r.i32s[1];
    unsafe { *n_out = n };
    if n != (nrows + 255) / 256 {
        let pgen: u64 = unsafe { rd_off(part.cast(), 16) };
        let msg =
            std::ffi::CString::new(format!("The time stride count does not match granule {g}."))
                .unwrap_or_default();
        unsafe { sift_f2as_pg_err_raise(1, rel, pgen, msg.as_ptr(), ptr::null(), err) };
        return ptr::null_mut();
    }
    r.p[2].cast()
}
pub unsafe fn sift_f2as_pg_frontier_unit_call(
    fn_cb: *const c_void,
    s: *mut c_void,
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    px: *const c_void,
    tv: *const CSiftPartTailView,
    mver: u64,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(11)
        .p(0, fn_cb.cast_mut())
        .p(1, s)
        .p(2, rel)
        .p(3, e.cast_mut().cast())
        .p(4, d.cast_mut().cast())
        .p(5, px.cast_mut())
        .p(6, tv.cast_mut().cast())
        .p(7, arg)
        .u64v(0, mver);
    let _ = unsafe { f2_ext_err(10, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_frontier_scan_span(
    rel: *mut c_void,
    s: *mut c_void,
    schema: *const c_void,
    pin: *mut c_void,
    pp: *const c_void,
    lo: u32,
    hi: u32,
    px: *const c_void,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(24)
        .p(0, rel)
        .p(1, s)
        .p(2, schema.cast_mut().cast())
        .p(3, pin.cast())
        .p(4, pp.cast_mut())
        .p(5, px.cast_mut())
        .p(6, snap)
        .u(0, lo)
        .u(1, hi);
    let _ = unsafe { f2_ext_err(3, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_store_pf_sel_info(
    p: *const c_void,
    dense_out: *mut bool,
    selective_out: *mut bool,
) {
    let s: *const c_void = unsafe { rd_off(p, 0) };
    let af = unsafe { crate::f2::agg::compat::f2_source::pg_req::ptr_off(s, 4264) };
    let dense = unsafe { sift_afilt_dense(af.cast()) };
    let gseen: u32 = unsafe { rd_off(s, 4312) };
    unsafe {
        *dense_out = dense;
        *selective_out = sift_store_pred_likely_selective(p.cast()) && (gseen == 0 || !dense);
    }
}
pub unsafe fn sift_f2as_pg_store_pf_remote_op(
    p: *mut c_void,
    cur_g: u32,
    close: bool,
    err: *mut SiftErrBuf,
) {
    let rpf: *mut c_void = unsafe { rd_off(p, 88) };
    if close {
        let mut r = SiftF2AsPgReq::sub(9).p(0, rpf);
        let _ = unsafe { f2_op_err(8, &mut r, err) };
        unsafe { wr_off(p, 88, ptr::null_mut::<c_void>()) };
    } else {
        let pin: *const CSiftF2PartPin = unsafe { rd_off(p, 48) };
        let part = unsafe { (*pin).part };
        let gdir = unsafe { (*pin).gdir };
        let gs = unsafe { sift_part_section(part.cast(), 3) }; // SEC_GRANULES == 3
        let ngran = unsafe { (*part).hdr.ngranules };
        let off = if !gs.is_null() && cur_g < ngran {
            let gs_off: u64 = unsafe { rd_off(gs.cast(), 8) };
            gs_off + u64::from(unsafe { (*gdir.add(cur_g as usize)).data_off })
        } else {
            0
        };
        let mut r = SiftF2AsPgReq::sub(8).p(0, rpf).u64v(0, off);
        let _ = unsafe { f2_op_err(8, &mut r, err) };
    }
}
pub unsafe fn sift_f2as_pg_store_pf_granule_wanted(
    p: *mut c_void,
    g: u32,
    err: *mut SiftErrBuf,
) -> bool {
    let s: *const c_void = unsafe { rd_off(p, 0) };
    let o: *const CSiftStoreScanOpts = unsafe { rd_off(s, 0) };
    let d: *const CSiftPartDesc = unsafe { rd_off(p, 32) };
    let pin: *mut CSiftF2PartPin = unsafe { rd_off(p, 48) };
    let hcd: bool = unsafe { rd_off(p, 113) };
    let pr: *mut c_void = unsafe { rd_off(p, 104) };
    let gd = unsafe { &*(*pin).gdir.add(g as usize) };
    let filter = unsafe { (*o).row_mask };
    let mask = if !filter.is_null() {
        let fn_p: *mut c_void = unsafe { rd_off(filter, 0) };
        let arg: *mut c_void = unsafe { rd_off(filter, 8) };
        let mut mr = SiftF2AsPgReq::sub(10)
            .p(0, fn_p)
            .p(1, arg)
            .u64v(0, unsafe { (*d).part_gen })
            .u(0, g);
        if unsafe { f2_ext_err(10, &mut mr, err) } != SiftStatus::Ok {
            return false;
        }
        mr.p[2].cast::<u64>()
    } else {
        ptr::null()
    };
    if !mask.is_null() && unsafe { scan_mask_empty_rs(mask, c_int::from(gd.nrows)) } {
        return false;
    }
    if unsafe {
        (*o).tid_range
            && sift_f2_tid_range_excludes((*o).tid_lo, (*o).tid_hi, hcd, gd.tid_min, gd.tid_max)
    } {
        return false;
    }
    let bridge = unsafe { (*o).bridge };
    if !bridge.is_null() {
        let tix = unsafe { sift_f2as_pg_pin_aux((*o).rel, pin, 2, 0, err) };
        if crate::f2::agg::compat::f2_source::err_failed(err) {
            return false;
        }
        let te = unsafe {
            &*tix
                .cast::<sift_abi::ffi::CSiftTidIndexEntry>()
                .add(g as usize)
        };
        if !unsafe {
            sift_tidbridge_granule_may_match(bridge.cast(), te.tid_min, te.tid_max, te.blk_bloom)
        } {
            return false;
        }
    }
    let decided: *mut u8 = unsafe { rd_off(pr, 480) };
    let exc: *mut u8 = unsafe { rd_off(pr, 488) };
    let mut prr = SiftF2AsPgReq::sub(27)
        .p(0, p)
        .u(0, g)
        .p(1, decided.cast())
        .p(2, exc.cast());
    if unsafe { f2_ext_err(9, &mut prr, err) } != SiftStatus::Ok || prr.i32s[1] != 0 {
        return false;
    }
    if mask.is_null() && unsafe { (*o).bound.is_null() && !(*o).gran_sink.is_null() } {
        let npreds = unsafe { (*o).npreds };
        if npreds > 0 {
            let offer_dec: *mut u8 = unsafe { rd_off(s, 4472) };
            unsafe { ptr::copy_nonoverlapping(decided, offer_dec, npreds as usize) };
        }
        let mut ar = SiftF2AsPgReq::sub(28).p(0, p).u(0, g);
        if unsafe { f2_ext_err(9, &mut ar, err) } != SiftStatus::Ok {
            return false;
        }
        let ans = ar.b[0];
        let nchk: u8 = unsafe { rd_off(pr, 336) };
        unsafe {
            wr_off(pr, 176 + usize::from(nchk) * 4, g);
            wr_off(pr, 304 + usize::from(nchk), ans);
            wr_off(pr, 336, nchk + 1);
        }
        return !ans;
    }
    true
}
pub unsafe fn sift_f2as_pg_store_pf_remote_emit(
    p: *mut c_void,
    spans: *const [u32; 2],
    nspans: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let s: *const c_void = unsafe { rd_off(p, 0) };
    let o: *const CSiftStoreScanOpts = unsafe { rd_off(s, 0) };
    let pin: *const CSiftF2PartPin = unsafe { rd_off(p, 48) };
    let part = unsafe { (*pin).part };
    let dir = unsafe { (*pin).gdir };
    let gs = unsafe { sift_part_section(part.cast(), 3) };
    if gs.is_null() {
        return false;
    }
    let mut rpf: *mut c_void = unsafe { rd_off(p, 88) };
    if rpf.is_null() {
        let mut or = SiftF2AsPgReq::sub(6)
            .p(0, unsafe { (*o).rel })
            .p(1, unsafe { rd_off(part.cast(), 176) });
        if unsafe { f2_op_err(8, &mut or, err) } != SiftStatus::Ok || or.p[2].is_null() {
            return false;
        }
        rpf = or.p[2];
        unsafe { wr_off(p, 88, rpf) };
    }
    let gs_off: u64 = unsafe { rd_off(gs.cast(), 8) };
    let ngran = unsafe { (*part).hdr.ngranules };
    #[repr(C)]
    #[derive(Copy, Clone, Default)]
    struct RawRange {
        off: u64,
        len: u32,
    }
    let mut raw = [RawRange::default(); 64];
    let mut nraw = 0usize;
    for i in 0..nspans.max(0) as usize {
        if nraw >= raw.len() {
            break;
        }
        let sp = unsafe { *spans.add(i) };
        let mut g = sp[0];
        while g < sp[1] && nraw < raw.len() {
            if g < ngran {
                let gd = unsafe { &*dir.add(g as usize) };
                if gd.data_len > 0 {
                    raw[nraw] = RawRange {
                        off: gs_off + u64::from(gd.data_off),
                        len: gd.data_len,
                    };
                    nraw += 1;
                }
            }
            g += 1;
        }
    }
    if nraw == 0 {
        return false;
    }
    let mut er = SiftF2AsPgReq::sub(7)
        .i(1, nraw as c_int)
        .p(0, rpf)
        .p(1, raw.as_mut_ptr().cast());
    unsafe { f2_op_err(8, &mut er, err) == SiftStatus::Ok }
}

/* ---- Small / Plan / Store-schema leaves ---- */

pub unsafe fn sift_f2as_pg_cpu_operator_cost() -> f64 {
    unsafe { cbs_ext().f64s[3] }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_price_preagg_setup(
    root: *mut c_void,
    rel: *mut c_void,
    base: u32,
    spec: *mut c_void,
    scan: *const c_void,
    groups: f64,
    path: *mut c_void,
    rows_out: *mut f64,
    scan_rows_out: *mut f64,
    has_derived_out: *mut bool,
    open_cost_out: *mut f64,
    startup_out: *mut f64,
    emit_out: *mut f64,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(7)
        .ps(&[root, rel, spec, scan.cast_mut(), path])
        .u(0, base)
        .f64v(0, groups);
    if unsafe { f2_op_err(12, &mut r, err) } == SiftStatus::Ok {
        unsafe {
            *rows_out = r.f64s[0];
            *scan_rows_out = r.f64s[1];
            *startup_out = r.f64s[2];
            *emit_out = r.f64s[3];
            *has_derived_out = r.b[0];
            if r.b[0] {
                *open_cost_out = f64::from_bits(r.u64s[0]);
            }
        }
    }
}
pub unsafe fn sift_f2as_pg_two_fanout_arm(
    ctxs: *mut c_void,
    idx: c_int,
    lead_idx: c_int,
    arms: *mut c_void,
    col_idx: *mut c_int,
    view: *const crate::f2::agg::compat::f2_source::agg_small::CSiftF2ExtBatch,
    err: *mut SiftErrBuf,
) {
    let ctx_i = unsafe { ptr_off_mut(ctxs, (idx as usize) * 123_360) };
    let ctx_l = unsafe { ptr_off_mut(ctxs, (lead_idx as usize) * 123_360) };
    let u: *mut c_void = unsafe { rd_off(ctx_i, 8) };
    let u_lead: *mut c_void = unsafe { rd_off(ctx_l, 8) };
    let saved_pcol: *mut c_int = unsafe { rd_off(u, 43_488) };
    unsafe {
        crate::f2::agg::compat::f2_source::two_fold::par_batch::two_preagg_batch_flush_rs(
            &mut *ctx_i.cast(),
            err,
        );
    }
    if crate::f2::agg::compat::f2_source::err_failed(err) {
        return;
    }
    let arm_i = unsafe {
        ptr_off_mut(
            arms,
            (idx as usize)
                * core::mem::size_of::<
                    crate::f2::agg::compat::f2_source::two_core::abi::CSiftTwoSharedArm,
                >(),
        )
    };
    unsafe {
        (*(arm_i.cast::<crate::f2::agg::compat::f2_source::two_core::abi::CSiftTwoSharedArm>()))
            .has_l0_overlay = true;
        let pull_l: *mut c_void = rd_off(u_lead, 43_304);
        wr_off(u, 43_304, pull_l);
        wr_off(u, 43_488, col_idx);
    }
    let mut r = SiftF2AsPgReq::sub(10).p(0, u).p(1, view.cast_mut().cast());
    let _ = unsafe { f2_op_err(12, &mut r, err) };
    unsafe {
        wr_off(u, 43_488, saved_pcol);
        wr_off(u, 43_304, ptr::null_mut::<c_void>());
    }
}
pub unsafe fn sift_f2as_pg_dlp_mvcc_ok(
    dlp: *mut c_void,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(11).p(0, dlp).p(1, snap);
    unsafe { f2_op_err(12, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
pub unsafe fn sift_f2as_pg_dlp_unlock(dlp: *mut c_void, err: *mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(12).p(0, dlp);
    let _ = unsafe { f2_op_err(12, &mut r, err) };
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_agg_scan_plan_op(
    op: c_int,
    s_p: *mut c_void,
    ptr_a: *const c_void,
    arg_u: usize,
    fn_p: *const c_void,
    ptr_b: *mut c_void,
    err: *mut SiftErrBuf,
) {
    if op == 0 {
        let vis = unsafe { ptr_off_mut(s_p, 5088) };
        let scan: *mut c_void = unsafe { rd_off(s_p, 5384) };
        if !ptr_a.is_null() {
            unsafe { sift_agg_vis_set_sparse(vis, arg_u != 0) };
        }
        unsafe { sift_f2_scan_set_scope_router(scan, ptr_a) };
    } else if op == 1 {
        let mut r = SiftF2AsPgReq::sub(5)
            .p(0, unsafe { rd_off(s_p, 5384) })
            .u64v(0, arg_u as u64)
            .p(1, fn_p.cast_mut())
            .p(2, ptr_b);
        let _ = unsafe { f2_op_err(9, &mut r, err) };
    } else if op == 2 {
        let _ = unsafe {
            crate::f2::agg::compat::f2_source::proj_host_store::sift_r3_rs_f2_store_par_stream(
                s_p,
                arg_u,
                fn_p,
                ptr_b,
                ptr::null_mut(),
                err,
            )
        };
    } else if op == 3 {
        let cx: *mut c_void = unsafe { rd_off(s_p, 5056) };
        let scan: *mut c_void = unsafe { rd_off(s_p, 5384) };
        let leaves: *mut c_void = unsafe { rd_off(s_p, 5408) };
        let nleaves: c_int = unsafe { rd_off(s_p, 5416) };
        let old = unsafe { f2_mcxt_switch(cx) };
        let px = if !fn_p.is_null() {
            let mut pr = SiftF2AsPgReq::sub(3).p(0, fn_p.cast_mut()).p(1, ptr_b);
            let _ = unsafe { f2_op_err(5, &mut pr, err) };
            pr.p[2]
        } else {
            let mut sr = SiftF2AsPgReq::sub(4)
                .p(0, ptr_a.cast_mut())
                .i(1, arg_u as c_int);
            let _ = unsafe { f2_op_err(4, &mut sr, err) };
            sr.p[1]
        };
        if !crate::f2::agg::compat::f2_source::err_failed(err) {
            let cbs = unsafe { cbs_main() };
            let mut mr = SiftF2AsPgReq::sub(3)
                .p(0, scan)
                .p(1, cbs[2])
                .p(2, s_p)
                .p(3, leaves)
                .i(1, nleaves)
                .p(4, px);
            if unsafe { f2_op_err(9, &mut mr, err) } == SiftStatus::Ok && !ptr_a.is_null() {
                unsafe { sift_f2_scan_morsel_set_view(scan, ptr_a.cast()) };
            }
        }
        let _ = unsafe { f2_mcxt_switch(old) };
    } else if op == 4 {
        let mut r = SiftF2AsPgReq::sub(12)
            .p(0, s_p)
            .p(1, fn_p.cast_mut())
            .p(2, ptr_b);
        let _ = unsafe { f2_op_err(9, &mut r, err) };
    } else if op == 5 {
        if arg_u != 0 {
            unsafe { sift_f2_scan_morsel_set_cdview(rd_off(s_p, 5384), fn_p, ptr_b) };
        } else {
            unsafe { sift_f2_store_morsel_set_cdview(rd_off(s_p, 5392), fn_p.cast_mut(), ptr_b) };
        }
    } else if op == 6 {
        if arg_u == 0 {
            let mut r = SiftF2AsPgReq::sub(4)
                .p(0, unsafe { rd_off(s_p, 5384) })
                .p(1, ptr_b);
            let _ = unsafe { f2_op_err(9, &mut r, err) };
        } else if arg_u == 1 {
            let refs = unsafe { f2_palloc_in(ptr::null_mut(), 456, false, err) };
            if !crate::f2::agg::compat::f2_source::err_failed(err) {
                unsafe {
                    ptr::write_bytes(ptr_b.cast::<u8>(), 0, 56);
                    wr_off(ptr_b, 0, refs);
                    wr_off(ptr_b, 8, 456usize);
                }
            }
        } else {
            let _ = unsafe {
                crate::f2::agg::compat::f2_source::proj_host_store::sift_r3_rs_f2_store_par_plan(
                    rd_off(s_p, 5392),
                    ptr_b,
                    err,
                )
            };
        }
    } else {
        let mut r = SiftF2AsPgReq::sub(11).p(0, s_p).p(1, ptr_a.cast_mut());
        let _ = unsafe { f2_op_err(9, &mut r, err) };
    }
}
pub unsafe fn sift_f2as_pg_inj_pgexpr_inputs(
    spec: *const c_void,
    drv: *const c_void,
    cols_out: *mut u8,
    nin_out: *mut c_int,
    err: *mut SiftErrBuf,
) {
    let mut item = vec![0u8; 11_280];
    let mut r = SiftF2AsPgReq::sub(17)
        .i(1, 3)
        .p(0, spec.cast_mut())
        .p(1, drv.cast_mut())
        .p(2, item.as_mut_ptr().cast());
    if unsafe { f2_op_err(12, &mut r, err) } == SiftStatus::Ok {
        let nin: c_int = unsafe { rd_off(item.as_ptr().cast(), 12) };
        unsafe {
            *nin_out = nin;
            let nbytes = (nin.max(0) as usize) * 44; // sizeof(SiftAggCol)
            ptr::copy_nonoverlapping(item.as_ptr().add(16), cols_out, nbytes);
        }
    }
}
pub unsafe fn sift_f2as_pg_inj_elem_eval_batch(
    eev: *mut c_void,
    v0: *const CSiftVec,
    cnt: u32,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(17)
        .i(1, 4)
        .u(0, cnt)
        .p(0, eev)
        .p(1, v0.cast_mut().cast())
        .p(2, keep.cast());
    let _ = unsafe { f2_op_err(12, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_inj_run_derive(
    spec: *const c_void,
    em: *mut c_void,
    k: c_int,
    cnt: u32,
    err: *mut SiftErrBuf,
) {
    let kind: c_int = unsafe { rd_off(spec, 6944 + (k as usize) * 296) };
    let mut r = SiftF2AsPgReq::sub(17)
        .i(1, if kind == 7 { 5 } else { 6 })
        .i(2, k)
        .u(0, cnt)
        .p(0, em);
    let _ = unsafe { f2_op_err(12, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_max_scale() -> c_int {
    unsafe { cbs_ext().i32s[1] }
}
pub unsafe fn sift_f2as_pg_col_def_datum_ok(
    d: *const crate::f2_part_l0_ffi::zone_verdict::SiftColDef,
    nleaves: c_int,
) -> bool {
    use sift_abi::col::*;
    unsafe {
        let cd = &*d.cast::<CColDef>();
        let arrlen_head =
            cd.r#type == SIFT_COLT_VARLENA && cd.lanes == 2 && (cd.flags & 0x0004) == 0;
        let has_shape = cd.lane == 0 && cd.r#type == SIFT_COLT_VARLENA && (cd.flags & 0x0004) != 0;
        let vlanes = if arrlen_head || has_shape || cd.lanes < 2 {
            1
        } else {
            c_int::from(cd.lanes)
        };
        let derived_or_noimg = (cd.flags & (0x0002 | 0x0020 | 0x0008)) != 0;
        if cd.lane != 0
            || cd.kind != SIFT_COLK_SCALAR
            || derived_or_noimg
            || cd.path.is_null()
            || *cd.path != 0
            || nleaves < vlanes
        {
            return false;
        }
        match cd.r#type {
            SIFT_COLT_MONEY | SIFT_COLT_TIME | SIFT_COLT_ENUM | SIFT_COLT_NUMERIC
            | SIFT_COLT_INTERVAL => true,
            SIFT_COLT_TEXT | SIFT_COLT_UUID | SIFT_COLT_BYTEA | SIFT_COLT_VARLENA
            | SIFT_COLT_MACADDR | SIFT_COLT_MACADDR8 | SIFT_COLT_TIMETZ | SIFT_COLT_OTHER => {
                cd.store == SIFT_COLS_STR
            }
            _ => false,
        }
    }
}
pub unsafe fn sift_f2as_pg_store_from_oid(
    relid: u32,
    is_table: bool,
    check_trusted: bool,
    trusted_out: *mut bool,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut r = SiftF2AsPgReq::sub(3).u(0, relid);
    if unsafe { f2_op_err(3, &mut r, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    let st = r.p[1];
    unsafe { *trusted_out = true };
    if check_trusted && is_table && !st.is_null() {
        let rel = unsafe { f2_rel_open(0, relid, 1, err) };
        if rel.is_null() {
            return ptr::null();
        }
        let mut tr = SiftF2AsPgReq::sub(6).p(0, rel).p(1, st);
        let ok = unsafe { f2_op_err(3, &mut tr, err) == SiftStatus::Ok };
        let _ = unsafe { f2_rel_close(0, rel, 1, err) };
        if ok {
            unsafe { *trusted_out = tr.u64s[0] == 0 };
        }
    }
    st
}
pub unsafe fn sift_f2as_pg_proj_sort_offered(rel: *const c_void) -> bool {
    let mut rr = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    rr.i32s[0] = 1;
    rr.p[0] = rel.cast_mut();
    let _ = unsafe { f2_ext_err(6, &mut rr, &mut eb) };
    let paths = rr.p[2];
    let target = unsafe { cbs_ext().p[4] };
    let n = unsafe { sift_r3_pg_list_len(paths) };
    for i in 0..n {
        let p = unsafe { sift_r3_pg_list_nth(paths, i) };
        let mut nr = SiftF2AsPgReq::sub(0).p(0, p);
        let _ = unsafe { f2_ext_err(6, &mut nr, &mut eb) };
        if nr.i32s[1] == 11 && nr.p[1] == target {
            return true;
        }
    }
    false
}
pub(crate) unsafe fn _keep_mcxt_create_used() {
    let _ = f2_mcxt_create;
}
