use crate::leaf::pg::{CF2Batch, CSiftStoreScanOpts};
use crate::leaf::pg_req::{
    SiftF2AsPgReq, cbs_main, cbs_main2, f2_cur_mcxt, f2_op_err, f2_rel_close, f2_rel_fields,
    sift_f2as_consume, sift_f2as_filter_action, sift_f2as_recheck, sift_f2as_slot_attr,
    sift_f2as_stat_add,
};
use crate::preagg::filter::zone::sift_agg_filter_pred_zone_leaf;
use crate::scan::fetch_part::sift_f2_scan_set_bound;
use crate::scan::fill::CAggScan;
use crate::scan::fill::scan::sift_f2_agg_rows_bound_leaf;
use crate::scan::layout::{IndexScanPrefix, ScanState};
use crate::scan::zones::CSiftColPrune;
use crate::source::pred::CColView;
use crate::stats::colstat::sift_agg_vis_ask_index;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::agg1_exec_ffi::group_filter_derive::sift_agg_group_set_filter_all_true;
use sift_pg_agg_exec::compat::execution_kernels::vet::sift_agg_vet_fence;
use sift_pg_agg_exec::shared::plan::fuse_scope::CSiftAggFuseCohort;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::abi::base::{CColDef, CColPred};
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftColSchema, CSiftF2Rel, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartTailView,
    CSiftPartitionEntry, CSiftRowBuf,
};
#[inline]
unsafe fn sift_col_delta_view_tail(
    plan: *const c_void,
    e: *const CSiftPartitionEntry,
) -> *const CSiftPartTailView {
    unsafe { sift_pg_table::leaf::cd_disk::sift_col_delta_view_tail(plan.cast(), e) }
}
use sift_pg_f2_scope::scope::unnest::run::host::sift_agg_star_joins_none;
#[inline]
pub(crate) unsafe fn sift_agg_preagg_star_ok(spec: *const c_void) -> bool {
    unsafe { sift_pg_agg_plan::plan::node::misc::sift_agg_preagg_star_ok(spec.cast()) }
}
#[inline]
unsafe fn sift_agg_par_window(par: *mut c_void) -> *mut c_void {
    unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::par_threads_run::sift_agg_par_window(par.cast())
    }
}
/* ---- AggRead / AggTableArms / AggScanArms / Frontier / Prefetch leaves ---- */
pub unsafe fn sift_f2as_pg_rel_open_pair(
    indexoid: u32,
    idx_out: &mut *mut HostRel,
    heap_out: &mut *mut HostRel,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut r = SiftF2AsPgReq::sub(0).i(1, 1).i(2, 1).u(0, indexoid);
        if f2_op_err(2, &mut r, err) != SiftStatus::Ok {
            return;
        }
        let idx = r.p[0].cast();
        *idx_out = idx;
        let (_, ir) = f2_rel_fields(idx, false, err);
        let mut hr = SiftF2AsPgReq::sub(0).i(1, 1).i(2, 2).u(0, ir.u32s[1]);
        if f2_op_err(2, &mut hr, err) == SiftStatus::Ok {
            *heap_out = hr.p[0].cast();
        }
    }
}
pub unsafe fn sift_f2as_pg_rel_close_pair(
    idx: *mut HostRel,
    heap: *mut HostRel,
    dirty_rows: u64,
    err: &mut SiftErrBuf,
) {
    unsafe {
        if dirty_rows > 0 {
            let mut sr = SiftF2AsPgReq::default().i(1, 11).i64v(0, dirty_rows as i64);
            let _ = sift_f2as_stat_add(&mut sr, err);
        }
        let _ = f2_rel_close(2, heap, 1, err);
        let _ = f2_rel_close(1, idx, 1, err);
    }
}
pub unsafe fn sift_f2as_pg_vet_begin(
    vet: *mut c_void,
    heap: *mut HostRel,
    snap: *mut HostSnap,
    stats: *mut c_void,
    fence_ctx: *mut c_void,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut r = SiftF2AsPgReq::sub(0).ptrs((vet, heap, snap, stats));
        if f2_op_err(10, &mut r, err) == SiftStatus::Ok && !fence_ctx.is_null() {
            let idx: *mut HostRel =
                (*fence_ctx.cast::<crate::scan::batch::bridge::CF2AggCtx>()).index; // F2AggCtx.index
            let cbs2 = cbs_main2();
            sift_agg_vis_ask_index(vet, idx);
            sift_agg_vet_fence(vet.cast(), *(&raw const cbs2[0]).cast(), fence_ctx);
        }
    }
}
pub unsafe fn sift_f2as_pg_vet_end(vet: *mut c_void, err: &mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(1).p(0, vet);
    let _ = unsafe { f2_op_err(10, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_vet_mask(
    vet: *mut c_void,
    tid: *const u64,
    n: c_int,
    why: c_int,
    mask: *mut u64,
    err: &mut SiftErrBuf,
) -> u16 {
    let mut r = SiftF2AsPgReq::sub(2)
        .i(1, n)
        .i(2, why)
        .ptrs((vet, tid.cast_mut(), mask));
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
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut r = SiftF2AsPgReq::sub(3).p(0, vet).u64v(0, addr);
        if f2_op_err(10, &mut r, err) != SiftStatus::Ok || !r.b[0] {
            return false;
        }
        let slot: *mut sift_abi::HostSlot = (*vet
            .cast::<sift_pg_agg_exec::scan::vet::CSiftAggVet>())
        .slot
        .cast(); // SiftAggVet.slot
        for i in 0..n.max(0) as usize {
            let mut sr = SiftF2AsPgReq::default()
                .p(0, slot)
                .i(1, i32::from(*attnos.add(i)));
            if sift_f2as_slot_attr(&mut sr, err) != SiftStatus::Ok {
                return false;
            }
            *vals.add(i) = sr.u64s[0];
            *nl.add(i) = sr.b[0];
        }
        true
    }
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
    err: &mut SiftErrBuf,
) -> CColView {
    unsafe {
        let mut out = <CColView as FromZeros>::new_zeroed();
        let mut r = SiftF2AsPgReq::sub(2)
            .i(1, lf)
            .ptrs((rb.cast_mut(), &raw mut out));
        let _ = f2_op_err(8, &mut r, err);
        out
    }
}
pub unsafe fn sift_f2as_pg_agg_scan_setup(
    s: *mut c_void,
    cols: *const CColDef,
    first: *const c_int,
    star: *mut c_void,
    err: &mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(0).ptrs((s, cols.cast_mut(), first.cast_mut(), star));
    let _ = unsafe { f2_op_err(11, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_agg_scan_end(s: *mut c_void, star: *mut c_void, err: &mut SiftErrBuf) {
    unsafe {
        let scan = s.cast::<CAggScan>();
        let (pipe, preagg) = ((*scan).pipe, (*scan).preagg);
        if !pipe.is_null() && !star.is_null() {
            let mut r = SiftF2AsPgReq::sub(14).ptrs((star, pipe));
            let _ = f2_op_err(11, &mut r, err);
        }
        if !preagg.is_null() {
            let mut r = SiftF2AsPgReq::sub(16).p(0, preagg);
            let _ = f2_op_err(11, &mut r, err);
        }
        let mut r = SiftF2AsPgReq::sub(1).p(0, s);
        let _ = f2_op_err(11, &mut r, err);
    }
}
pub unsafe fn sift_f2as_pg_agg_dict_leaves(s: *const c_void, err: &mut SiftErrBuf) -> *const bool {
    let mut r = SiftF2AsPgReq::sub(2).p(0, s.cast_mut());
    let _ = unsafe { f2_op_err(11, &mut r, err) };
    r.p[1].cast()
}
pub unsafe fn sift_f2as_pg_agg_ext_preds(
    spec: *const c_void,
    rel: *mut HostRel,
    schema: *const CSiftColSchema,
    first: *const c_int,
    ext_out: *mut *mut CColPred,
    next_out: *mut c_int,
    err: &mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(3).ptrs((
        spec.cast_mut(),
        rel,
        schema.cast_mut(),
        first.cast_mut(),
        ext_out,
        next_out,
    ));
    let _ = unsafe { f2_op_err(11, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_agg_zone_tests(
    spec: *const c_void,
    host: *mut c_void,
    star: *mut c_void,
    nz_out: &mut c_int,
    stats: *mut c_void,
    err: &mut SiftErrBuf,
) -> *const CSiftColPrune {
    unsafe {
        let mut r = SiftF2AsPgReq::sub(4).ptrs((spec.cast_mut(), host, star, stats));
        if f2_op_err(11, &mut r, err) == SiftStatus::Ok {
            *nz_out = r.i32s[1];
            r.p[4].cast()
        } else {
            ptr::null()
        }
    }
}
pub unsafe fn sift_f2as_pg_agg_rows_bound_leaf(s: *const c_void) -> c_int {
    unsafe { sift_f2_agg_rows_bound_leaf(s.cast()) }
}
pub unsafe fn sift_f2as_pg_agg_scan_set_bound(
    scan: *mut c_void,
    sl: c_int,
    b: *const c_void,
    _err: &mut SiftErrBuf,
) {
    unsafe { sift_f2_scan_set_bound(scan, sl, b.cast()) };
}
pub unsafe fn sift_f2as_pg_agg_spec_distinct(spec: *const c_void) -> bool {
    unsafe { sift_pg_agg_exec::common::spec_calls(&*spec.cast()) }
        .iter()
        .any(|call| call.kind == sift_abi::agg::SAGG_COUNT_DISTINCT)
}
pub unsafe fn sift_f2as_pg_agg_scope_router(
    spec: *const c_void,
    err: &mut SiftErrBuf,
) -> *const c_void {
    let mut r = SiftF2AsPgReq::sub(5).p(0, spec.cast_mut());
    let _ = unsafe { f2_op_err(12, &mut r, err) };
    r.p[1]
}
pub unsafe fn sift_f2as_pg_agg_star_joins_none(star: *const c_void) -> bool {
    unsafe { sift_agg_star_joins_none(star) }
}
#[derive(Debug)]
pub struct SiftF2asPgAggPreaggSetupArgs<'a0, 'a1> {
    pub s: *mut c_void,
    pub rel: *mut HostRel,
    pub snap: *mut HostSnap,
    pub first: *const c_int,
    pub star: *mut c_void,
    pub cover: bool,
    pub preds: *const CColPred,
    pub npreds: c_int,
    pub skip_io: *mut *const u64,
    pub nskip_io: &'a0 mut c_int,
    pub plan_out: *mut *const c_void,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_agg_preagg_setup(
    SiftF2asPgAggPreaggSetupArgs {
        s,
        rel,
        snap,
        first,
        star,
        cover,
        preds,
        npreds,
        skip_io,
        nskip_io,
        plan_out,
        err,
    }: SiftF2asPgAggPreaggSetupArgs<'_, '_>,
) -> *mut c_void {
    unsafe {
        let scan = &*s.cast::<CAggScan>();
        let spec = scan.spec.cast_mut();
        let (group, stats, router) = (scan.group, scan.stats, scan.router.cast_mut());
        let mut r = SiftF2AsPgReq::sub(15).ptrs((spec, group, first.cast_mut(), stats));
        if f2_op_err(11, &mut r, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let pa = r.p[4];
        if !pa.is_null() && !star.is_null() {
            let mut sr = SiftF2AsPgReq::sub(17).ptrs((pa, star));
            let _ = f2_op_err(11, &mut sr, err);
        }
        if !rel.is_null() {
            let mut ar = SiftF2AsPgReq::sub(18).ptrs((pa, rel, rel));
            if f2_op_err(11, &mut ar, err) != SiftStatus::Ok {
                return ptr::null_mut();
            }
        }
        if cover && (star.is_null() || sift_agg_preagg_star_ok(spec.cast())) {
            let mut cr = SiftF2AsPgReq::sub(19).i(1, npreds).i(2, *nskip_io).ptrs((
                pa,
                rel,
                rel,
                snap,
                router,
                preds.cast_mut(),
                skip_io,
            ));
            if f2_op_err(11, &mut cr, err) == SiftStatus::Ok {
                {
                    *nskip_io = cr.i32s[2];
                    *plan_out = cr.p[7];
                }
            }
        }
        pa
    }
}
pub unsafe fn sift_f2as_pg_agg_par_attach(
    s: *mut c_void,
    rel: *mut HostRel,
    snap: *mut HostSnap,
    first: *const c_int,
    o: &mut CSiftStoreScanOpts,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let scan = s.cast::<CAggScan>();
        let fields = &*scan;
        let mut r = SiftF2AsPgReq::sub(0).ptrs((
            fields.spec.cast_mut(),
            fields.group,
            fields.rows,
            fields.stats,
            first.cast_mut(),
            rel,
            snap,
        ));
        if f2_op_err(12, &mut r, err) == SiftStatus::Ok {
            let par = r.p[7];
            (*scan).par = par;
            if !par.is_null() {
                let cbs = cbs_main();
                {
                    o.pinwin = sift_agg_par_window(par);
                    o.pinwin_done = cbs[9]; // f2as_table_par_done
                }
            }
        }
    }
}
pub unsafe fn sift_f2as_pg_call_chunk_fn(
    fn_ptr: *const c_void,
    arg: *mut c_void,
    bridge_out: &mut *const c_void,
    err: &mut SiftErrBuf,
) -> bool {
    if fn_ptr.is_null() {
        return false;
    }
    let mut r = SiftF2AsPgReq::default()
        .p(0, fn_ptr.cast_mut())
        .p(1, arg)
        .p(2, bridge_out);
    unsafe { sift_f2as_filter_action(&mut r, err) == SiftStatus::Ok && r.b[0] }
}
pub unsafe fn sift_f2as_pg_filter_pred_zone_leaf(
    spec: *const c_void,
    first: *const c_int,
    schema: *const CSiftColSchema,
    pred: *const c_void,
    leaf_out: &mut c_int,
) -> bool {
    unsafe {
        sift_agg_filter_pred_zone_leaf(
            spec,
            first,
            (*schema).cols.cast(),
            (*schema).ncols,
            pred,
            leaf_out,
        )
    }
}
pub unsafe fn sift_f2as_pg_agg_fold_batch_begin(
    s: *mut c_void,
    vt: *const c_void,
    va: *mut c_void,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let vet = &raw mut (*s.cast::<CAggScan>()).vet;
        sift_agg_vet_fence(vet, *(&raw const vt).cast(), va);
        let mut r = SiftF2AsPgReq::sub(5).p(0, s);
        let _ = f2_op_err(11, &mut r, err);
    }
}
#[derive(Debug)]
pub struct SiftF2asPgAggVetSliceArgs<'a0> {
    pub s: *mut c_void,
    pub part: *const CSiftPartDesc,
    pub live: *const u64,
    pub tid: *const u64,
    pub why: c_int,
    pub off: c_int,
    pub n: c_int,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_agg_vet_slice(
    SiftF2asPgAggVetSliceArgs {
        s,
        part,
        live,
        tid,
        why,
        off,
        n,
        err,
    }: SiftF2asPgAggVetSliceArgs<'_>,
) -> u16 {
    let mut r = SiftF2AsPgReq::sub(7).i(1, why).i(2, off).i(3, n).ptrs((
        s,
        part.cast_mut(),
        live.cast_mut(),
        tid.cast_mut(),
    ));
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
    err: &mut SiftErrBuf,
) -> bool {
    if fn_ptr.is_null() {
        return false;
    }
    let mut r = SiftF2AsPgReq::default()
        .p(0, fn_ptr.cast_mut())
        .p(1, arg)
        .u64v(0, tid);
    unsafe { sift_f2as_recheck(&mut r, err) == SiftStatus::Ok && r.b[0] }
}
#[derive(Debug)]
pub struct SiftF2asPgAggFoldSliceArgs<'a0> {
    pub s: *mut c_void,
    pub views: *const c_void,
    pub score: *const f32,
    pub tid: *const u64,
    pub pgen: u64,
    pub off: c_int,
    pub n: c_int,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_agg_fold_slice(
    SiftF2asPgAggFoldSliceArgs {
        s,
        views,
        score,
        tid,
        pgen,
        off,
        n,
        err,
    }: SiftF2asPgAggFoldSliceArgs<'_>,
) {
    let mut r = SiftF2AsPgReq::sub(8)
        .i(1, off)
        .i(2, n)
        .ptrs((s, views.cast_mut(), score.cast_mut(), tid.cast_mut()))
        .u64v(0, pgen);
    let _ = unsafe { f2_op_err(11, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_agg_arms_batch_ctrl(
    s: *mut c_void,
    b: *const CF2Batch,
    begin: bool,
    vis_out: *mut bool,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let scan = s.cast::<CAggScan>();
        let group = (*scan).group;
        let grouped = !group.is_null() && (*scan).pipe.is_null() && (*scan).emit.is_none();
        if begin {
            let mut r = SiftF2AsPgReq::sub(5).ptrs((s, b.cast_mut()));
            if f2_op_err(11, &mut r, err) != SiftStatus::Ok {
                return;
            }
            if grouped {
                let mask = (*scan).batch_filter_all_true;
                sift_agg_group_set_filter_all_true(group, mask);
            }
            if !vis_out.is_null() {
                let mut vr = SiftF2AsPgReq::sub(6).ptrs((s, b.cast_mut()));
                if f2_op_err(11, &mut vr, err) == SiftStatus::Ok {
                    *vis_out = vr.b[0];
                }
            }
        } else {
            if grouped {
                sift_agg_group_set_filter_all_true(group, 0);
            }
            {
                (*scan).batch_filter_all_true = 0;
                (*scan).cur_batch = ptr::null();
            }
        }
    }
}
#[derive(Debug)]
pub struct SiftF2asPgAggArmsFillColArgs<'a0> {
    pub s: *mut c_void,
    pub i: c_int,
    pub views: *const CColView,
    pub tid: *const u64,
    pub pgen: u64,
    pub off: c_int,
    pub n: c_int,
    pub live: *const u64,
    pub n_live: u16,
    pub raises_io: *mut *mut *mut u64,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_agg_arms_fill_col(
    SiftF2asPgAggArmsFillColArgs {
        s,
        i,
        views,
        tid,
        pgen,
        off,
        n,
        live,
        n_live,
        raises_io,
        err,
    }: SiftF2asPgAggArmsFillColArgs<'_>,
) {
    let mut r = SiftF2AsPgReq::sub(9)
        .ptrs((
            s,
            views.cast_mut(),
            tid.cast_mut(),
            core::ptr::null_mut::<core::ffi::c_void>(),
            live.cast_mut(),
            raises_io,
        ))
        .i(1, i)
        .i(2, off)
        .i(3, n)
        .u(0, u32::from(n_live))
        .u64v(0, pgen);
    let _ = unsafe { f2_op_err(11, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_agg_clause_eval(
    gate: *const c_void,
    vecs: *const *const CSiftVec,
    n: c_int,
    out: *mut u64,
    err: &mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(4)
        .i(1, n)
        .ptrs((gate.cast_mut(), vecs.cast_mut(), out));
    let _ = unsafe { f2_op_err(12, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_agg_arms_consume_run(
    s: *mut c_void,
    views: *const CColView,
    tid: *const u64,
    pgen: u64,
    off: c_int,
    n: c_int,
    err: &mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(10)
        .i(1, off)
        .i(2, n)
        .u64v(0, pgen)
        .ptrs((s, views.cast_mut(), tid.cast_mut()));
    let _ = unsafe { f2_op_err(11, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_agg_fuse_dispatch(
    cohort: *mut c_void,
    arg: *mut c_void,
    live: *const u64,
    n_live: u16,
    err: &mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(3)
        .u(0, u32::from(n_live))
        .ptrs((cohort, arg, live.cast_mut()));
    let _ = unsafe { f2_op_err(12, &mut r, err) };
}
#[derive(Debug)]
pub struct SiftF2asPgAggArmsScanRunArgs<'a0> {
    pub lead: *mut c_void,
    pub cohort: *mut c_void,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub keys: *mut c_void,
    pub nkeys: c_int,
    pub snap: *mut HostSnap,
    pub zones: *const CSiftColPrune,
    pub nzones: c_int,
    pub dict_leaves: *const bool,
    pub leaves: *const c_int,
    pub nleaves: c_int,
    pub arms_ctx: *mut c_void,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_agg_arms_scan_run(
    SiftF2asPgAggArmsScanRunArgs {
        lead,
        cohort,
        heap,
        index,
        keys,
        nkeys,
        snap,
        zones,
        nzones,
        dict_leaves,
        leaves,
        nleaves,
        arms_ctx,
        err,
    }: SiftF2asPgAggArmsScanRunArgs<'_>,
) {
    let agg_scan = lead.cast::<CAggScan>();
    let agg_fuse_cohort = cohort.cast::<CSiftAggFuseCohort>();
    unsafe {
        let state = agg_scan;
        let vet = (&raw mut (*state).vet).cast::<c_void>();
        let vis = (&raw mut (*state).vis).cast::<c_void>();
        let stats: *mut c_void = (*agg_scan).stats.cast();
        sift_f2as_pg_vet_begin(vet, heap, snap, stats, ptr::null_mut(), err);
        if crate::common::err_failed(err) {
            return;
        }
        let mut vr = SiftF2AsPgReq::sub(5).ptrs((vis, vet, index));
        if f2_op_err(10, &mut vr, err) != SiftStatus::Ok {
            return;
        }
        let mut br = SiftF2AsPgReq::sub(0).i(1, nkeys).ptrs((heap, index, snap));
        if f2_op_err(9, &mut br, err) != SiftStatus::Ok {
            return;
        }
        let scan = br.p[3];
        let mut rr = SiftF2AsPgReq::sub(1).i(1, nkeys).ptrs((scan, keys));
        if f2_op_err(9, &mut rr, err) != SiftStatus::Ok {
            return;
        }
        let same_keys: bool = (*agg_fuse_cohort).same_keys;
        let uk_n: i32 = (*agg_fuse_cohort).union_keys.n;
        if !same_keys && uk_n > 0 {
            let opaque: *mut c_void = (*scan.cast::<IndexScanPrefix>()).opaque;
            (*opaque.cast::<ScanState>()).union_keys =
                (&raw const (*agg_fuse_cohort).union_keys).cast();
        }
        let cbs2 = cbs_main2();
        let cbs1 = cbs_main();
        let mut cr = SiftF2AsPgReq::sub(11).i(1, nzones).ptrs((
            lead,
            scan,
            index,
            zones.cast_mut(),
            dict_leaves.cast_mut(),
            cbs2[1],
        ));
        if f2_op_err(11, &mut cr, err) != SiftStatus::Ok {
            return;
        }
        let st = crate::scan::fetch_part::sift_r3_rs_scan_sink_run(
            scan.cast(),
            cbs1[1], // f2as_arms_sink_cb
            arms_ctx,
            leaves,
            nleaves,
            false,
            err,
        );
        if st != SiftStatus::Ok {
            return;
        }
        let mut fr = SiftF2AsPgReq::sub(12).p(0, lead);
        let _ = f2_op_err(11, &mut fr, err);
        let mut er = SiftF2AsPgReq::sub(2).p(0, scan);
        let _ = f2_op_err(9, &mut er, err);
        let mut vfr = SiftF2AsPgReq::sub(7).p(0, vis);
        let _ = f2_op_err(10, &mut vfr, err);
        sift_f2as_pg_vet_end(vet, err);
    }
}
pub fn sift_f2as_pg_arms_sink_fn() -> *const c_void {
    cbs_main()[1]
}
pub fn sift_f2as_pg_agg_sink_fn() -> *const c_void {
    cbs_main()[2]
}
pub fn sift_f2as_pg_preagg_try_granule_fn() -> *const c_void {
    cbs_main()[3]
}
pub fn sift_f2as_pg_part_dict_offer_fn() -> *const c_void {
    cbs_main()[4]
}
pub unsafe fn sift_f2as_pg_agg_store_key_preds(
    heap: *mut HostRel,
    store: *const CSiftF2Store,
    keys: *const c_void,
    nkeys: c_int,
    out: *mut c_void,
    err: &mut SiftErrBuf,
) {
    let cx = f2_cur_mcxt();
    unsafe {
        crate::proj::host::sift_r3_pg_store_key_preds(
            heap,
            store,
            keys,
            nkeys,
            cx,
            out.cast(),
            err,
        );
    }
}
pub unsafe fn sift_f2as_pg_part_tail_read_ver(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    mver: u64,
    tv_out: *mut CSiftPartTailView,
    err: &mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(11)
        .ptrs((rel, e.cast_mut(), tv_out))
        .u64v(0, mver);
    unsafe { f2_op_err(5, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
pub unsafe fn sift_f2as_pg_call_f2_sink(
    s: *mut sift_abi::HostF2Scan,
    b: *const CF2Batch,
    err: &mut SiftErrBuf,
) {
    let scan_state = s.cast::<ScanState>();
    unsafe {
        let sink: *mut c_void = (*scan_state).sink.cast_mut();
        let arg: *mut c_void = (*scan_state).sink_arg;
        let mut r = SiftF2AsPgReq::default()
            .p(0, sink)
            .p(1, arg)
            .p(2, b.cast_mut());
        let _ = sift_f2as_consume(&mut r, err);
    }
}
pub unsafe fn sift_f2as_pg_part_key_marks(
    rel: *mut HostRel,
    part: *const CSiftPart,
    f: *const CSiftF2Rel,
    err: &mut SiftErrBuf,
) -> *const c_void {
    let mut r = SiftF2AsPgReq::sub(12).ptrs((rel, part.cast_mut(), f.cast_mut()));
    let _ = unsafe { f2_op_err(5, &mut r, err) };
    r.p[3]
}
#[derive(Debug)]
pub struct SiftF2asPgPointDirCandsArgs<'a0> {
    pub rel: *mut HostRel,
    pub part: *const CSiftPart,
    pub pd: *const c_void,
    pub schema: *const CSiftColSchema,
    pub preds: *const c_void,
    pub npreds: c_int,
    pub cands: *mut c_void,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_point_dir_cands(
    SiftF2asPgPointDirCandsArgs {
        rel,
        part,
        pd,
        schema,
        preds,
        npreds,
        cands,
        err,
    }: SiftF2asPgPointDirCandsArgs<'_>,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(5).i(1, npreds).ptrs((
        rel,
        part.cast_mut(),
        pd.cast_mut(),
        schema.cast_mut(),
        preds.cast_mut(),
        cands,
    ));
    unsafe { f2_op_err(8, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
