use crate::common::host_arg;
use crate::leaf::pg::{CF2Batch, CSiftStoreScanOpts};
use crate::leaf::pg_req::{
    cbs_main, cbs_main2, expr, f2_cur_mcxt, f2_rel_close, f2_rel_fields, scan, sift_f2as_consume,
    sift_f2as_filter_action, sift_f2as_recheck, sift_f2as_slot_attr, sift_f2as_stat_add,
};
use crate::scan::fill::CAggScan;

use crate::scan::layout::{ScanState, scan_state};
use crate::scan::zones::CSiftColPrune;
use crate::source::pred::CColView;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::execution_kernels::vet::sift_agg_vet_fence;
use sift_pg_agg_exec::shared::plan::fuse_scope::CSiftAggFuseCohort;
use sift_pg_f2_scope::scope::unnest::run::host::sift_agg_star_joins_none;
use sift_pg_f2_storage::storage::abi::base::CColPred;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftColSchema, CSiftF2Rel, CSiftF2Store, CSiftPart, CSiftPartTailView, CSiftPartitionEntry, CSiftRowBuf,
};
use sift_pg_sys::pg::IndexScanDescData;
#[inline]
pub(crate) unsafe fn sift_agg_preagg_star_ok(spec: *const sift_abi::handles::SiftAggSpec) -> bool {
    unsafe { sift_pg_agg_plan::plan::node::misc::sift_agg_preagg_star_ok(spec.cast()) }
}
#[inline]
fn sift_agg_par_window(par: &mut sift_abi::handles::SiftAggParScan) -> *mut c_void {
    unsafe { sift_pg_agg_exec::compat::agg_pwt_ffi::par_threads_run::sift_agg_par_window(par.as_ptr().cast()).cast() }
}
/* ---- AggRead / AggTableArms / AggScanArms / Frontier / Prefetch leaves ---- */
pub fn sift_f2as_pg_rel_open_pair(
    indexoid: u32,
    idx_out: &mut *mut HostRel,
    heap_out: &mut *mut HostRel,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let idx = crate::leaf::pg_req::f2_rel_open(1, indexoid, 1, err);
        if idx.is_null() {
            return;
        }
        *idx_out = idx;
        let (_, ir) = f2_rel_fields(idx, false, err);
        let heap = crate::leaf::pg_req::f2_rel_open(2, ir.heap_oid, 1, err);
        if !heap.is_null() {
            *heap_out = heap;
        }
    }
}
pub fn sift_f2as_pg_rel_close_pair(idx: &HostRel, heap: &HostRel, dirty_rows: u64, err: &mut SiftErrBuf) {
    unsafe {
        if dirty_rows > 0 {
            let mut sr = expr::F2AsStatAdd { statistic: 11, amount: dirty_rows as i64 };
            let _ = sift_f2as_stat_add(&mut sr, err);
        }
        let _ = f2_rel_close(2, heap.as_ptr(), 1, err);
        let _ = f2_rel_close(1, idx.as_ptr(), 1, err);
    }
}
pub fn sift_f2as_pg_vet_begin<V, F>(
    vet: &mut V,
    heap: Option<&HostRel>,
    snap: Option<&HostSnap>,
    stats: Option<&mut sift_abi::handles::SiftAggScanStats>,
    fence_ctx: Option<&mut F>,
    err: &mut SiftErrBuf,
) {
    let vet_p = ptr::from_mut(vet).cast::<c_void>();
    let heap_p = heap.map_or(ptr::null_mut(), HostRel::as_ptr);
    let snap_p = snap.map_or(ptr::null_mut(), |s| s.as_ptr());
    let stats_p = stats.map_or(ptr::null_mut(), ptr::from_mut);
    let fence_p = fence_ctx.map_or(ptr::null_mut(), ptr::from_mut).cast::<c_void>();
    unsafe {
        if scan::sift_pg_f2scan_agg_vet_begin(vet_p.cast(), heap_p.cast(), snap_p.cast(), stats_p.cast(), err)
            == SiftStatus::Ok
            && !fence_p.is_null()
        {
            let idx: *mut HostRel = (*fence_p.cast::<crate::scan::batch::bridge::CF2AggCtx>()).index;
            let cbs2 = cbs_main2();
            crate::preagg::core::host::run_pg_res((), || crate::stats::vis::ask_index(&mut *vet_p.cast(), &*idx));
            sift_agg_vet_fence(
                &mut *vet_p.cast(),
                *(&raw const cbs2[0]).cast(),
                sift_pg_base::pg::borrow::PgRef::from_raw(fence_p.cast::<crate::scan::batch::bridge::CF2AggCtx>()),
            );
        }
    }
}
pub fn sift_f2as_pg_vet_end<V>(vet: &mut V, err: &mut SiftErrBuf) {
    let _ = unsafe { scan::sift_pg_f2scan_agg_vet_end(ptr::from_mut(vet).cast(), err) };
}
pub fn sift_f2as_pg_vet_mask<V>(vet: &mut V, tid: &[u64], why: c_int, mask: &mut [u64], err: &mut SiftErrBuf) -> u16 {
    let mut r_oid0: u32 = Default::default();
    if unsafe {
        scan::sift_pg_f2scan_agg_vet_mask(
            ptr::from_mut(vet).cast(),
            host_arg(tid.as_ptr()),
            mask.as_mut_ptr().cast(),
            &raw mut r_oid0,
            tid.len() as c_int,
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
pub fn sift_f2as_pg_vet_fetch(
    vet: &mut sift_pg_agg_exec::scan::vet::CSiftAggVet,
    addr: u64,
    attnos: &[i16],
    vals: &mut [u64],
    nl: &mut [bool],
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut r_flag0: bool = Default::default();
        if scan::sift_pg_f2scan_agg_vet_fetch(ptr::from_mut(vet).cast(), &raw mut r_flag0, addr, err) != SiftStatus::Ok
            || !r_flag0
        {
            return false;
        }
        let slot: *mut sift_abi::HostSlot = vet.slot.cast();
        for (i, &attno) in attnos.iter().enumerate() {
            let mut sr = expr::F2AsSlotAttr { slot: slot.cast(), attribute: i32::from(attno), ..Default::default() };
            if sift_f2as_slot_attr(&mut sr, err) != SiftStatus::Ok {
                return false;
            }
            vals[i] = sr.datum;
            nl[i] = sr.is_null;
        }
        true
    }
}
pub fn sift_f2as_pg_cd_view_tail(
    plan: Option<&sift_pg_sys::pg::Plan>,
    e: &CSiftPartitionEntry,
) -> *const CSiftPartTailView {
    unsafe {
        plan.and_then(|p| {
            sift_pg_table::leaf::cd_disk::sift_col_delta_view_tail(
                &*ptr::from_ref(p).cast::<sift_pg_table::types::CSiftPlanSnapshot>(),
                e,
            )
        })
        .map_or(ptr::null(), ptr::from_ref)
    }
}
pub fn sift_f2as_pg_rowbuf_view(rb: &CSiftRowBuf, lf: c_int, err: &mut SiftErrBuf) -> CColView {
    let mut out = <CColView as sift_pg_base::zero::FromZeros>::new_zeroed();
    let mut r_ptr1: *mut core::ffi::c_void = (&raw mut out).cast();
    let _ = unsafe { scan::sift_pg_f2scan_f2_rowbuf_view(host_arg(rb), (&raw mut r_ptr1).cast(), lf, err) };
    out
}
pub fn sift_f2as_pg_agg_scan_end<T>(s: &mut CAggScan<'_>, star: Option<&mut T>, err: &mut SiftErrBuf) {
    let star_p = star.map_or(ptr::null_mut(), ptr::from_mut).cast::<c_void>();
    unsafe {
        let (pipe, preagg) = (
            s.pipe.map_or(ptr::null_mut(), ptr::NonNull::as_ptr).cast::<core::ffi::c_void>(),
            s.preagg.map_or(ptr::null_mut(), |h| h.as_ptr()),
        );
        if !pipe.is_null() && !star_p.is_null() {
            let _ = scan::sift_pg_f2scan_agg_star_scan_end(star_p.cast(), pipe.cast(), err);
        }
        if !preagg.is_null() {
            let _ = crate::leaf::pg_req::try_pg_err(err, || {
                crate::preagg::core::host::run_pg_res((), || {
                    crate::preagg::core::preagg_end_inner(&mut *preagg.cast())
                });
            });
        }
        let _ = crate::leaf::pg_req::try_pg_err(err, || {
            crate::scan::fill::scan::setup::sift_f2_agg_scan_end(Some(s));
        });
    }
}
pub fn sift_f2as_pg_agg_scan_set_bound<B>(
    scan: &sift_abi::HostIndexScan,
    sl: c_int,
    b: Option<&B>,
    _err: &mut SiftErrBuf,
) {
    let state = scan_state(scan);
    state.bound.set(b.map_or(ptr::null(), ptr::from_ref).cast());
    state.bound_sink_leaf.set(sl);
}
pub fn sift_f2as_pg_agg_spec_distinct(spec: &sift_abi::handles::SiftAggSpec) -> bool {
    unsafe { &(*ptr::from_ref(spec).cast::<sift_pg_agg_abi::agg::CSiftAggSpec>()).calls }
        .iter()
        .any(|call| call.kind == sift_abi::agg::SAGG_COUNT_DISTINCT)
}
pub fn sift_f2as_pg_agg_scope_router(spec: &sift_abi::handles::SiftAggSpec, err: &mut SiftErrBuf) -> *const c_void {
    let mut r_ptr1: *mut u8 = ptr::null_mut();
    let _ = unsafe { scan::sift_pg_f2scan_agg_scope_router(host_arg(spec), (&raw mut r_ptr1).cast(), err) };
    r_ptr1.cast()
}
pub fn sift_f2as_pg_agg_star_joins_none<T>(star: Option<&T>) -> bool {
    unsafe { sift_agg_star_joins_none(star.map_or(ptr::null(), ptr::from_ref).cast()) }
}
pub fn sift_f2as_pg_agg_preagg_setup(
    scan: &mut CAggScan<'_>,
    rel: Option<&HostRel>,
    snap: Option<&HostSnap>,
    first: Option<&c_int>,
    star: Option<&mut sift_abi::handles::SiftAggStarRun>,
    cover: bool,
    preds: &[CColPred],
    skip_io: &mut *const u64,
    nskip_io: &mut c_int,
    plan_out: &mut *const c_void,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let first = first.map_or(ptr::null(), ptr::from_ref);
    let star = star.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let spec = ptr::from_ref(scan.spec).cast_mut();
        let (group, stats, router) = (
            scan.group.map_or(ptr::null_mut(), |h| h.as_ptr()),
            scan.stats.as_ptr(),
            scan.router.map_or(ptr::null_mut(), |h| h.as_ptr()),
        );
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
            crate::preagg::core::sift_agg_preagg_set_star(
                pa.as_mut(),
                star.cast::<sift_abi::handles::SiftAggStarRun>().as_ref(),
            );
        }
        if let Some(open) = rel {
            if scan::sift_pg_f2scan_agg_preagg_attach(pa.cast(), open, open, err) != SiftStatus::Ok {
                return ptr::null_mut();
            }
            if cover
                && *nskip_io == 0
                && let Some(par) = pa.as_mut()
                && (star.is_null() || sift_agg_preagg_star_ok(spec.cast()))
            {
                match crate::preagg::core::stored::preagg_cover_inner(
                    par,
                    open,
                    open,
                    snap,
                    router.cast::<sift_abi::handles::SiftScopeRouter>().as_ref(),
                    sift_pg_base::guard::opt_slice(preds.as_ptr().cast(), preds.len()),
                ) {
                    Ok(Some(coverage)) => {
                        *skip_io = coverage.skip.as_ptr();
                        *nskip_io = coverage.count;
                        *plan_out = coverage.plan.as_ptr().cast();
                    }
                    Ok(None) => *plan_out = ptr::null(),
                    Err(e) => {
                        sift_pg_base::guard::write_error(err, &e);
                        return ptr::null_mut();
                    }
                }
            }
        }
        pa.cast()
    }
}
pub fn sift_f2as_pg_agg_par_attach(
    s: &mut CAggScan<'_>,
    rel: &HostRel,
    snap: Option<&HostSnap>,
    first: Option<&c_int>,
    o: &mut CSiftStoreScanOpts,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut r_ptr7: *mut u8 = ptr::null_mut();
        if scan::sift_pg_f2scan_agg_par_begin(
            host_arg(s.spec),
            s.group.map_or(ptr::null_mut(), |h| h.as_ptr()).cast(),
            s.rows.map_or(ptr::null_mut(), |h| h.as_ptr()).cast(),
            s.stats.as_ptr().cast(),
            first.map_or(ptr::null_mut(), |f| ptr::from_ref(f).cast_mut()),
            rel.as_ptr().cast(),
            snap.map_or(ptr::null_mut(), HostSnap::as_ptr).cast(),
            (&raw mut r_ptr7).cast(),
            err,
        ) == SiftStatus::Ok
        {
            let par = r_ptr7.cast::<sift_abi::handles::SiftAggParScan>().as_ref();
            s.par = par;
            if let Some(par) = par {
                o.pinwin = sift_agg_par_window(&mut *par.as_ptr().cast());
            }
        }
    }
}
pub fn sift_f2as_pg_call_chunk_fn<F, A>(
    fn_ptr: Option<&F>,
    arg: Option<&mut A>,
    bridge_out: &mut *const c_void,
    err: &mut SiftErrBuf,
) -> bool {
    let Some(fn_ptr) = fn_ptr else { return false };
    let mut r = expr::F2AsFilterAction {
        callback: host_arg(fn_ptr),
        context: arg.map_or(ptr::null_mut(), ptr::from_mut).cast(),
        filter: ptr::from_mut(bridge_out).cast(),
        ..Default::default()
    };
    unsafe { sift_f2as_filter_action(&mut r, err) == SiftStatus::Ok && r.accepted }
}
pub fn sift_f2as_pg_agg_recheck_row<T>(
    fn_ptr: sift_pg_agg_exec::abi::spec::HybridRecheck,
    arg: Option<&mut T>,
    tid: u64,
    err: &mut SiftErrBuf,
) -> bool {
    if fn_ptr.is_none() {
        return false;
    }
    let mut r = expr::F2AsRecheck {
        callback: fn_ptr,
        context: arg.map_or(ptr::null_mut(), ptr::from_mut).cast(),
        tid,
        ..Default::default()
    };
    unsafe { sift_f2as_recheck(&mut r, err) == SiftStatus::Ok && r.accepted }
}
pub fn sift_f2as_pg_agg_clause_eval<G>(
    gate: &G,
    vecs: &[*const CSiftVec],
    n: c_int,
    out: &mut [u64],
    err: &mut SiftErrBuf,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_clause_eval(host_arg(gate), host_arg(vecs.as_ptr()), out.as_mut_ptr().cast(), n, err)
    };
}
pub fn sift_f2as_pg_agg_fuse_dispatch<C, A>(
    cohort: &mut C,
    arg: &mut A,
    live: &mut [u64],
    n_live: u16,
    err: &mut SiftErrBuf,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_agg_fuse_dispatch(
            ptr::from_mut(cohort).cast(),
            ptr::from_mut(arg).cast(),
            live.as_mut_ptr(),
            u32::from(n_live),
            err,
        )
    };
}
pub fn sift_f2as_pg_agg_arms_scan_run<K, A>(
    state: &mut CAggScan<'_>,
    fc: &CSiftAggFuseCohort,
    heap: Option<&HostRel>,
    index: &HostRel,
    keys: Option<&mut K>,
    nkeys: c_int,
    snap: Option<&HostSnap>,
    zones: &[CSiftColPrune],
    dict_leaves: Option<&bool>,
    leaves: &[c_int],
    nleaves: c_int,
    arms_ctx: &mut A,
    err: &mut SiftErrBuf,
) {
    let heap_p = heap.map_or(ptr::null_mut(), HostRel::as_ptr);
    let index_p = index.as_ptr();
    let keys_p = keys.map_or(ptr::null_mut(), ptr::from_mut);
    let snap_p = snap.map_or(ptr::null_mut(), HostSnap::as_ptr);
    let dict_leaves_p = dict_leaves.map_or(ptr::null_mut(), |d| ptr::from_ref(d).cast_mut());
    unsafe {
        let vet = &mut state.vet;
        let vis = (&raw mut state.vis).cast::<u8>();
        sift_f2as_pg_vet_begin::<_, c_void>(
            vet,
            heap,
            snap,
            state.stats.as_ptr().cast::<sift_abi::handles::SiftAggScanStats>().as_mut(),
            None,
            err,
        );
        let vet: *mut c_void = ptr::from_mut(vet).cast();
        if err.status != 0 {
            return;
        }
        if crate::leaf::pg_req::try_pg_err(err, || {
            crate::stats::vis::sift_agg_vis_open(vis.cast(), vet.cast(), Some(index));
        })
        .0 != SiftStatus::Ok
        {
            return;
        }
        let mut br_ptr3: *mut u8 = ptr::null_mut();
        if scan::sift_pg_f2scan_index_beginscan(
            heap_p.cast(),
            index_p.cast(),
            snap_p.cast(),
            (&raw mut br_ptr3).cast(),
            nkeys,
            err,
        ) != SiftStatus::Ok
        {
            return;
        }
        let scan = br_ptr3;
        if scan::sift_pg_f2scan_index_rescan(scan.cast(), keys_p.cast(), nkeys, err) != SiftStatus::Ok {
            return;
        }
        let same_keys: bool = fc.same_keys;
        let uk_n: i32 = fc.union_keys.n;
        if !same_keys && uk_n > 0 {
            let opaque = (&*scan.cast::<IndexScanDescData>()).opaque;
            ScanState::of(&*opaque.cast()).union_keys.set((&raw const fc.union_keys).cast());
        }
        let cbs1 = cbs_main();
        let configured = crate::scan::fill::scan::configure_scan_impl(
            state,
            &*scan.cast(),
            index,
            zones,
            ptr::NonNull::new(dict_leaves_p),
            ptr::NonNull::new((crate::source::scan_arms::offer_part as *mut ()).cast()),
        );
        if crate::common::result_to_status(err, configured) != SiftStatus::Ok {
            return;
        }
        crate::common::result_to_status(
            err,
            crate::scan::am_exec::scan_sink_run_impl(
                &*scan.cast(),
                sift_pg_agg_exec::store_scan::ScanCallback::new(
                    ptr::NonNull::new(cbs1[1]),
                    ptr::from_mut(arms_ctx).cast(),
                ),
                Some(&leaves[..nleaves as usize]),
                false,
            ),
        );
        if err.status != 0 {
            return;
        }
        state.flush_grans();
        let _ = scan::sift_pg_f2scan_index_endscan(scan.cast(), err);
        let _ = crate::leaf::pg_req::try_pg_err(err, || {
            crate::stats::vis::sift_agg_vis_free(vis.cast());
        });
        sift_f2as_pg_vet_end(&mut *vet, err);
    }
}
pub fn sift_f2as_pg_preagg_try_granule_fn() -> *const c_void {
    cbs_main()[3]
}
pub fn sift_f2as_pg_agg_store_key_preds<K>(
    heap: &HostRel,
    store: &CSiftF2Store,
    keys: Option<&K>,
    nkeys: c_int,
    out: &mut sift_pg_f2_scope::shared::CSiftStoreQuals,
    err: &mut SiftErrBuf,
) {
    let cx = f2_cur_mcxt();
    unsafe {
        crate::common::result_to_status(
            err,
            crate::proj::host::sift_r3_pg_store_key_preds(
                heap,
                store,
                keys.map_or(ptr::null(), ptr::from_ref).cast(),
                nkeys,
                cx.as_ref(),
                ptr::from_mut(out).cast(),
            ),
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
        scan::sift_pg_f2scan_part_tail_read_ver(rel.cast(), host_arg(e), tv_out.cast(), &raw mut r_flag0, mver, err)
            == SiftStatus::Ok
            && r_flag0
    }
}
pub(crate) fn sift_f2as_pg_call_f2_sink(ss: &ScanState, b: &CF2Batch, err: &mut SiftErrBuf) {
    unsafe {
        let mut r = expr::F2AsConsume {
            callback: ss.sink.get().cast_mut().cast(),
            context: ss.sink_arg.get().cast(),
            row: ptr::from_ref(b).cast_mut().cast(),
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
    let mut r_ptr3: *mut u8 = ptr::null_mut();
    let _ = unsafe {
        scan::sift_pg_f2scan_part_key_marks(rel.cast(), host_arg(part), host_arg(f), (&raw mut r_ptr3).cast(), err)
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
            host_arg(part),
            host_arg(pd),
            host_arg(schema),
            host_arg(preds),
            cands.cast(),
            &raw mut r_flag0,
            npreds,
            err,
        ) == SiftStatus::Ok
            && r_flag0
    }
}
