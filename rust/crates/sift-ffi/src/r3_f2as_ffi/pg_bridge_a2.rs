//! Rust leaf bridge adapters (Part A2: AggRead, AggTableArms, AggScanArms)
//! backed by `sift_f2as_pg_op` and `sift_f2as_pg_ext_op`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::{SiftErrBuf, SiftStatus};

use super::pg_bridge_a::{sift_f2as_pg_store_scan_close, sift_r3_pg_list_len, sift_r3_pg_list_nth};
use super::pg_leaf::{CF2Batch, CSiftStoreScanOpts};
use super::pg_req::{
    SiftF2AsPgReq, cbs_main, cbs_main2, f2_attr_info, f2_cat_name, f2_cur_mcxt, f2_ext_err,
    f2_ext1, f2_ext2, f2_op_err, f2_op_strat, f2_op1, f2_op2, f2_palloc_in, f2_pred_implied,
    f2_pstrdup, f2_rel_close, f2_rel_fields, f2_rel_open, f2_slot_op, f2_type_oid, ptr_off_mut,
    rd_off, wr_off,
};
use crate::agg_exec_f2_ffi::CSiftVec;
use crate::agg1_exec_ffi::group_filter_derive::sift_agg_group_set_filter_all_true;
use crate::f2_storage::store::scan::sift_f2_store_morsel_set_cdview;
use crate::f2d_storage_ffi::abi::{CColDef, CColPred};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2Rel, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartTailView,
    CSiftPartitionEntry, CSiftRowBuf,
};
use crate::f2d_storage_ffi::f2_root_scan_ffi::par::{
    sift_f2_scan_morsel_set_cdview, sift_f2_scan_morsel_set_view,
};
use crate::f2e_f2agg_ffi::colstat::{sift_agg_vis_ask_index, sift_agg_vis_set_sparse};
use crate::f2e_f2agg_ffi::preagg_filter::zone::sift_agg_filter_pred_zone_leaf;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::scan_fill_ffi::scan::sift_f2_agg_rows_bound_leaf;
use crate::f2e_f2agg_ffi::scan_zones::CSiftColPrune;
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::r3_aex_ffi::vet::sift_agg_vet_fence;
use crate::r3_f2as_ffi::scan_fetch_part::{sift_f2_scan_set_bound, sift_f2_scan_set_scope_router};

unsafe extern "C" {
    fn sift_col_delta_view_tail(
        plan: *const c_void,
        e: *const CSiftPartitionEntry,
    ) -> *const CSiftPartTailView;
    fn sift_agg_star_joins_none(star: *const c_void) -> bool;
    fn sift_agg_preagg_star_ok(spec: *const c_void) -> bool;
    fn sift_agg_par_window(par: *mut c_void) -> *mut c_void;
}

/* ---- AggRead / AggTableArms / AggScanArms / Frontier / Prefetch leaves ---- */

