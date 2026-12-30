use crate::leaf::pg::{CF2Batch, CSiftStoreScanOpts};
use crate::leaf::pg_req::{
    cbs_main, cbs_main2, expr, f2_cur_mcxt, f2_rel_close, f2_rel_fields, scan, sift_f2as_consume,
    sift_f2as_filter_action, sift_f2as_recheck, sift_f2as_slot_attr, sift_f2as_stat_add,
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
use sift_pg_f2_storage::storage::abi::base::{CColDef, CColPred};
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftColSchema, CSiftF2Rel, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartTailView,
    CSiftPartitionEntry, CSiftRowBuf,
};
#[inline]
unsafe fn sift_col_delta_view_tail(
    plan: *const sift_abi::handles::Plan,
    e: *const CSiftPartitionEntry,
) -> *const CSiftPartTailView {
    unsafe { sift_pg_table::leaf::cd_disk::sift_col_delta_view_tail(plan.cast(), e) }
}
use sift_pg_f2_scope::scope::unnest::run::host::sift_agg_star_joins_none;
#[inline]
pub(crate) unsafe fn sift_agg_preagg_star_ok(spec: *const sift_abi::handles::SiftAggSpec) -> bool {
    unsafe { sift_pg_agg_plan::plan::node::misc::sift_agg_preagg_star_ok(spec.cast()) }
}
#[inline]
unsafe fn sift_agg_par_window(par: *mut sift_abi::handles::SiftAggParScan) -> *mut c_void {
    unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::par_threads_run::sift_agg_par_window(par.cast())
            .cast()
    }
}
/* ---- AggRead / AggTableArms / AggScanArms / Frontier / Prefetch leaves ---- */
pub unsafe fn sift_f2as_pg_rel_open_pair(
    indexoid: u32,
    idx_out: &mut *mut HostRel,
    heap_out: &mut *mut HostRel,
    err: *mut SiftErrBuf,
) {
    let idx = unsafe { crate::leaf::pg_req::f2_rel_open(1, indexoid, 1, err) };
    if idx.is_null() {
        return;
    }
    *idx_out = idx;
    let (_, ir) = unsafe { f2_rel_fields(idx, false, err) };
    let heap = unsafe { crate::leaf::pg_req::f2_rel_open(2, ir.heap_oid, 1, err) };
    if !heap.is_null() {
        *heap_out = heap;
    }
}
pub unsafe fn sift_f2as_pg_rel_close_pair(
    idx: *mut HostRel,
    heap: *mut HostRel,
    dirty_rows: u64,
    err: *mut SiftErrBuf,
) {
    if dirty_rows > 0 {
        let mut sr = expr::F2AsStatAdd {
            statistic: 11,
            amount: dirty_rows as i64,
        };
        let _ = unsafe { sift_f2as_stat_add(&mut sr, err) };
    }
    let _ = unsafe { f2_rel_close(2, heap, 1, err) };
    let _ = unsafe { f2_rel_close(1, idx, 1, err) };
}
pub unsafe fn sift_f2as_pg_vet_begin(
    vet: *mut c_void,
    heap: *mut HostRel,
    snap: *mut HostSnap,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    fence_ctx: *mut c_void,
    err: *mut SiftErrBuf,
) {
    unsafe {
        if scan::sift_pg_f2scan_agg_vet_begin(
            vet.cast(),
            heap.cast(),
            snap.cast(),
            stats.cast(),
            err,
        ) == SiftStatus::Ok
            && !fence_ctx.is_null()
        {
            let idx: *mut HostRel =
                (*fence_ctx.cast::<crate::scan::batch::bridge::CF2AggCtx>()).index; // F2AggCtx.index
            let cbs2 = cbs_main2();
            sift_agg_vis_ask_index(vet, idx);
            sift_agg_vet_fence(vet.cast(), *(&raw const cbs2[0]).cast(), fence_ctx);
        }
    }
}
pub unsafe fn sift_f2as_pg_vet_end(vet: *mut c_void, err: *mut SiftErrBuf) {
    let _ = unsafe { scan::sift_pg_f2scan_agg_vet_end(vet.cast(), err) };
}
pub unsafe fn sift_f2as_pg_vet_mask(
    vet: *mut c_void,
    tid: *const u64,
    n: c_int,
    why: c_int,
    mask: *mut u64,
    err: *mut SiftErrBuf,
) -> u16 {
    let mut r_oid0: u32 = Default::default();
    if unsafe {
        scan::sift_pg_f2scan_agg_vet_mask(
            vet.cast(),
            crate::common::host_arg(tid),
            mask.cast(),
            &raw mut r_oid0,
            n,
            why,
            err,
        )
    } == SiftStatus::Ok
    {
        r_oid0 as u16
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
    let mut r_flag0: bool = Default::default();
    if unsafe { scan::sift_pg_f2scan_agg_vet_fetch(vet.cast(), &raw mut r_flag0, addr, err) }
        != SiftStatus::Ok
        || !r_flag0
    {
        return false;
    }
    let slot: *mut sift_abi::HostSlot = unsafe {
        (*vet.cast::<sift_pg_agg_exec::scan::vet::CSiftAggVet>())
            .slot
            .cast()
    };
    for i in 0..n.max(0) as usize {
        let mut sr = expr::F2AsSlotAttr {
            slot: (slot).cast(),
            attribute: i32::from(unsafe { *attnos.add(i) }),
            ..Default::default()
        };
        if unsafe { sift_f2as_slot_attr(&mut sr, err) } != SiftStatus::Ok {
            return false;
        }
        unsafe {
            *vals.add(i) = sr.datum;
            *nl.add(i) = sr.is_null;
        }
    }
    true
}
pub unsafe fn sift_f2as_pg_cd_view_tail(
    plan: *const sift_abi::handles::Plan,
    e: *const CSiftPartitionEntry,
) -> *const CSiftPartTailView {
    unsafe { sift_col_delta_view_tail(plan, e) }
}
pub unsafe fn sift_f2as_pg_rowbuf_view(
    rb: *const CSiftRowBuf,
    lf: c_int,
    err: *mut SiftErrBuf,
) -> CColView {
    let mut out = <CColView as sift_pg_base::zero::FromZeros>::new_zeroed();
    let mut r_ptr1: *mut core::ffi::c_void = (&raw mut out).cast();
    let _ = unsafe {
        scan::sift_pg_f2scan_f2_rowbuf_view(
            crate::common::host_arg(rb),
            (&raw mut r_ptr1).cast(),
            lf,
            err,
        )
    };
    out
}
pub unsafe fn sift_f2as_pg_agg_scan_setup(
    s: *mut c_void,
    cols: *const CColDef,
    first: *const c_int,
    star: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let _ = unsafe {
        crate::leaf::pg_req::try_pg_err(err, || {
            crate::scan::fill::scan::setup::sift_f2_agg_scan_setup(
                s.cast(),
                cols.cast(),
                first,
                star.cast(),
            );
        })
    };
}
pub unsafe fn sift_f2as_pg_agg_scan_end(s: *mut c_void, star: *mut c_void, err: *mut SiftErrBuf) {
    unsafe {
        let scan = &*s.cast::<CAggScan>();
        let (pipe, preagg) = (scan.pipe, scan.preagg);
        if !pipe.is_null() && !star.is_null() {
            let _ = scan::sift_pg_f2scan_agg_star_scan_end(star.cast(), pipe.cast(), err);
        }
        if !preagg.is_null() {
            let _ = crate::leaf::pg_req::try_pg_err(err, || {
                crate::preagg::core::sift_agg_preagg_end(preagg.cast());
            });
        }
        let _ = crate::leaf::pg_req::try_pg_err(err, || {
            crate::scan::fill::scan::setup::sift_f2_agg_scan_end(s.cast());
        });
    }
}
pub unsafe fn sift_f2as_pg_agg_dict_leaves(s: *const c_void, err: *mut SiftErrBuf) -> *const bool {
    let (st, out) = unsafe {
        crate::leaf::pg_req::try_pg_err(err, || {
            crate::scan::fill::sift_f2_agg_dict_leaves(s.cast())
        })
    };
    if let (SiftStatus::Ok, Some(val)) = (st, out) {
        val.cast()
    } else {
        ptr::null()
    }
}
pub unsafe fn sift_f2as_pg_agg_ext_preds(
    spec: *const sift_abi::handles::SiftAggSpec,
    rel: *mut HostRel,
    schema: *const CSiftColSchema,
    first: *const c_int,
    ext_out: *mut *mut CColPred,
    next_out: *mut c_int,
    err: *mut SiftErrBuf,
) {
    let _ = unsafe {
        crate::leaf::pg_req::try_pg_err(err, || {
            crate::scan::zones::ext_preds::sift_f2_agg_ext_preds(
                spec.cast(),
                rel,
                schema.cast(),
                first,
                ext_out.cast(),
                next_out,
            );
        })
    };
}
pub unsafe fn sift_f2as_pg_agg_zone_tests(
    spec: *const sift_abi::handles::SiftAggSpec,
    host: *mut c_void,
    star: *mut c_void,
    nz_out: *mut c_int,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    err: *mut SiftErrBuf,
) -> *const CSiftColPrune {
    let mut r_index1: i32 = 0;
    let (st, out) = unsafe {
        crate::leaf::pg_req::try_pg_err(err, || {
            crate::scan::zones::agg_zones::sift_f2_agg_zone_tests(
                spec.cast(),
                host.cast(),
                star.cast(),
                &raw mut r_index1,
                stats.cast(),
            )
        })
    };
    if let (SiftStatus::Ok, Some(val)) = (st, out) {
        unsafe { *nz_out = r_index1 };
        val.cast()
    } else {
        ptr::null()
    }
}
pub unsafe fn sift_f2as_pg_agg_rows_bound_leaf(s: *const c_void) -> c_int {
    unsafe { sift_f2_agg_rows_bound_leaf(s.cast()) }
}
pub unsafe fn sift_f2as_pg_agg_scan_set_bound(
    scan: *mut sift_abi::HostIndexScan,
    sl: c_int,
    b: *const c_void,
    _err: *mut SiftErrBuf,
) {
    unsafe { sift_f2_scan_set_bound(scan.cast(), sl, b.cast()) };
}
pub unsafe fn sift_f2as_pg_agg_spec_distinct(spec: *const sift_abi::handles::SiftAggSpec) -> bool {
    unsafe { sift_pg_agg_exec::common::spec_calls(&*spec.cast()) }
        .iter()
        .any(|call| call.kind == sift_abi::agg::SAGG_COUNT_DISTINCT)
}
pub unsafe fn sift_f2as_pg_agg_scope_router(
    spec: *const sift_abi::handles::SiftAggSpec,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut r_ptr1: *mut u8 = core::ptr::null_mut();
    let _ = unsafe {
        scan::sift_pg_f2scan_agg_scope_router(
            crate::common::host_arg(spec),
            (&raw mut r_ptr1).cast(),
            err,
        )
    };
    r_ptr1.cast()
}
pub unsafe fn sift_f2as_pg_agg_star_joins_none(star: *const c_void) -> bool {
    unsafe { sift_agg_star_joins_none(star.cast()) }
}
pub unsafe fn sift_f2as_pg_agg_preagg_setup(
    s: *mut c_void,
    rel: *mut HostRel,
    snap: *mut HostSnap,
    first: *const c_int,
    star: *mut c_void,
    cover: bool,
    preds: *const CColPred,
    npreds: c_int,
    skip_io: *mut *const u64,
    nskip_io: &mut c_int,
    plan_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let scan = &*s.cast::<CAggScan>();
        let spec = scan.spec.cast_mut();
        let (group, stats, router) = (scan.group, scan.stats, scan.router.cast_mut());
        let (st, pa_out) = crate::leaf::pg_req::try_pg_err(err, || {
            crate::preagg::core::sift_agg_preagg_begin(
                spec.cast(),
                group.cast(),
                first,
                ptr::null_mut(),
                ptr::null_mut(),
                stats.cast(),
            )
        });
        let (SiftStatus::Ok, Some(pa)) = (st, pa_out) else {
            return ptr::null_mut();
        };
        if !pa.is_null() && !star.is_null() {
            crate::preagg::core::sift_agg_preagg_set_star(pa, star.cast());
        }
        if !rel.is_null() {
            if scan::sift_pg_f2scan_agg_preagg_attach(pa.cast(), rel.cast(), rel.cast(), err)
                != SiftStatus::Ok
            {
                return ptr::null_mut();
            }
        }
        if cover && (star.is_null() || sift_agg_preagg_star_ok(spec.cast())) {
            let mut cr_index2: i32 = *nskip_io;
            let (cst, plan_res) = crate::leaf::pg_req::try_pg_err(err, || {
                crate::preagg::core::stored::sift_agg_preagg_cover(
                    pa,
                    rel,
                    rel,
                    snap,
                    router.cast(),
                    preds.cast(),
                    npreds,
                    skip_io,
                    &raw mut cr_index2,
                )
            });
            if let (SiftStatus::Ok, Some(plan)) = (cst, plan_res) {
                *nskip_io = cr_index2;
                *plan_out = plan.cast();
            }
        }
        pa.cast()
    }
}
pub unsafe fn sift_f2as_pg_agg_par_attach(
    s: *mut c_void,
    rel: *mut HostRel,
    snap: *mut HostSnap,
    first: *const c_int,
    o: &mut CSiftStoreScanOpts,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let scan = s.cast::<CAggScan>();
        let fields = &*scan;
        let mut r_ptr7: *mut u8 = core::ptr::null_mut();
        if scan::sift_pg_f2scan_agg_par_begin(
            crate::common::host_arg(fields.spec),
            fields.group.cast(),
            fields.rows.cast(),
            fields.stats.cast(),
            first.cast_mut(),
            rel.cast(),
            snap.cast(),
            (&raw mut r_ptr7).cast(),
            err,
        ) == SiftStatus::Ok
        {
            let par = r_ptr7.cast();
            (&mut *scan).par = par;
            if !par.is_null() {
                let cbs = cbs_main();
                o.pinwin = sift_agg_par_window(par.cast());
                o.pinwin_done = cbs[9]; // f2as_table_par_done
            }
        }
    }
}
pub unsafe fn sift_f2as_pg_call_chunk_fn(
    fn_ptr: *const c_void,
    arg: *mut c_void,
    bridge_out: &mut *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    if fn_ptr.is_null() {
        return false;
    }
    let mut r = expr::F2AsFilterAction {
        callback: crate::common::host_arg(fn_ptr),
        context: arg.cast(),
        filter: core::ptr::from_mut(bridge_out).cast(),
        ..Default::default()
    };
    unsafe { sift_f2as_filter_action(&mut r, err) == SiftStatus::Ok && r.accepted }
}
pub unsafe fn sift_f2as_pg_filter_pred_zone_leaf(
    spec: *const sift_abi::handles::SiftAggSpec,
    first: *const c_int,
    schema: *const CSiftColSchema,
    pred: *const c_void,
    leaf_out: &mut c_int,
) -> bool {
    unsafe {
        let sch = &*schema;
        sift_agg_filter_pred_zone_leaf(
            spec.cast(),
            first,
            sch.cols.cast(),
            sch.ncols,
            pred,
            leaf_out,
        )
    }
}
pub unsafe fn sift_f2as_pg_agg_fold_batch_begin(
    s: *mut c_void,
    vt: sift_pg_agg_exec::abi::spec::HybridTrusted,
    va: *mut c_void,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let vet = &raw mut (*s.cast::<CAggScan>()).vet;
        sift_agg_vet_fence(vet, *(&raw const vt).cast(), va);
        let _ = scan::sift_pg_f2scan_f2_agg_batch_begin(s.cast(), ptr::null_mut(), err);
    }
}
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
    let (st, out) = unsafe {
        crate::leaf::pg_req::try_pg_err(err, || {
            crate::scan::fill::scan::sift_f2_agg_vet_slice(
                s.cast(),
                part.cast(),
                live,
                tid,
                why as u32,
                off,
                n,
            )
        })
    };
    if let (SiftStatus::Ok, Some(val)) = (st, out) {
        val
    } else {
        0
    }
}
pub unsafe fn sift_f2as_pg_agg_recheck_row(
    fn_ptr: sift_pg_agg_exec::abi::spec::HybridRecheck,
    arg: *mut c_void,
    tid: u64,
    err: *mut SiftErrBuf,
) -> bool {
    if fn_ptr.is_none() {
        return false;
    }
    let mut r = expr::F2AsRecheck {
        callback: fn_ptr,
        context: arg,
        tid,
        ..Default::default()
    };
    unsafe { sift_f2as_recheck(&mut r, err) == SiftStatus::Ok && r.accepted }
}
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
    let _ = unsafe {
        crate::leaf::pg_req::try_pg_err(err, || {
            crate::scan::fill::scan::sift_f2_agg_fold_slice(
                s.cast(),
                views.cast(),
                score,
                tid,
                pgen,
                off,
                n,
            );
        })
    };
}
pub unsafe fn sift_f2as_pg_agg_arms_batch_ctrl(
    s: *mut c_void,
    b: *const CF2Batch,
    begin: bool,
    vis_out: *mut bool,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let scan = &mut *s.cast::<CAggScan>();
        let group = scan.group;
        let grouped = !group.is_null() && scan.pipe.is_null() && scan.emit.is_none();
        if begin {
            let b_m = b.cast_mut();
            if scan::sift_pg_f2scan_f2_agg_batch_begin(s.cast(), b_m.cast(), err) != SiftStatus::Ok
            {
                return;
            }
            if grouped {
                let mask = scan.batch_filter_all_true;
                sift_agg_group_set_filter_all_true(group.cast(), mask);
            }
            if !vis_out.is_null() {
                *vis_out = crate::scan::fill::scan::sift_f2_agg_batch_visible(s.cast(), b.cast());
            }
        } else {
            if grouped {
                sift_agg_group_set_filter_all_true(group.cast(), 0);
            }
            scan.batch_filter_all_true = 0;
            scan.cur_batch = ptr::null();
        }
    }
}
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
    let _ = unsafe {
        crate::leaf::pg_req::try_pg_err(err, || {
            crate::scan::fill::sift_f2_agg_ensure_col_leaves(s.cast(), i, live, false);
            crate::scan::fill::sift_f2_agg_fill_one_col(
                s.cast(),
                i,
                views.cast(),
                tid,
                ptr::null(),
                pgen,
                off,
                n,
                live,
                c_int::from(n_live),
                raises_io,
            );
        })
    };
}
pub unsafe fn sift_f2as_pg_agg_clause_eval(
    gate: *const c_void,
    vecs: *const *const CSiftVec,
    n: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_clause_eval(
            crate::common::host_arg(gate),
            crate::common::host_arg(vecs),
            out.cast(),
            n,
            err,
        )
    };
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
    let _ = unsafe {
        scan::sift_pg_f2scan_f2_agg_fold_prepare(
            s.cast(),
            crate::common::host_arg(views),
            crate::common::host_arg(tid),
            pgen,
            off,
            n,
            err,
        )
    };
}
pub unsafe fn sift_f2as_pg_agg_fuse_dispatch(
    cohort: *mut c_void,
    arg: *mut c_void,
    live: *const u64,
    n_live: u16,
    err: *mut SiftErrBuf,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_agg_fuse_dispatch(
            cohort.cast(),
            arg.cast(),
            crate::common::host_arg(live),
            u32::from(n_live),
            err,
        )
    };
}
pub unsafe fn sift_f2as_pg_agg_arms_scan_run(
    lead: *mut c_void,
    cohort: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut HostSnap,
    zones: *const CSiftColPrune,
    nzones: c_int,
    dict_leaves: *const bool,
    leaves: *const c_int,
    nleaves: c_int,
    arms_ctx: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let agg_scan = lead.cast::<CAggScan>();
    let agg_fuse_cohort = cohort.cast::<CSiftAggFuseCohort>();
    unsafe {
        let state = &mut *agg_scan;
        let vet = (&raw mut state.vet).cast();
        let vis = (&raw mut state.vis).cast::<u8>();
        let stats: *mut c_void = state.stats.cast();
        sift_f2as_pg_vet_begin(vet, heap, snap, stats.cast(), ptr::null_mut(), err);
        if crate::common::err_failed(err) {
            return;
        }
        if crate::leaf::pg_req::try_pg_err(err, || {
            crate::stats::colstat::sift_agg_vis_open(vis.cast(), vet.cast(), index);
        })
        .0 != SiftStatus::Ok
        {
            return;
        }
        let mut br_ptr3: *mut u8 = core::ptr::null_mut();
        if scan::sift_pg_f2scan_index_beginscan(
            heap.cast(),
            index.cast(),
            snap.cast(),
            (&raw mut br_ptr3).cast(),
            nkeys,
            err,
        ) != SiftStatus::Ok
        {
            return;
        }
        let scan = br_ptr3;
        if scan::sift_pg_f2scan_index_rescan(scan.cast(), keys.cast(), nkeys, err) != SiftStatus::Ok
        {
            return;
        }
        let fc = &*agg_fuse_cohort;
        let same_keys: bool = fc.same_keys;
        let uk_n: i32 = fc.union_keys.n;
        if !same_keys && uk_n > 0 {
            let opaque = (&*scan.cast::<IndexScanPrefix>()).opaque;
            (&mut *opaque.cast::<ScanState>()).union_keys = (&raw const fc.union_keys).cast();
        }
        let cbs2 = cbs_main2();
        let cbs1 = cbs_main();
        if crate::leaf::pg_req::try_pg_err(err, || {
            crate::scan::fill::scan::sift_f2_agg_configure_scan(
                lead.cast(),
                scan.cast(),
                index,
                zones,
                nzones,
                dict_leaves.cast_mut(),
                cbs2[1],
            );
        })
        .0 != SiftStatus::Ok
        {
            return;
        }
        crate::scan::am_exec::scan_sink_run_impl(
            scan.cast(),
            cbs1[1], // f2as_arms_sink_cb
            arms_ctx,
            leaves,
            nleaves,
            false,
            &mut *err,
        );
        if crate::common::err_failed(err) {
            return;
        }
        crate::source::datum_sink::sift_f2_agg_flush_grans(lead.cast());
        let _ = scan::sift_pg_f2scan_index_endscan(scan.cast(), err);
        let _ = crate::leaf::pg_req::try_pg_err(err, || {
            crate::stats::colstat::sift_agg_vis_free(vis.cast());
        });
        sift_f2as_pg_vet_end(vet, err);
    }
}
pub unsafe fn sift_f2as_pg_arms_sink_fn() -> *const c_void {
    cbs_main()[1]
}
pub unsafe fn sift_f2as_pg_agg_sink_fn() -> *const c_void {
    cbs_main()[2]
}
pub unsafe fn sift_f2as_pg_preagg_try_granule_fn() -> *const c_void {
    cbs_main()[3]
}
pub unsafe fn sift_f2as_pg_part_dict_offer_fn() -> *const c_void {
    cbs_main()[4]
}
pub unsafe fn sift_f2as_pg_agg_store_key_preds(
    heap: *mut HostRel,
    store: *const CSiftF2Store,
    keys: *const c_void,
    nkeys: c_int,
    out: *mut c_void,
    err: *mut SiftErrBuf,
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
    err: *mut SiftErrBuf,
) -> bool {
    let mut r_flag0: bool = Default::default();
    unsafe {
        scan::sift_pg_f2scan_part_tail_read_ver(
            rel.cast(),
            crate::common::host_arg(e),
            tv_out.cast(),
            &raw mut r_flag0,
            mver,
            err,
        ) == SiftStatus::Ok
            && r_flag0
    }
}
pub unsafe fn sift_f2as_pg_call_f2_sink(
    s: *mut sift_abi::HostF2Scan,
    b: *const CF2Batch,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let ss = &*s.cast::<ScanState>();
        let sink = ss.sink.cast_mut();
        let arg = ss.sink_arg;
        let b_m = b.cast_mut();
        let mut r = expr::F2AsConsume {
            callback: sink.cast(),
            context: arg.cast(),
            row: b_m.cast(),
        };
        let _ = sift_f2as_consume(&mut r, err);
    }
}
pub unsafe fn sift_f2as_pg_part_key_marks(
    rel: *mut HostRel,
    part: *const CSiftPart,
    f: *const CSiftF2Rel,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut r_ptr3: *mut u8 = core::ptr::null_mut();
    let _ = unsafe {
        scan::sift_pg_f2scan_part_key_marks(
            rel.cast(),
            crate::common::host_arg(part),
            crate::common::host_arg(f),
            (&raw mut r_ptr3).cast(),
            err,
        )
    };
    r_ptr3.cast()
}
pub unsafe fn sift_f2as_pg_point_dir_cands(
    rel: *mut HostRel,
    part: *const CSiftPart,
    pd: *const c_void,
    schema: *const CSiftColSchema,
    preds: *const c_void,
    npreds: c_int,
    cands: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r_flag0: bool = Default::default();
    unsafe {
        scan::sift_pg_f2scan_point_dir_cands(
            rel.cast(),
            crate::common::host_arg(part),
            crate::common::host_arg(pd),
            crate::common::host_arg(schema),
            crate::common::host_arg(preds),
            cands.cast(),
            &raw mut r_flag0,
            npreds,
            err,
        ) == SiftStatus::Ok
            && r_flag0
    }
}
