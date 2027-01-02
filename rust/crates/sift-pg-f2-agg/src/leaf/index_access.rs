use crate::common::host_arg;
use crate::leaf::pg_req::{
    cbs_ext, cbs_main, cbs_main2, expr, f2_palloc_in, f2_rel_fields, scan, sift_f2as_attr_info, sift_f2as_compare,
    sift_f2as_compile_preds, sift_f2as_drain, sift_f2as_emit_tid, sift_f2as_index_scan, sift_f2as_interrupts,
    sift_f2as_ioss_take, sift_f2as_lookup, sift_f2as_open_slot, sift_f2as_order_matches, sift_f2as_scan_bound,
    sift_f2as_scan_collect, sift_f2as_scan_count, sift_f2as_scan_plan, sift_f2as_scan_slab, sift_f2as_slab_wanted,
    sift_f2as_slot_drop, sift_f2as_snapshot, sift_f2as_sort_action, sift_f2as_sort_get,
};
use crate::leaf::scan_callbacks::sift_col_v2_ops;
use crate::scan::layout::{OrderedCursor, OrderedScan, ScanState, scan_state};
use crate::sink::image::CSiftStrCell;
use crate::source::pred::CColView;

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostF2Scan, HostMemCtx, HostRel, HostSnap, PgTupleDesc, SiftErrBuf, SiftStatus};
use sift_f2_agg::map_preagg::kmap::pag_enum_hash;
use sift_f2_agg::preagg::live_engine::{pag_bin_f8, pag_bin_i64};
use sift_f2_preagg::fold::exact::{measure_add_f8_exact, nan_fold};
use sift_f2_preagg::wire::{SIFT_PM_HAS_NAN, SIFT_PM_HAS_NINF, SIFT_PM_HAS_PINF, SIFT_PM_SUM_OVERFLOW};
use sift_pg_agg_abi::sys::root_nan_fold::sift_nan_next;
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftVec};
use sift_pg_base::abi::agg_types::CSiftScanRowMask;
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::executor::Slot;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::build::scan::sift_f2_bound_excludes;
use sift_pg_f2_storage::storage::l0::gbuf::pin_cache::sift_f2_pin_release;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::store::op_dispatch::CSiftF2PinSlot;
use sift_pg_sys::pg::IndexScanDescData;
unsafe extern "C" {
    fn qsort_arg(base: *mut u8, nel: usize, width: usize, cmp: *const c_void, arg: *mut c_void);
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
use crate::leaf::scan_planning::scan_mask_empty_rs as sift_scan_mask_empty;
#[inline]
fn sift_f2_pin_slot_detach(sr: &mut CSiftF2PinSlot) {
    if sr.pin.is_null() {
        return;
    }
    unsafe {
        sift_pg_base::pg::dlist::unlink(&raw mut sr.node);
        if !sr.slot.is_null() {
            *sr.slot = ptr::null_mut();
        }
    }
    sr.pin = ptr::null_mut();
    sr.slot = ptr::null_mut();
}
/* ---- Ordered scan & AM leaves (for scan_api.rs) ---- */
pub fn sift_f2as_pg_am_beginscan(index: &HostRel, nkeys: c_int, norderbys: c_int, err: &mut SiftErrBuf) -> *mut c_void {
    let index = index.as_ptr();
    unsafe {
        let s = f2_palloc_in(ptr::null_mut(), size_of::<ScanState>(), true, err).cast::<ScanState>();
        if err.status != 0 {
            return ptr::null_mut();
        }
        let mut r =
            expr::F2AsIndexScan { keys: nkeys, order_by: norderbys, index: (index).cast(), ..Default::default() };
        if sift_f2as_index_scan(&mut r, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let scan = r.scan;
        let mut cr_ptr2 = core::ptr::null_mut();
        if scan::sift_pg_f2scan_mem_allocset_exact_create(
            Default::default(),
            host_arg(c"sift f2 scan".as_ptr()),
            &raw mut cr_ptr2,
            err,
        ) != SiftStatus::Ok
        {
            return ptr::null_mut();
        }
        let (_, ir) = f2_rel_fields(index, false, err);
        let desc = ir.descriptor;
        {
            let sr = &*s;
            sr.hdr.set((&raw const sift_col_v2_ops).cast());
            sr.cx.set(cr_ptr2.cast());
            (*scan.cast::<IndexScanDescData>()).opaque = s.cast();
            scan.byte_add(sift_pg_base::sys::pg_layout().iscan_hitupdesc).cast::<*mut c_void>().write(desc.cast());
            sr.itupdesc.set(desc.cast());
            let mut ioss =
                expr::F2AsIossTake { scan: index.cast(), data: sr.want.as_ptr().cast(), ..Default::default() };
            if sift_f2as_ioss_take(&mut ioss, err) == SiftStatus::Ok {
                sr.project.set(ioss.taken);
            }
        }
        scan.cast()
    }
}
pub fn sift_f2as_pg_am_replay_check(
    rel: &HostRel,
    snap: &HostSnap,
    last_curcid: u32,
    last_cmdid: u32,
    last_mver: u64,
    err: &mut SiftErrBuf,
) -> bool {
    let rel = rel.as_ptr();
    unsafe {
        let mut r = expr::F2AsSnapshot { snapshot: host_arg(snap), ..Default::default() };
        if sift_f2as_snapshot(&mut r, err) != SiftStatus::Ok {
            return false;
        }
        if !r.mvcc || r.snapshot_cid != last_curcid || r.current_cid != last_cmdid {
            return false;
        }
        let mut sr_flag0: bool = Default::default();
        if scan::sift_pg_f2scan_stage_has_pending(rel.cast(), &raw mut sr_flag0, err) != SiftStatus::Ok || sr_flag0 {
            return false;
        }
        let mut mr_value0: u64 = Default::default();

        scan::sift_pg_f2scan_f2_manifest_meta(rel.cast(), true, &raw mut mr_value0, err) == SiftStatus::Ok
            && mr_value0 == last_mver
    }
}
pub fn sift_f2as_pg_am_endscan_free<S>(s: &mut S, cx: Option<&mut HostMemCtx>, err: &mut SiftErrBuf) {
    let s = ptr::from_mut(s);
    let cx = cx.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let want: *mut sift_abi::PgBitmapset = ScanState::of(&*s.cast()).want.get().cast();
        if !want.is_null() {
            crate::leaf::pg_context::sift_r3_pg_bms_free(want.as_mut());
        }

        crate::leaf::pg_context::sift_f2as_pg_mcxt_delete(cx, err);
        crate::leaf::pg_context::sift_f2as_pg_pfree(s.cast());
    }
}
pub fn sift_f2as_pg_scan_errctx(scan: Option<&sift_abi::HostIndexScan>, ctx_buf: &mut [u64; 32], push: bool) {
    unsafe {
        if push {
            let Some(scan) = scan else {
                return;
            };
            let rel = &*(*scan.as_ptr().cast::<IndexScanDescData>()).indexRelation.cast::<HostRel>();
            (crate::host().sift_errctx_push)(ctx_buf.as_mut_ptr().cast(), rel.oid());
        } else {
            (crate::host().sift_errctx_pop)(ctx_buf.as_mut_ptr().cast());
        }
    }
}
pub fn sift_f2as_pg_scan_count(scan: &sift_abi::HostIndexScan, err: &mut SiftErrBuf) {
    let mut r = expr::F2AsScanCount { scan: scan.as_ptr().cast() };
    let _ = unsafe { sift_f2as_scan_count(&mut r, err) };
}
pub fn sift_f2as_pg_scan_prepare_run<S>(scan: &sift_abi::HostIndexScan, s: &S, err: &mut SiftErrBuf) {
    unsafe {
        crate::common::result_to_status(
            err,
            crate::preagg::ord::f2_scan_prepare_err(scan, ScanState::of(&*ptr::from_ref(s).cast())),
        )
    };
}
pub fn sift_f2as_pg_scan_collect<S>(scan: &sift_abi::HostIndexScan, s: &mut S, err: &mut SiftErrBuf) {
    let mut r = expr::F2AsScanCollect { scan: scan.as_ptr().cast(), batch: ptr::from_mut(s).cast() };
    let _ = unsafe { sift_f2as_scan_collect(&mut r, err) };
}
pub fn sift_f2as_pg_scan_emit_tid<S>(scan: &sift_abi::HostIndexScan, s: &mut S, t: u64, err: &mut SiftErrBuf) {
    let mut r = expr::F2AsEmitTid { scan: scan.as_ptr().cast(), batch: ptr::from_mut(s).cast(), tid: t };
    let _ = unsafe { sift_f2as_emit_tid(&mut r, err) };
}
pub fn sift_f2as_pg_tuplesort_get_tid<S>(
    sort: &mut S,
    get: &mut sift_abi::HostSlot,
    fwd: bool,
    t_out: &mut u64,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut r = expr::F2AsSortGet {
            forward: fwd,
            sort: ptr::from_mut(sort).cast(),
            slot: get.as_ptr().cast(),
            ..Default::default()
        };
        if sift_f2as_sort_get(&mut r, err) != SiftStatus::Ok || !r.found {
            return false;
        }
        let read = || {
            *t_out = get.value(0)?.unwrap_or(0) as u64;
            Ok(())
        };
        sift_pg_base::guard::run_ffi(err, read) == SiftStatus::Ok
    }
}
pub fn sift_f2as_pg_tuplesort_op<S>(sort: &mut S, op: c_int, err: &mut SiftErrBuf) {
    let mut r = expr::F2AsSortAction { action: op, sort: ptr::from_mut(sort).cast() };
    let _ = unsafe { sift_f2as_sort_action(&mut r, err) };
}
pub fn sift_f2as_pg_cdi_map_patch<M>(
    cd_map: &M,
    schema: &sift_abi::handles::SiftColSchema,
    g: u32,
    views: &mut [CColView],
    nrows: c_int,
    cx: Option<&mut HostMemCtx>,
    err: &mut SiftErrBuf,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_cdi_map_patch(
            host_arg(cd_map),
            host_arg(schema),
            views.as_mut_ptr().cast(),
            cx.map_or(ptr::null_mut(), ptr::from_mut).cast(),
            g,
            nrows,
            err,
        )
    };
}
pub fn sift_f2as_pg_zone_bound_excludes<B>(bound: Option<&B>, bz: Option<&SiftZone>, has_exc: bool) -> bool {
    unsafe {
        sift_f2_bound_excludes(
            bound.map_or(ptr::null(), ptr::from_ref).cast(),
            bz.map_or(ptr::null(), ptr::from_ref),
            has_exc,
        )
    }
}
pub fn sift_f2as_pg_row_mask_empty(
    row_mask: &CSiftScanRowMask,
    pgen: u64,
    g: u32,
    nrows: c_int,
    has_mask_out: &mut bool,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let fn_p = row_mask.rows as *mut u8;
        let arg = row_mask.arg.cast_mut();
        let mut r =
            expr::F2AsLookup { callback: fn_p.cast(), context: arg.cast(), key: pgen, index: g, ..Default::default() };
        if sift_f2as_lookup(&mut r, err) != SiftStatus::Ok {
            return false;
        }
        let mask = r.result.cast::<u64>();
        *has_mask_out = !mask.is_null();
        !mask.is_null()
            && sift_scan_mask_empty(sift_pg_base::guard::opt_slice(mask, (nrows.max(0) as usize).div_ceil(64)))
    }
}
pub fn sift_f2as_pg_part_dict_load(
    rel: &HostRel,
    part: &CSiftPart,
    leaf: c_int,
    out: &mut CSiftGranuleDict,
    err: &mut SiftErrBuf,
) {
    let mut r_ptr2: *mut core::ffi::c_void = ptr::from_mut(out).cast();
    let _ = unsafe {
        scan::sift_pg_f2scan_part_dict_load(rel.as_ptr().cast(), host_arg(part), (&raw mut r_ptr2).cast(), leaf, err)
    };
}
fn pa_call_sink_at(
    scan_state: &ScanState,
    fn_p: Option<&c_void>,
    d: &c_void,
    payload: &u8,
    err: &mut SiftErrBuf,
) -> bool {
    let fn_p = fn_p.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        let caller_cx: *mut HostMemCtx = scan_state.caller_cx.get();
        let _mcxt = (!caller_cx.is_null()).then(|| sift_pg_base::pg::PgMcxtGuard::switch(caller_cx));
        let mut r = expr::F2AsCompare {
            callback: fn_p.cast_mut().cast(),
            context: scan_state.sink_arg.get().cast(),
            left: host_arg(d),
            right: ptr::from_ref(payload).cast_mut().cast(),
            ..Default::default()
        };
        sift_f2as_compare(&mut r, err) == SiftStatus::Ok && r.matched
    }
}
pub fn sift_f2as_pg_pa_call_part_dict_sink<S, D>(
    s: &S,
    d: &D,
    dicts: &[CSiftGranuleDict],
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let ss = ScanState::of(&*ptr::from_ref(s).cast());
        pa_call_sink_at(ss, ss.part_dict_sink.get().as_ref(), &*ptr::from_ref(d).cast(), &*dicts.as_ptr().cast(), err)
    }
}
pub fn sift_f2as_pg_pa_call_zone_sink<S, D, Z>(s: &S, d: &D, zone: &Z, err: &mut SiftErrBuf) -> bool {
    unsafe {
        let ss = ScanState::of(&*ptr::from_ref(s).cast());
        pa_call_sink_at(ss, ss.zone_sink.get().as_ref(), &*ptr::from_ref(d).cast(), &*ptr::from_ref(zone).cast(), err)
    }
}
pub fn sift_f2as_pg_work_mem_kb() -> usize {
    cbs_ext().work_mem as usize
}
pub fn sift_f2as_pg_ord_check_interrupts(err: &mut SiftErrBuf) {
    let _ = unsafe { sift_f2as_interrupts(err) };
}
pub fn sift_f2as_pg_ord_native_order_matches(scan: &sift_abi::HostIndexScan, err: &mut SiftErrBuf) -> bool {
    unsafe {
        let mut r = expr::F2AsOrderMatches {
            scan: (*scan.as_ptr().cast::<IndexScanDescData>()).indexRelation.cast(),
            ..Default::default()
        };
        sift_f2as_order_matches(&mut r, err) == SiftStatus::Ok && r.matches
    }
}
pub(crate) fn sift_f2as_pg_ord_sort_begin<S>(s: &S, os: &OrderedScan, err: &mut SiftErrBuf) {
    unsafe {
        crate::common::result_to_status(
            err,
            crate::preagg::ord::f2_sort_begin_err(ScanState::of(&*ptr::from_ref(s).cast()), os),
        )
    };
}
pub fn sift_f2as_pg_ord_sink_fn() -> *const c_void {
    cbs_main()[0]
}
pub fn sift_f2as_pg_view_datum_idx<D>(
    d: &D,
    cv: &CColView,
    r: c_int,
    val: &mut u64,
    tupdesc: &PgTupleDesc,
    att_idx: c_int,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut ar = expr::F2AsAttrInfo { index: att_idx, descriptor: host_arg(tupdesc), ..Default::default() };
        if sift_f2as_attr_info(&mut ar, err) != SiftStatus::Ok {
            return false;
        }

        crate::preagg::ord::f2_view_datum_err(
            ptr::from_ref(d).cast(),
            cv,
            r,
            ptr::from_mut(val).cast(),
            ar.by_value,
            ar.length as i16,
        )
        .unwrap_or_else(|e| {
            sift_pg_base::guard::write_error(err, &e);
            false
        })
    }
}
pub fn sift_f2as_pg_ord_scan_slab(
    rel: &HostRel,
    s: &mut HostF2Scan,
    f: &CSiftF2Rel,
    schema: &CSiftColSchema,
    e: &CSiftPartitionEntry,
    l0_head: u32,
    px: Option<&sift_abi::HostPendingIndex>,
    snap: Option<&HostSnap>,
    err: &mut SiftErrBuf,
) {
    let mut r = expr::F2AsScanSlab {
        relation: rel.as_ptr().cast(),
        scan: s.as_ptr().cast(),
        store: host_arg(f),
        schema: host_arg(schema),
        entry: host_arg(e),
        pending: host_arg(px.map_or(ptr::null(), ptr::from_ref)),
        snapshot: snap.map_or(ptr::null_mut(), HostSnap::as_ptr).cast(),
        head: l0_head,
    };
    let _ = unsafe { sift_f2as_scan_slab(&mut r, err) };
}
pub fn sift_f2as_pg_ord_qsort_rows<R, O>(rows: &mut [R], stride: usize, os: &mut O) {
    let cmp = cbs_main2()[1]; // f2as_ord_row_qcmp
    unsafe { qsort_arg(rows.as_mut_ptr().cast(), rows.len(), stride, cmp, ptr::from_mut(os).cast()) };
}
pub fn sift_f2as_pg_ord_reg_release<O>(pcx: Option<&mut HostMemCtx>, os: &mut O, err: &mut SiftErrBuf) {
    let pcx = pcx.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        use sift_pg_f2_storage::storage::store::types_scan::CMemCtxCallback;
        let cb = (f2_palloc_in(pcx, size_of::<CMemCtxCallback>(), false, err)).cast::<CMemCtxCallback>();
        if err.status != 0 {
            return;
        }

        super::pg_context::init_scan_callback(&mut *cb, cbs_main()[6], ptr::from_mut(os).cast());
        sift_pg_base::pg::externs::MemoryContextRegisterResetCallback(pcx, cb.cast());
    }
}
pub fn sift_f2as_pg_slab_wanted<S>(
    rel: &HostRel,
    s: &S,
    e: &CSiftPartitionEntry,
    tv: &CSiftPartTailView,
    err: &mut SiftErrBuf,
) -> bool {
    let mut r = expr::F2AsSlabWanted {
        slab: rel.as_ptr().cast(),
        keys: host_arg(s),
        window: host_arg(e),
        spec: host_arg(tv),
        ..Default::default()
    };
    unsafe { sift_f2as_slab_wanted(&mut r, err) == SiftStatus::Ok && r.wanted }
}
pub(crate) fn sift_f2as_pg_ord_part_open(
    os: &OrderedScan,
    c: &mut OrderedCursor,
    pin: &mut CSiftF2PartPin,
    d: &CSiftPartDesc,
    pcx: Option<&mut HostMemCtx>,
    err: &mut SiftErrBuf,
) -> c_int {
    unsafe {
        if scan::sift_pg_f2scan_f2_pin_slot_attach(
            ptr::from_mut(pin).cast(),
            (&raw mut c.pin_slot).cast(),
            (&raw mut c.pin).cast(),
            err,
        ) != SiftStatus::Ok
        {
            return 0;
        }
        let s = ScanState::of(&*os.s.cast());
        s.part.set(d);
        let mut sr_index1: i32 = 0;
        let nspans = if scan::sift_pg_f2scan_f2_granule_spans(
            os.rel.cast(),
            pin.part_ptr().cast(),
            host_arg(os.f),
            s.keys.as_ptr().cast(),
            s.keyplan.as_ptr().cast(),
            (&raw mut c.spans).cast(),
            pcx.map_or(ptr::null_mut(), ptr::from_mut).cast(),
            &raw mut sr_index1,
            err,
        ) == SiftStatus::Ok
        {
            sr_index1
        } else {
            0
        };
        c.nspans = nspans;
        nspans
    }
}
pub(crate) fn sift_f2as_pg_ord_part_slot_open(
    os: &OrderedScan,
    c: &mut OrderedCursor,
    e: &CSiftPartitionEntry,
    tv: &CSiftPartTailView,
    mver: u64,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut r = expr::F2AsOpenSlot {
            relation: os.rel.cast(),
            scan: os.s.cast(),
            slot: (&raw mut c.slot).cast(),
            schema: host_arg(os.schema),
            entry: host_arg(e),
            tail: host_arg(tv),
            pin: c.pin.cast(),
            snapshot: os.snap.cast(),
            context: (&raw mut c.remote_pf).cast(),
            manifest_version: mver,
            ..Default::default()
        };
        sift_f2as_open_slot(&mut r, err) == SiftStatus::Ok && r.opened
    }
}
pub fn sift_f2as_pg_pin_slot_detach(slot: Option<&mut CSiftF2PinSlot>, pin: &mut CSiftF2PartPin) {
    unsafe {
        if let Some(slot) = slot {
            sift_f2_pin_slot_detach(slot);
        }
        pin.ext_holds -= 1;
        sift_f2_pin_release(ptr::from_mut(pin).cast());
    }
}
pub fn sift_f2as_pg_active_snap(err: &mut SiftErrBuf) -> *mut c_void {
    let mut r = expr::F2AsSnapshot { ..Default::default() };
    let _ = unsafe { sift_f2as_snapshot(&mut r, err) };
    r.active.cast()
}
pub fn sift_f2as_pg_tupdesc_byval(td: &PgTupleDesc, att_idx: c_int) -> bool {
    let mut r = expr::F2AsAttrInfo { index: att_idx, descriptor: host_arg(td), ..Default::default() };
    let mut eb = SiftErrBuf::zero();
    let _ = unsafe { sift_f2as_attr_info(&mut r, &mut eb) };
    r.by_value
}
pub fn sift_f2as_pg_compile_preds<S>(s: &mut S, schema: &CSiftColSchema, err: &mut SiftErrBuf) {
    let mut r = expr::F2AsCompilePreds { scan: ptr::from_mut(s).cast(), predicates: host_arg(schema) };
    let _ = unsafe { sift_f2as_compile_preds(&mut r, err) };
}
pub fn sift_f2as_pg_scan_plan_get<S>(
    rel: &HostRel,
    s: &mut S,
    plo_out: &mut c_int,
    phi_out: &mut c_int,
    err: &mut SiftErrBuf,
) -> *const c_void {
    let s = ptr::from_mut(s);
    unsafe {
        let mut r = expr::F2AsScanPlan { scan: rel.as_ptr().cast(), key: s.cast(), ..Default::default() };
        if sift_f2as_scan_plan(&mut r, err) != SiftStatus::Ok {
            return ptr::null();
        }
        let plan = r.plan;
        let hull = &mut (*ScanState::of(&*s.cast()).keys.as_ptr()).hull;
        let lo: *mut u8 = if hull.has_lo { (&raw mut hull.lo).cast() } else { ptr::null_mut() };
        let hi = if hull.has_hi { &raw mut hull.hi } else { ptr::null_mut() };
        let mut r1 = expr::F2AsScanBound { first: true, scan: plan.cast(), bound: lo.cast(), ..Default::default() };
        let _ = sift_f2as_scan_bound(&mut r1, err);
        let plo = r1.index;
        let mut r2 =
            expr::F2AsScanBound { first: false, count: plo, scan: plan.cast(), bound: hi.cast(), ..Default::default() };
        let _ = sift_f2as_scan_bound(&mut r2, err);
        *plo_out = plo;
        *phi_out = r2.index;
        plan.cast()
    }
}
pub fn sift_f2as_pg_scan_sort_drain_begin<S>(s: &mut S, err: &mut SiftErrBuf) {
    let s = ptr::from_mut(s);
    unsafe {
        crate::common::result_to_status(
            err,
            crate::preagg::ord::f2_sort_begin_err(ScanState::of(&*s.cast()), ptr::null()),
        );
        if err.status != 0 {
            return;
        }
        let cbs = cbs_main();
        let mut r = expr::F2AsDrain { scan: s.cast(), emit: (cbs[9]).cast() };
        let _ = sift_f2as_drain(&mut r, err);
    }
}
pub fn sift_f2as_pg_scan_sort_end_pg<S, P, G>(
    sort: &mut S,
    put: Option<&mut P>,
    get: Option<&mut G>,
    err: &mut SiftErrBuf,
) {
    unsafe {
        sift_f2as_pg_tuplesort_op(sort, 4, err);
        let mut r = expr::F2AsSlotDrop { slot: put.map_or(ptr::null_mut(), ptr::from_mut).cast() };
        let _ = sift_f2as_slot_drop(&mut r, err);
        r.slot = get.map_or(ptr::null_mut(), ptr::from_mut).cast();
        let _ = sift_f2as_slot_drop(&mut r, err);
    }
}
pub fn sift_f2as_pg_scan_survey(scan: &mut HostF2Scan, err: &mut SiftErrBuf) -> u64 {
    let scan = ptr::from_mut(scan);
    unsafe {
        let state = scan_state(&*scan.cast());
        state.survey.set(true);
        let mut ctx = [0u64; 32];
        sift_f2as_pg_scan_errctx(scan.cast::<sift_abi::HostIndexScan>().as_ref(), &mut ctx, true);
        sift_f2as_pg_scan_prepare_run(&*scan.cast(), &*state.host().as_ptr(), err);
        if err.status == 0 {
            sift_f2as_pg_scan_collect(&*scan.cast(), &mut *state.host().as_ptr(), err);
        }
        sift_f2as_pg_scan_errctx(scan.cast::<sift_abi::HostIndexScan>().as_ref(), &mut ctx, false);
        if err.status != 0 { 0 } else { state.survey_granules.get() }
    }
}
mod live_elements;
pub use live_elements::*;
/* ---- Map dim & dyn preds leaves (for agg_qual_dim.rs) ---- */
pub fn sift_f2as_pg_pgexpr_eval<P, B>(pg: &mut P, in_vecs: &mut [*const CSiftVec], bs: &mut B, err: &mut SiftErrBuf) {
    let _ = unsafe {
        scan::sift_pg_f2scan_agg_pgexpr_eval(
            ptr::from_mut(pg).cast(),
            in_vecs.as_mut_ptr().cast(),
            ptr::from_mut(bs).cast(),
            err,
        )
    };
}