pub unsafe fn sift_f2as_pg_rel_open_pair(
    indexoid: u32,
    idx_out: *mut *mut c_void,
    heap_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(0).i(1, 1).i(2, 1).u(0, indexoid);
    if unsafe { f2_op_err(2, &mut r, err) } != SiftStatus::Ok {
        return;
    }
    let idx = r.p[0];
    unsafe { *idx_out = idx };
    let (_, ir) = unsafe { f2_rel_fields(idx, false, err) };
    let mut hr = SiftF2AsPgReq::sub(0).i(1, 1).i(2, 2).u(0, ir.u32s[1]);
    if unsafe { f2_op_err(2, &mut hr, err) } == SiftStatus::Ok {
        unsafe { *heap_out = hr.p[0] };
    }
}
pub unsafe fn sift_f2as_pg_rel_close_pair(
    idx: *mut c_void,
    heap: *mut c_void,
    dirty_rows: u64,
    err: *mut SiftErrBuf,
) {
    if dirty_rows > 0 {
        let mut sr = SiftF2AsPgReq::sub(6).i(1, 11).i64v(0, dirty_rows as i64);
        let _ = unsafe { f2_ext_err(2, &mut sr, err) };
    }
    let _ = unsafe { f2_rel_close(2, heap, 1, err) };
    let _ = unsafe { f2_rel_close(1, idx, 1, err) };
}
pub unsafe fn sift_f2as_pg_vet_begin(
    vet: *mut c_void,
    heap: *mut c_void,
    snap: *mut c_void,
    stats: *mut c_void,
    fence_ctx: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(0)
        .p(0, vet)
        .p(1, heap)
        .p(2, snap)
        .p(3, stats);
    if unsafe { f2_op_err(10, &mut r, err) } == SiftStatus::Ok && !fence_ctx.is_null() {
        let idx: *mut c_void = unsafe { rd_off(fence_ctx, 8) }; // F2AggCtx.index
        let cbs2 = unsafe { cbs_main2() };
        unsafe {
            sift_agg_vis_ask_index(vet, idx);
            sift_agg_vet_fence(vet.cast(), *(&raw const cbs2[0]).cast(), fence_ctx);
        }
    }
}
pub unsafe fn sift_f2as_pg_vet_end(vet: *mut c_void, err: *mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(1).p(0, vet);
    let _ = unsafe { f2_op_err(10, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_vet_mask(
    vet: *mut c_void,
    tid: *const u64,
    n: c_int,
    why: c_int,
    mask: *mut u64,
    err: *mut SiftErrBuf,
) -> u16 {
    let mut r = SiftF2AsPgReq::sub(2)
        .i(1, n)
        .i(2, why)
        .p(0, vet)
        .p(1, tid.cast_mut().cast())
        .p(2, mask.cast());
    if unsafe { f2_op_err(10, &mut r, err) } == SiftStatus::Ok {
        r.u32s[0] as u16
    } else {
        0
    }
}
pub unsafe fn sift_f2as_pg_vet_fetch(
    vet: *mut c_void,
    addr: u64,
    attnos: *const i16,
    n: c_int,
    vals: *mut u64,
    nl: *mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(3).p(0, vet).u64v(0, addr);
    if unsafe { f2_op_err(10, &mut r, err) } != SiftStatus::Ok || !r.b[0] {
        return false;
    }
    let slot: *mut c_void = unsafe { rd_off(vet, 24) }; // SiftAggVet.slot
    for i in 0..n.max(0) as usize {
        let mut sr = SiftF2AsPgReq::sub(7)
            .p(0, slot)
            .i(1, i32::from(unsafe { *attnos.add(i) }));
        if unsafe { f2_ext_err(0, &mut sr, err) } != SiftStatus::Ok {
            return false;
        }
        unsafe {
            *vals.add(i) = sr.u64s[0];
            *nl.add(i) = sr.b[0];
        }
    }
    true
}
pub unsafe fn sift_f2as_pg_cd_view_tail(
    plan: *const c_void,
    e: *const CSiftPartitionEntry,
) -> *const CSiftPartTailView {
    unsafe { sift_col_delta_view_tail(plan, e) }
}
pub unsafe fn sift_f2as_pg_rowbuf_view(
    rb: *const CSiftRowBuf,
    lf: c_int,
    err: *mut SiftErrBuf,
) -> CColView {
    let mut out = unsafe { core::mem::zeroed::<CColView>() };
    let mut r = SiftF2AsPgReq::sub(2)
        .i(1, lf)
        .p(0, rb.cast_mut().cast())
        .p(1, (&raw mut out).cast());
    let _ = unsafe { f2_op_err(8, &mut r, err) };
    out
}
pub unsafe fn sift_f2as_pg_agg_scan_setup(
    s: *mut c_void,
    cols: *const CColDef,
    first: *const c_int,
    star: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(0)
        .p(0, s)
        .p(1, cols.cast_mut().cast())
        .p(2, first.cast_mut().cast())
        .p(3, star);
    let _ = unsafe { f2_op_err(11, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_agg_scan_end(s: *mut c_void, star: *mut c_void, err: *mut SiftErrBuf) {
    let pipe: *mut c_void = unsafe { rd_off(s, 5264) };
    let preagg: *mut c_void = unsafe { rd_off(s, 240) };
    if !pipe.is_null() && !star.is_null() {
        let mut r = SiftF2AsPgReq::sub(14).p(0, star).p(1, pipe);
        let _ = unsafe { f2_op_err(11, &mut r, err) };
    }
    if !preagg.is_null() {
        let mut r = SiftF2AsPgReq::sub(16).p(0, preagg);
        let _ = unsafe { f2_op_err(11, &mut r, err) };
    }
    let mut r = SiftF2AsPgReq::sub(1).p(0, s);
    let _ = unsafe { f2_op_err(11, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_agg_dict_leaves(s: *const c_void, err: *mut SiftErrBuf) -> *const bool {
    let mut r = SiftF2AsPgReq::sub(2).p(0, s.cast_mut());
    let _ = unsafe { f2_op_err(11, &mut r, err) };
    r.p[1].cast()
}
pub unsafe fn sift_f2as_pg_agg_ext_preds(
    spec: *const c_void,
    rel: *mut c_void,
    schema: *const CSiftColSchema,
    first: *const c_int,
    ext_out: *mut *mut CColPred,
    next_out: *mut c_int,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(3)
        .p(0, spec.cast_mut())
        .p(1, rel)
        .p(2, schema.cast_mut().cast())
        .p(3, first.cast_mut().cast())
        .p(4, ext_out.cast())
        .p(5, next_out.cast());
    let _ = unsafe { f2_op_err(11, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_agg_zone_tests(
    spec: *const c_void,
    host: *mut c_void,
    star: *mut c_void,
    nz_out: *mut c_int,
    stats: *mut c_void,
    err: *mut SiftErrBuf,
) -> *const CSiftColPrune {
    let mut r = SiftF2AsPgReq::sub(4)
        .p(0, spec.cast_mut())
        .p(1, host)
        .p(2, star)
        .p(3, stats);
    if unsafe { f2_op_err(11, &mut r, err) } == SiftStatus::Ok {
        unsafe { *nz_out = r.i32s[1] };
        r.p[4].cast()
    } else {
        ptr::null()
    }
}
pub unsafe fn sift_f2as_pg_agg_rows_bound_leaf(s: *const c_void) -> c_int {
    unsafe { sift_f2_agg_rows_bound_leaf(s.cast()) }
}
pub unsafe fn sift_f2as_pg_agg_scan_set_bound(
    scan: *mut c_void,
    sl: c_int,
    b: *const c_void,
    _err: *mut SiftErrBuf,
) {
    unsafe { sift_f2_scan_set_bound(scan, sl, b.cast()) };
}
pub unsafe fn sift_f2as_pg_agg_spec_distinct(spec: *const c_void) -> bool {
    unsafe {
        let naggs: c_int = rd_off(spec, 120);
        let agg: *const c_void = rd_off(spec, 128);
        if agg.is_null() {
            return false;
        }
        for j in 0..naggs.max(0) as usize {
            let kind: c_int = rd_off(agg, j * 424);
            if kind == 6 {
                return true;
            }
        }
        false
    }
}
pub unsafe fn sift_f2as_pg_agg_spec_fvec(spec: *const c_void) -> c_int {
    unsafe {
        let naggs: c_int = rd_off(spec, 120);
        let agg: *const c_void = rd_off(spec, 128);
        let mut at = 2 * naggs;
        if !agg.is_null() {
            for j in 0..naggs.max(0) as usize {
                let nx: c_int = rd_off(agg, j * 424 + 92);
                at += nx;
            }
        }
        at
    }
}
pub unsafe fn sift_f2as_pg_agg_scope_router(
    spec: *const c_void,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut r = SiftF2AsPgReq::sub(5).p(0, spec.cast_mut());
    let _ = unsafe { f2_op_err(12, &mut r, err) };
    r.p[1]
}
pub unsafe fn sift_f2as_pg_agg_star_joins_none(star: *const c_void) -> bool {
    unsafe { sift_agg_star_joins_none(star) }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_agg_preagg_setup(
    s: *mut c_void,
    rel: *mut c_void,
    snap: *mut c_void,
    first: *const c_int,
    star: *mut c_void,
    cover: bool,
    preds: *const CColPred,
    npreds: c_int,
    skip_io: *mut *const u64,
    nskip_io: *mut c_int,
    plan_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let spec: *mut c_void = unsafe { rd_off(s, 0) };
    let group: *mut c_void = unsafe { rd_off(s, 8) };
    let stats: *mut c_void = unsafe { rd_off(s, 48) };
    let router: *mut c_void = unsafe { rd_off(s, 5368) };
    let mut r = SiftF2AsPgReq::sub(15).ps(&[spec, group, first.cast_mut().cast(), stats]);
    if unsafe { f2_op_err(11, &mut r, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let pa = r.p[4];
    if !pa.is_null() && !star.is_null() {
        let mut sr = SiftF2AsPgReq::sub(17).p(0, pa).p(1, star);
        let _ = unsafe { f2_op_err(11, &mut sr, err) };
    }
    if !rel.is_null() {
        let mut ar = SiftF2AsPgReq::sub(18).p(0, pa).p(1, rel).p(2, rel);
        if unsafe { f2_op_err(11, &mut ar, err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
    }
    if cover && (star.is_null() || unsafe { sift_agg_preagg_star_ok(spec) }) {
        let mut cr = SiftF2AsPgReq::sub(19)
            .i(1, npreds)
            .i(2, unsafe { *nskip_io })
            .ps(&[
                pa,
                rel,
                rel,
                snap,
                router,
                preds.cast_mut().cast(),
                skip_io.cast(),
            ]);
        if unsafe { f2_op_err(11, &mut cr, err) } == SiftStatus::Ok {
            unsafe {
                *nskip_io = cr.i32s[2];
                *plan_out = cr.p[7];
            }
        }
    }
    pa
}
pub unsafe fn sift_f2as_pg_agg_par_attach(
    s: *mut c_void,
    rel: *mut c_void,
    snap: *mut c_void,
    first: *const c_int,
    o: *mut CSiftStoreScanOpts,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(0)
        .p(0, unsafe { rd_off(s, 0) })
        .p(1, unsafe { rd_off(s, 8) })
        .p(2, unsafe { rd_off(s, 16) })
        .p(3, unsafe { rd_off(s, 48) })
        .p(4, first.cast_mut().cast())
        .p(5, rel)
        .p(6, snap);
    if unsafe { f2_op_err(12, &mut r, err) } == SiftStatus::Ok {
        let par = r.p[7];
        unsafe { wr_off(s, 5944, par) };
        if !par.is_null() {
            let cbs = unsafe { cbs_main() };
            unsafe {
                (*o).pinwin = sift_agg_par_window(par);
                (*o).pinwin_done = cbs[9]; // f2as_table_par_done
            }
        }
    }
}
pub unsafe fn sift_f2as_pg_call_chunk_fn(
    fn_ptr: *const c_void,
    arg: *mut c_void,
    bridge_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    if fn_ptr.is_null() {
        return false;
    }
    let mut r = SiftF2AsPgReq::sub(3)
        .p(0, fn_ptr.cast_mut())
        .p(1, arg)
        .p(2, bridge_out.cast());
    unsafe { f2_ext_err(10, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
pub unsafe fn sift_f2as_pg_filter_pred_zone_leaf(
    spec: *const c_void,
    first: *const c_int,
    schema: *const CSiftColSchema,
    pred: *const c_void,
    leaf_out: *mut c_int,
) -> bool {
    unsafe {
        sift_agg_filter_pred_zone_leaf(
            spec.cast(),
            first,
            (*schema).cols.cast(),
            (*schema).ncols,
            pred.cast(),
            leaf_out,
        )
    }
}
pub unsafe fn sift_f2as_pg_agg_fold_batch_begin(
    s: *mut c_void,
    vt: *const c_void,
    va: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let vet = unsafe { ptr_off_mut(s, 56) };
    unsafe { sift_agg_vet_fence(vet.cast(), *(&raw const vt).cast(), va) };
    let mut r = SiftF2AsPgReq::sub(5).p(0, s);
    let _ = unsafe { f2_op_err(11, &mut r, err) };
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_agg_vet_slice(
    s: *mut c_void,
    part: *const CSiftPartDesc,
    live: *const u64,
    tid: *const u64,
    why: c_int,
    off: c_int,
    n: c_int,
    err: *mut SiftErrBuf,
) -> u16 {
    let mut r = SiftF2AsPgReq::sub(7).i(1, why).i(2, off).i(3, n).ps(&[
        s,
        part.cast_mut().cast(),
        live.cast_mut().cast(),
        tid.cast_mut().cast(),
    ]);
    if unsafe { f2_op_err(11, &mut r, err) } == SiftStatus::Ok {
        r.u32s[0] as u16
    } else {
        0
    }
}
pub unsafe fn sift_f2as_pg_agg_recheck_row(
    fn_ptr: *const c_void,
    arg: *mut c_void,
    tid: u64,
    err: *mut SiftErrBuf,
) -> bool {
    if fn_ptr.is_null() {
        return false;
    }
    let mut r = SiftF2AsPgReq::sub(5)
        .p(0, fn_ptr.cast_mut())
        .p(1, arg)
        .u64v(0, tid);
    unsafe { f2_ext_err(10, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_agg_fold_slice(
    s: *mut c_void,
    views: *const c_void,
    score: *const f32,
    tid: *const u64,
    pgen: u64,
    off: c_int,
    n: c_int,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(8)
        .i(1, off)
        .i(2, n)
        .p(0, s)
        .p(1, views.cast_mut())
        .p(2, score.cast_mut().cast())
        .p(3, tid.cast_mut().cast())
        .u64v(0, pgen);
    let _ = unsafe { f2_op_err(11, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_agg_arms_batch_ctrl(
    s: *mut c_void,
    b: *const CF2Batch,
    begin: bool,
    vis_out: *mut bool,
    err: *mut SiftErrBuf,
) {
    let group: *mut c_void = unsafe { rd_off(s, 8) };
    let pipe: *mut c_void = unsafe { rd_off(s, 5264) };
    let emit: *mut c_void = unsafe { rd_off(s, 24) };
    if begin {
        let mut r = SiftF2AsPgReq::sub(5).p(0, s).p(1, b.cast_mut().cast());
        if unsafe { f2_op_err(11, &mut r, err) } != SiftStatus::Ok {
            return;
        }
        if !group.is_null() && pipe.is_null() && emit.is_null() {
            let mask: u64 = unsafe { rd_off(s, 5480) };
            unsafe { sift_agg_group_set_filter_all_true(group, mask) };
        }
        if !vis_out.is_null() {
            let mut vr = SiftF2AsPgReq::sub(6).p(0, s).p(1, b.cast_mut().cast());
            if unsafe { f2_op_err(11, &mut vr, err) } == SiftStatus::Ok {
                unsafe { *vis_out = vr.b[0] };
            }
        }
    } else {
        if !group.is_null() && pipe.is_null() && emit.is_null() {
            unsafe { sift_agg_group_set_filter_all_true(group, 0) };
        }
        unsafe {
            wr_off(s, 5480, 0u64);
            wr_off(s, 5488, ptr::null_mut::<c_void>());
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_agg_arms_fill_col(
    s: *mut c_void,
    i: c_int,
    views: *const CColView,
    tid: *const u64,
    pgen: u64,
    off: c_int,
    n: c_int,
    live: *const u64,
    n_live: u16,
    raises_io: *mut *mut *mut u64,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(9)
        .i(1, i)
        .i(2, off)
        .i(3, n)
        .u(0, u32::from(n_live))
        .u64v(0, pgen)
        .p(0, s)
        .p(1, views.cast_mut().cast())
        .p(2, tid.cast_mut().cast())
        .p(4, live.cast_mut().cast())
        .p(5, raises_io.cast());
    let _ = unsafe { f2_op_err(11, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_agg_clause_eval(
    gate: *const c_void,
    vecs: *const *const CSiftVec,
    n: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(4)
        .i(1, n)
        .p(0, gate.cast_mut())
        .p(1, vecs.cast_mut().cast())
        .p(2, out.cast());
    let _ = unsafe { f2_op_err(12, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_agg_arms_consume_run(
    s: *mut c_void,
    views: *const CColView,
    tid: *const u64,
    pgen: u64,
    off: c_int,
    n: c_int,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(10)
        .i(1, off)
        .i(2, n)
        .u64v(0, pgen)
        .p(0, s)
        .p(1, views.cast_mut().cast())
        .p(2, tid.cast_mut().cast());
    let _ = unsafe { f2_op_err(11, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_agg_fuse_dispatch(
    cohort: *mut c_void,
    arg: *mut c_void,
    live: *const u64,
    n_live: u16,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(3)
        .u(0, u32::from(n_live))
        .p(0, cohort)
        .p(1, arg)
        .p(2, live.cast_mut().cast());
    let _ = unsafe { f2_op_err(12, &mut r, err) };
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_agg_arms_scan_run(
    lead: *mut c_void,
    cohort: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut c_void,
    zones: *const CSiftColPrune,
    nzones: c_int,
    dict_leaves: *const bool,
    leaves: *const c_int,
    nleaves: c_int,
    arms_ctx: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let vet = unsafe { ptr_off_mut(lead, 56) };
    let vis = unsafe { ptr_off_mut(lead, 5088) };
    let stats: *mut c_void = unsafe { rd_off(lead, 48) };
    unsafe { sift_f2as_pg_vet_begin(vet, heap, snap, stats, ptr::null_mut(), err) };
    if super::err_failed(err) {
        return;
    }
    let mut vr = SiftF2AsPgReq::sub(5).p(0, vis).p(1, vet).p(2, index);
    if unsafe { f2_op_err(10, &mut vr, err) } != SiftStatus::Ok {
        return;
    }
    let mut br = SiftF2AsPgReq::sub(0).i(1, nkeys).ps(&[heap, index, snap]);
    if unsafe { f2_op_err(9, &mut br, err) } != SiftStatus::Ok {
        return;
    }
    let scan = br.p[3];
    let mut rr = SiftF2AsPgReq::sub(1).i(1, nkeys).p(0, scan).p(1, keys);
    if unsafe { f2_op_err(9, &mut rr, err) } != SiftStatus::Ok {
        return;
    }
    let same_keys: bool = unsafe { rd_off(cohort, 4) };
    let uk_n: i32 = unsafe { rd_off(cohort, 8) };
    if !same_keys && uk_n > 0 {
        let opaque: *mut c_void = unsafe { rd_off(scan, 56) };
        unsafe { wr_off(opaque, 1992, ptr_off_mut(cohort, 8)) };
    }
    let cbs2 = unsafe { cbs_main2() };
    let cbs1 = unsafe { cbs_main() };
    let mut cr = SiftF2AsPgReq::sub(11)
        .i(1, nzones)
        .p(0, lead)
        .p(1, scan)
        .p(2, index)
        .p(3, zones.cast_mut().cast())
        .p(4, dict_leaves.cast_mut().cast())
        .p(5, cbs2[1]);
    if unsafe { f2_op_err(11, &mut cr, err) } != SiftStatus::Ok {
        return;
    }
    let st = unsafe {
        super::scan_fetch_part::sift_r3_rs_scan_sink_run(
            scan, cbs1[1], // f2as_arms_sink_cb
            arms_ctx, leaves, nleaves, false, err,
        )
    };
    if st != SiftStatus::Ok {
        return;
    }
    let mut fr = SiftF2AsPgReq::sub(12).p(0, lead);
    let _ = unsafe { f2_op_err(11, &mut fr, err) };
    let mut er = SiftF2AsPgReq::sub(2).p(0, scan);
    let _ = unsafe { f2_op_err(9, &mut er, err) };
    let mut vfr = SiftF2AsPgReq::sub(7).p(0, vis);
    let _ = unsafe { f2_op_err(10, &mut vfr, err) };
    unsafe { sift_f2as_pg_vet_end(vet, err) };
}
pub unsafe fn sift_f2as_pg_arms_sink_fn() -> *const c_void {
    unsafe { cbs_main()[1] }
}
pub unsafe fn sift_f2as_pg_agg_sink_fn() -> *const c_void {
    unsafe { cbs_main()[2] }
}
pub unsafe fn sift_f2as_pg_preagg_try_granule_fn() -> *const c_void {
    unsafe { cbs_main()[3] }
}
pub unsafe fn sift_f2as_pg_part_dict_offer_fn() -> *const c_void {
    unsafe { cbs_main()[4] }
}
pub unsafe fn sift_f2as_pg_agg_store_key_preds(
    heap: *mut c_void,
    store: *const CSiftF2Store,
    keys: *const c_void,
    nkeys: c_int,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let cx = unsafe { f2_cur_mcxt() };
    unsafe {
        super::migrated_host_proj::sift_r3_pg_store_key_preds(
            heap,
            store.cast(),
            keys,
            nkeys,
            cx,
            out.cast(),
            err,
        );
    }
}
pub unsafe fn sift_f2as_pg_part_tail_read_ver(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    mver: u64,
    tv_out: *mut CSiftPartTailView,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(11)
        .p(0, rel)
        .p(1, e.cast_mut().cast())
        .p(2, tv_out.cast())
        .u64v(0, mver);
    unsafe { f2_op_err(5, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
pub unsafe fn sift_f2as_pg_call_f2_sink(s: *mut c_void, b: *const CF2Batch, err: *mut SiftErrBuf) {
    let sink: *mut c_void = unsafe { rd_off(s, 8) };
    let arg: *mut c_void = unsafe { rd_off(s, 16) };
    let mut r = SiftF2AsPgReq::sub(7)
        .p(0, sink)
        .p(1, arg)
        .p(2, b.cast_mut().cast());
    let _ = unsafe { f2_ext_err(10, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_part_key_marks(
    rel: *mut c_void,
    part: *const CSiftPart,
    f: *const CSiftF2Rel,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut r = SiftF2AsPgReq::sub(12)
        .p(0, rel)
        .p(1, part.cast_mut().cast())
        .p(2, f.cast_mut().cast());
    let _ = unsafe { f2_op_err(5, &mut r, err) };
    r.p[3]
}
pub unsafe fn sift_f2as_pg_point_dir_cands(
    rel: *mut c_void,
    part: *const CSiftPart,
    pd: *const c_void,
    schema: *const CSiftColSchema,
    preds: *const c_void,
    npreds: c_int,
    cands: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(5)
        .i(1, npreds)
        .p(0, rel)
        .p(1, part.cast_mut().cast())
        .p(2, pd.cast_mut())
        .p(3, schema.cast_mut().cast())
        .p(4, preds.cast_mut().cast())
        .p(5, cands);
    unsafe { f2_op_err(8, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
