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
    let mut r_ptr0: *mut u8 = core::ptr::null_mut();
    if unsafe { scan::sift_pg_f2scan_relation_open((&raw mut r_ptr0).cast(), indexoid, 1, 1, err) }
        != SiftStatus::Ok
    {
        return;
    }
    let idx = r_ptr0;
    *idx_out = idx.cast();
    let (_, ir) = unsafe { f2_rel_fields(idx.cast(), false, err) };
    let mut hr_ptr0: *mut u8 = core::ptr::null_mut();
    if unsafe {
        scan::sift_pg_f2scan_relation_open((&raw mut hr_ptr0).cast(), ir.heap_oid, 1, 2, err)
    } == SiftStatus::Ok
    {
        *heap_out = hr_ptr0.cast();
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
            (tid.cast_mut()).cast(),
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
    let mut out = unsafe { core::mem::zeroed::<CColView>() };
    let mut r_ptr1: *mut core::ffi::c_void = (&raw mut out).cast();
    let _ = unsafe {
        scan::sift_pg_f2scan_f2_rowbuf_view(
            (rb.cast_mut()).cast(),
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
        scan::sift_pg_f2scan_f2_agg_scan_setup(
            s.cast(),
            (cols.cast_mut()).cast(),
            (first.cast_mut()).cast(),
            star.cast(),
            err,
        )
    };
}
pub unsafe fn sift_f2as_pg_agg_scan_end(s: *mut c_void, star: *mut c_void, err: *mut SiftErrBuf) {
    unsafe {
        let scan = s.cast::<CAggScan>();
        let (pipe, preagg) = ((*scan).pipe, (*scan).preagg);
        if !pipe.is_null() && !star.is_null() {
            let _ = scan::sift_pg_f2scan_agg_star_scan_end(star.cast(), pipe.cast(), err);
        }
        if !preagg.is_null() {
            let _ = scan::sift_pg_f2scan_agg_preagg_end(preagg.cast(), err);
        }
        let _ = scan::sift_pg_f2scan_f2_agg_scan_end(s.cast(), err);
    }
}
pub unsafe fn sift_f2as_pg_agg_dict_leaves(s: *const c_void, err: *mut SiftErrBuf) -> *const bool {
    let mut r_ptr1: *mut u8 = core::ptr::null_mut();
    let _ = unsafe {
        scan::sift_pg_f2scan_f2_agg_dict_leaves(
            (s.cast_mut()).cast(),
            (&raw mut r_ptr1).cast(),
            err,
        )
    };
    r_ptr1.cast()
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
        scan::sift_pg_f2scan_f2_agg_ext_preds(
            (spec.cast_mut()).cast(),
            rel.cast(),
            (schema.cast_mut()).cast(),
            (first.cast_mut()).cast(),
            ext_out.cast(),
            next_out.cast(),
            err,
        )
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
    let mut r_ptr4: *mut u8 = core::ptr::null_mut();
    let mut r_index1: i32 = Default::default();
    if unsafe {
        scan::sift_pg_f2scan_f2_agg_zone_tests(
            (spec.cast_mut()).cast(),
            host.cast(),
            star.cast(),
            stats.cast(),
            (&raw mut r_ptr4).cast(),
            &raw mut r_index1,
            err,
        )
    } == SiftStatus::Ok
    {
        unsafe { *nz_out = r_index1 };
        r_ptr4.cast()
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
            (spec.cast_mut()).cast(),
            (&raw mut r_ptr1).cast(),
            err,
        )
    };
    r_ptr1.cast()
}
pub unsafe fn sift_f2as_pg_agg_star_joins_none(star: *const c_void) -> bool {
    unsafe { sift_agg_star_joins_none(star.cast()) }
}
#[derive(Debug)]
pub struct SiftF2asPgAggPreaggSetupArgs<'a0> {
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
    pub err: *mut SiftErrBuf,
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
    }: SiftF2asPgAggPreaggSetupArgs<'_>,
) -> *mut c_void {
    unsafe {
        let scan = &*s.cast::<CAggScan>();
        let spec = scan.spec.cast_mut();
        let (group, stats, router) = (scan.group, scan.stats, scan.router.cast_mut());
        let mut r_ptr4: *mut u8 = core::ptr::null_mut();
        if scan::sift_pg_f2scan_agg_preagg_begin(
            spec.cast(),
            group.cast(),
            first.cast_mut().cast(),
            stats.cast(),
            (&raw mut r_ptr4).cast(),
            err,
        ) != SiftStatus::Ok
        {
            return ptr::null_mut();
        }
        let pa = r_ptr4;
        if !pa.is_null() && !star.is_null() {
            let _ = scan::sift_pg_f2scan_agg_preagg_set_star(pa.cast(), star.cast(), err);
        }
        if !rel.is_null() {
            if scan::sift_pg_f2scan_agg_preagg_attach(pa.cast(), rel.cast(), rel.cast(), err)
                != SiftStatus::Ok
            {
                return ptr::null_mut();
            }
        }
        if cover && (star.is_null() || sift_agg_preagg_star_ok(spec.cast())) {
            let mut cr_ptr7: *mut u8 = core::ptr::null_mut();
            let mut cr_index2: i32 = *nskip_io;
            if scan::sift_pg_f2scan_agg_preagg_cover(
                pa.cast(),
                rel.cast(),
                rel.cast(),
                snap.cast(),
                router.cast(),
                preds.cast_mut().cast(),
                skip_io.cast(),
                (&raw mut cr_ptr7).cast(),
                npreds,
                &raw mut cr_index2,
                err,
            ) == SiftStatus::Ok
            {
                *nskip_io = cr_index2;
                *plan_out = cr_ptr7.cast();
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
            fields.spec.cast_mut().cast(),
            fields.group.cast(),
            fields.rows.cast(),
            fields.stats.cast(),
            first.cast_mut().cast(),
            rel.cast(),
            snap.cast(),
            (&raw mut r_ptr7).cast(),
            err,
        ) == SiftStatus::Ok
        {
            let par = r_ptr7.cast();
            (*scan).par = par;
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
    let mut r = sift_pg_base::req!(expr::F2AsFilterAction; callback: (fn_ptr.cast_mut()).cast(), context: (arg).cast(), filter: core::ptr::from_mut(bridge_out).cast());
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
        sift_agg_filter_pred_zone_leaf(
            spec.cast(),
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
#[derive(Debug)]
pub struct SiftF2asPgAggVetSliceArgs {
    pub s: *mut c_void,
    pub part: *const CSiftPartDesc,
    pub live: *const u64,
    pub tid: *const u64,
    pub why: c_int,
    pub off: c_int,
    pub n: c_int,
    pub err: *mut SiftErrBuf,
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
    }: SiftF2asPgAggVetSliceArgs,
) -> u16 {
    let mut r_oid0: u32 = Default::default();
    if unsafe {
        scan::sift_pg_f2scan_f2_agg_vet_batch(
            s.cast(),
            (part.cast_mut()).cast(),
            (live.cast_mut()).cast(),
            (tid.cast_mut()).cast(),
            &raw mut r_oid0,
            why,
            off,
            n,
            err,
        )
    } == SiftStatus::Ok
    {
        r_oid0 as u16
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
    let mut r = sift_pg_base::req!(expr::F2AsRecheck; callback: fn_ptr, context: arg, tid: tid);
    unsafe { sift_f2as_recheck(&mut r, err) == SiftStatus::Ok && r.accepted }
}
#[derive(Debug)]
pub struct SiftF2asPgAggFoldSliceArgs {
    pub s: *mut c_void,
    pub views: *const c_void,
    pub score: *const f32,
    pub tid: *const u64,
    pub pgen: u64,
    pub off: c_int,
    pub n: c_int,
    pub err: *mut SiftErrBuf,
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
    }: SiftF2asPgAggFoldSliceArgs,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_f2_agg_fold_batch(
            s.cast(),
            (views.cast_mut()).cast(),
            (score.cast_mut()).cast(),
            (tid.cast_mut()).cast(),
            pgen,
            off,
            n,
            err,
        )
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
        let scan = s.cast::<CAggScan>();
        let group = (*scan).group;
        let grouped = !group.is_null() && (*scan).pipe.is_null() && (*scan).emit.is_none();
        if begin {
            if scan::sift_pg_f2scan_f2_agg_batch_begin(s.cast(), b.cast_mut().cast(), err)
                != SiftStatus::Ok
            {
                return;
            }
            if grouped {
                let mask = (*scan).batch_filter_all_true;
                sift_agg_group_set_filter_all_true(group.cast(), mask);
            }
            if !vis_out.is_null() {
                let mut vr_flag0: bool = Default::default();
                if scan::sift_pg_f2scan_f2_agg_batch_visible(
                    s.cast(),
                    b.cast_mut().cast(),
                    &raw mut vr_flag0,
                    err,
                ) == SiftStatus::Ok
                {
                    *vis_out = vr_flag0;
                }
            }
        } else {
            if grouped {
                sift_agg_group_set_filter_all_true(group.cast(), 0);
            }
            (*scan).batch_filter_all_true = 0;
            (*scan).cur_batch = ptr::null();
        }
    }
}
#[derive(Debug)]
pub struct SiftF2asPgAggArmsFillColArgs {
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
    pub err: *mut SiftErrBuf,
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
    }: SiftF2asPgAggArmsFillColArgs,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_f2_agg_ensure_col_leaves(
            s.cast(),
            (views.cast_mut()).cast(),
            (tid.cast_mut()).cast(),
            (live.cast_mut()).cast(),
            raises_io.cast(),
            u32::from(n_live),
            pgen,
            i,
            off,
            n,
            err,
        )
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
            (gate.cast_mut()).cast(),
            (vecs.cast_mut()).cast(),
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
            (views.cast_mut()).cast(),
            (tid.cast_mut()).cast(),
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
            (live.cast_mut()).cast(),
            u32::from(n_live),
            err,
        )
    };
}
#[derive(Debug)]
pub struct SiftF2asPgAggArmsScanRunArgs {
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
    pub err: *mut SiftErrBuf,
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
    }: SiftF2asPgAggArmsScanRunArgs,
) {
    let agg_scan = lead.cast::<CAggScan>();
    let agg_fuse_cohort = cohort.cast::<CSiftAggFuseCohort>();
    unsafe {
        let state = agg_scan;
        let vet = (&raw mut (*state).vet).cast();
        let vis = (&raw mut (*state).vis).cast::<u8>();
        let stats: *mut c_void = (*agg_scan).stats.cast();
        sift_f2as_pg_vet_begin(vet, heap, snap, stats.cast(), ptr::null_mut(), err);
        if crate::common::err_failed(err) {
            return;
        }
        if scan::sift_pg_f2scan_agg_vis_open(vis.cast(), vet.cast(), index.cast(), err)
            != SiftStatus::Ok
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
        let same_keys: bool = (*agg_fuse_cohort).same_keys;
        let uk_n: i32 = (*agg_fuse_cohort).union_keys.n;
        if !same_keys && uk_n > 0 {
            let opaque = (*scan.cast::<IndexScanPrefix>()).opaque;
            (*opaque.cast::<ScanState>()).union_keys =
                (&raw const (*agg_fuse_cohort).union_keys).cast();
        }
        let cbs2 = cbs_main2();
        let cbs1 = cbs_main();
        if scan::sift_pg_f2scan_f2_agg_configure_scan(
            lead.cast(),
            scan.cast(),
            index.cast(),
            zones.cast_mut().cast(),
            dict_leaves.cast_mut().cast(),
            cbs2[1].cast(),
            nzones,
            err,
        ) != SiftStatus::Ok
        {
            return;
        }
        let st = crate::scan::fetch_part::sift_r3_rs_scan_sink_run(
            scan.cast(),
            cbs1[1], // f2as_arms_sink_cb
            arms_ctx,
            leaves,
            nleaves,
            false,
            &mut *err,
        );
        if st != SiftStatus::Ok {
            return;
        }
        let _ = scan::sift_pg_f2scan_f2_agg_flush_grans(lead.cast(), err);
        let _ = scan::sift_pg_f2scan_index_endscan(scan.cast(), err);
        let _ = scan::sift_pg_f2scan_agg_vis_free(vis.cast(), err);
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
    let cx = { f2_cur_mcxt() };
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
            (e.cast_mut()).cast(),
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
    let scan_state = s.cast::<ScanState>();
    unsafe {
        let sink = (*scan_state).sink.cast_mut();
        let arg = (*scan_state).sink_arg;
        let mut r = expr::F2AsConsume {
            callback: sink.cast(),
            context: arg.cast(),
            row: b.cast_mut().cast(),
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
            (part.cast_mut()).cast(),
            (f.cast_mut()).cast(),
            (&raw mut r_ptr3).cast(),
            err,
        )
    };
    r_ptr3.cast()
}
#[derive(Debug)]
pub struct SiftF2asPgPointDirCandsArgs {
    pub rel: *mut HostRel,
    pub part: *const CSiftPart,
    pub pd: *const c_void,
    pub schema: *const CSiftColSchema,
    pub preds: *const c_void,
    pub npreds: c_int,
    pub cands: *mut c_void,
    pub err: *mut SiftErrBuf,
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
    }: SiftF2asPgPointDirCandsArgs,
) -> bool {
    let mut r_flag0: bool = Default::default();
    unsafe {
        scan::sift_pg_f2scan_point_dir_cands(
            rel.cast(),
            (part.cast_mut()).cast(),
            (pd.cast_mut()).cast(),
            (schema.cast_mut()).cast(),
            (preds.cast_mut()).cast(),
            cands.cast(),
            &raw mut r_flag0,
            npreds,
            err,
        ) == SiftStatus::Ok
            && r_flag0
    }
}
