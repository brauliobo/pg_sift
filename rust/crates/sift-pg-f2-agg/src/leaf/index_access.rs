use crate::leaf::pg_req::{
    cbs_ext, cbs_main, cbs_main2, expr, f2_mcxt_switch, f2_palloc_in, f2_rel_fields, scan,
    sift_f2as_attr_info, sift_f2as_compare, sift_f2as_compile_preds, sift_f2as_drain,
    sift_f2as_emit_tid, sift_f2as_index_scan, sift_f2as_interrupts, sift_f2as_ioss_take,
    sift_f2as_lookup, sift_f2as_open_slot, sift_f2as_order_matches, sift_f2as_scan_bound,
    sift_f2as_scan_collect, sift_f2as_scan_count, sift_f2as_scan_plan, sift_f2as_scan_slab,
    sift_f2as_slab_wanted, sift_f2as_slot_action, sift_f2as_slot_drop, sift_f2as_snapshot,
    sift_f2as_sort_action, sift_f2as_sort_get,
};
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::scan::layout::{IndexScanPrefix, OrderedCursor, OrderedScan, ScanState};
use crate::scan::zones::sift_f2_scan_set_dyn_preds;
use crate::sink::image::CSiftStrCell;
use crate::source::pred::CColView;
use crate::two::core::abi_ops::{
    pag_bins, pag_fact_bins, pag_fact_enum, pag_fact_enum_nn, pag_fact_meas, pag_measure,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostF2Scan, HostMemCtx, HostRel, HostSnap, PgTupleDesc, SiftErrBuf, SiftStatus};
use sift_f2_agg::map_preagg::kmap::pag_enum_hash;
use sift_f2_agg::preagg::live_engine::{pag_bin_f8, pag_bin_i64};
use sift_f2_preagg::fold::exact::{measure_add_f8_exact, nan_fold};
use sift_f2_preagg::wire::{
    SIFT_PM_HAS_NAN, SIFT_PM_HAS_NINF, SIFT_PM_HAS_PINF, SIFT_PM_SUM_OVERFLOW,
};
use sift_pg_agg_abi::sys::root_nan_fold::sift_nan_next;
use sift_pg_agg_exec::gpu::scan_api::CSiftScanRowMask;
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftVec};
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftPart, CSiftPartDesc, CSiftPartTailView,
    CSiftPartitionEntry,
};
use sift_pg_f2_storage::storage::build::scan::sift_f2_bound_excludes;
use sift_pg_f2_storage::storage::col_delta::srv_scan::sift_cdi_map_granule;
use sift_pg_f2_storage::storage::l0::gbuf::pin_cache::sift_f2_pin_release;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::root::ops::sift_col_v2_ops;
use sift_pg_f2_storage::storage::store::op_dispatch::CSiftF2PinSlot;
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
unsafe fn sift_f2_pin_slot_detach(s: *mut c_void) {
    let s = s.cast::<CSiftF2PinSlot>();
    unsafe {
        if (*s).pin.is_null() {
            return;
        }
        let node = &raw mut (*s).node;
        let (prev, next) = ((*node).prev, (*node).next);
        if !prev.is_null() {
            (*prev).next = next;
        }
        if !next.is_null() {
            (*next).prev = prev;
        }
        if !(*s).slot.is_null() {
            *(*s).slot = ptr::null_mut();
        }
        (*s).pin = ptr::null_mut();
        (*s).slot = ptr::null_mut();
    }
}
/* ---- Ordered scan & AM leaves (for scan_api.rs) ---- */
pub unsafe fn sift_f2as_pg_am_beginscan(
    index: *mut HostRel,
    nkeys: c_int,
    norderbys: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let s = unsafe {
        f2_palloc_in(ptr::null_mut(), size_of::<ScanState>(), true, err).cast::<ScanState>()
    };
    if crate::common::err_failed(err) {
        return ptr::null_mut();
    }
    let mut r = expr::F2AsIndexScan {
        keys: nkeys,
        order_by: norderbys,
        index: (index).cast(),
        ..Default::default()
    };
    if unsafe { sift_f2as_index_scan(&mut r, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let scan = r.scan;
    let mut cr_ptr2 = core::ptr::null_mut();
    if unsafe {
        scan::sift_pg_f2scan_mem_allocset_exact_create(
            Default::default(),
            (c"sift f2 scan".as_ptr().cast_mut()).cast(),
            &raw mut cr_ptr2,
            err,
        )
    } != SiftStatus::Ok
    {
        return ptr::null_mut();
    }
    let (_, ir) = unsafe { f2_rel_fields(index, false, err) };
    let desc = ir.descriptor;
    unsafe {
        (*s).hdr = (&raw const sift_col_v2_ops).cast();
        (*s).cx = cr_ptr2.cast();
        (*scan.cast::<IndexScanPrefix>()).opaque = s.cast();
        scan.byte_add(sift_pg_base::sys::pg_layout().iscan_hitupdesc)
            .cast::<*mut c_void>()
            .write(desc.cast());
        (*s).itupdesc = desc.cast();
    }
    let mut ioss = expr::F2AsIossTake {
        scan: index.cast(),
        data: unsafe { (&raw mut (*s).want).cast() },
        ..Default::default()
    };
    if unsafe { sift_f2as_ioss_take(&mut ioss, err) } == SiftStatus::Ok {
        unsafe { (*s).project = ioss.taken }; // project
    }
    scan.cast()
}
pub unsafe fn sift_f2as_pg_am_replay_check(
    rel: *mut HostRel,
    snap: *const HostSnap,
    last_curcid: u32,
    last_cmdid: u32,
    last_mver: u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = expr::F2AsSnapshot {
        snapshot: (snap.cast_mut()).cast(),
        ..Default::default()
    };
    if unsafe { sift_f2as_snapshot(&mut r, err) } != SiftStatus::Ok {
        return false;
    }
    if !r.mvcc || r.snapshot_cid != last_curcid || r.current_cid != last_cmdid {
        return false;
    }
    let mut sr_flag0: bool = Default::default();
    if unsafe { scan::sift_pg_f2scan_stage_has_pending(rel.cast(), &raw mut sr_flag0, err) }
        != SiftStatus::Ok
        || sr_flag0
    {
        return false;
    }
    let mut mr_value0: u64 = Default::default();
    unsafe {
        scan::sift_pg_f2scan_f2_manifest_meta(rel.cast(), true, &raw mut mr_value0, err)
            == SiftStatus::Ok
            && mr_value0 == last_mver
    }
}
pub unsafe fn sift_f2as_pg_am_endscan_free(
    s: *mut c_void,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) {
    let want: *mut sift_abi::PgBitmapset = unsafe { (*s.cast::<ScanState>()).want.cast() };
    if !want.is_null() {
        unsafe { crate::leaf::pg_context::sift_r3_pg_bms_free(want) };
    }
    unsafe {
        crate::leaf::pg_context::sift_f2as_pg_mcxt_delete(cx, err);
        crate::leaf::pg_context::sift_f2as_pg_pfree(s);
    }
}
pub unsafe fn sift_f2as_pg_scan_errctx(
    scan: *mut sift_abi::HostIndexScan,
    ctx_buf: *mut c_void,
    push: bool,
) {
    if push {
        if scan.is_null() {
            return;
        }
        let rel: *mut HostRel = unsafe { (*scan.cast::<IndexScanPrefix>()).index_rel.cast() };
        let mut eb = SiftErrBuf::default();
        let (_, r) = unsafe { crate::leaf::pg_req::f2_rel_fields(rel, false, &mut eb) };
        unsafe { (crate::host().sift_errctx_push)(ctx_buf.cast(), r.oid) };
    } else {
        unsafe { (crate::host().sift_errctx_pop)(ctx_buf.cast()) };
    }
}
pub unsafe fn sift_f2as_pg_scan_count(scan: *mut sift_abi::HostIndexScan, err: *mut SiftErrBuf) {
    let mut r = expr::F2AsScanCount {
        scan: (scan).cast(),
    };
    let _ = unsafe { sift_f2as_scan_count(&mut r, err) };
}
pub unsafe fn sift_f2as_pg_scan_prepare_run(
    scan: *mut sift_abi::HostIndexScan,
    s: *mut c_void,
    err: *mut SiftErrBuf,
) {
    unsafe { crate::preagg::ord::f2_scan_prepare_err(scan, s, &mut *err) };
}
pub unsafe fn sift_f2as_pg_scan_collect(
    scan: *mut sift_abi::HostIndexScan,
    s: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut r = expr::F2AsScanCollect {
        scan: (scan).cast(),
        batch: (s).cast(),
    };
    let _ = unsafe { sift_f2as_scan_collect(&mut r, err) };
}
pub unsafe fn sift_f2as_pg_scan_emit_tid(
    scan: *mut sift_abi::HostIndexScan,
    s: *mut c_void,
    t: u64,
    err: *mut SiftErrBuf,
) {
    let mut r = expr::F2AsEmitTid {
        scan: (scan).cast(),
        batch: (s).cast(),
        tid: t,
    };
    let _ = unsafe { sift_f2as_emit_tid(&mut r, err) };
}
pub unsafe fn sift_f2as_pg_tuplesort_get_tid(
    sort: *mut c_void,
    get: *mut c_void,
    fwd: bool,
    t_out: &mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = expr::F2AsSortGet {
        forward: fwd,
        sort: (sort).cast(),
        slot: (get).cast(),
        ..Default::default()
    };
    if unsafe { sift_f2as_sort_get(&mut r, err) } != SiftStatus::Ok || !r.found {
        return false;
    }
    let mut gr = expr::F2AsSlotAction {
        action: 4,
        slot: (get).cast(),
        ..Default::default()
    };
    let _ = unsafe { sift_f2as_slot_action(&mut gr, err) };
    let (_, sr) = unsafe { expr::read_slot_info(get.cast(), err) };
    let vals = sr.values.cast::<u64>();
    unsafe { *t_out = *vals };
    true
}
pub unsafe fn sift_f2as_pg_tuplesort_op(sort: *mut c_void, op: c_int, err: *mut SiftErrBuf) {
    let mut r = expr::F2AsSortAction {
        action: op,
        sort: (sort).cast(),
    };
    let _ = unsafe { sift_f2as_sort_action(&mut r, err) };
}
pub unsafe fn sift_f2as_pg_cdi_map_granule(cd_map: *const c_void, g: u32) -> *const c_void {
    unsafe { sift_cdi_map_granule(cd_map.cast(), g).cast() }
}
pub unsafe fn sift_f2as_pg_cdi_map_patch(
    cd_map: *const c_void,
    schema: *const sift_abi::handles::SiftColSchema,
    g: u32,
    views: *mut CColView,
    nrows: c_int,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_cdi_map_patch(
            (cd_map.cast_mut()).cast(),
            (schema.cast_mut()).cast(),
            views.cast(),
            cx.cast(),
            g,
            nrows,
            err,
        )
    };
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
    has_mask_out: &mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    let scan_row_mask = row_mask.cast::<CSiftScanRowMask>();
    let fn_p = unsafe { (*scan_row_mask).rows as *mut u8 };
    let arg = unsafe { (*scan_row_mask).arg.cast_mut() };
    let mut r = expr::F2AsLookup {
        callback: (fn_p).cast(),
        context: (arg).cast(),
        key: pgen,
        index: g,
        ..Default::default()
    };
    if unsafe { sift_f2as_lookup(&mut r, err) } != SiftStatus::Ok {
        return false;
    }
    let mask = r.result.cast::<u64>();
    *has_mask_out = !mask.is_null();
    !mask.is_null() && unsafe { sift_scan_mask_empty(mask, nrows) }
}
pub unsafe fn sift_f2as_pg_part_dict_load(
    rel: *mut HostRel,
    part: *const CSiftPart,
    leaf: c_int,
    out: *mut CSiftGranuleDict,
    err: *mut SiftErrBuf,
) {
    let mut r_ptr2: *mut core::ffi::c_void = (out).cast();
    let _ = unsafe {
        scan::sift_pg_f2scan_part_dict_load(
            rel.cast(),
            (part.cast_mut()).cast(),
            (&raw mut r_ptr2).cast(),
            leaf,
            err,
        )
    };
}
unsafe fn pa_call_sink_at(
    s: *mut HostF2Scan,
    fn_p: *const c_void,
    d: *const c_void,
    payload: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let scan_state = s.cast::<ScanState>();
    let caller_cx: *mut HostMemCtx = unsafe { (*scan_state).caller_cx };
    let fn_p = fn_p.cast_mut();
    let arg = unsafe { (*scan_state).sink_arg };
    let old = if !caller_cx.is_null() {
        unsafe { f2_mcxt_switch(caller_cx) }
    } else {
        ptr::null_mut()
    };
    let mut r = expr::F2AsCompare {
        callback: (fn_p).cast(),
        context: (arg).cast(),
        left: (d.cast_mut()).cast(),
        right: (payload).cast(),
        ..Default::default()
    };
    let ok = unsafe { sift_f2as_compare(&mut r, err) == SiftStatus::Ok && r.matched };
    if !caller_cx.is_null() {
        let _ = unsafe { f2_mcxt_switch(old) };
    }
    ok
}
pub unsafe fn sift_f2as_pg_pa_call_part_dict_sink(
    s: *mut HostF2Scan,
    d: *const c_void,
    dicts: *const CSiftGranuleDict,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        pa_call_sink_at(
            s,
            (*s.cast::<ScanState>()).part_dict_sink,
            d,
            dicts.cast_mut().cast(),
            err,
        )
    }
}
pub unsafe fn sift_f2as_pg_pa_call_zone_sink(
    s: *mut HostF2Scan,
    d: *const c_void,
    zone: *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        pa_call_sink_at(
            s,
            (*s.cast::<ScanState>()).zone_sink,
            d,
            zone.cast_mut().cast(),
            err,
        )
    }
}
pub unsafe fn sift_f2as_pg_work_mem_kb() -> usize {
    cbs_ext().work_mem as usize
}
pub unsafe fn sift_f2as_pg_ord_check_interrupts(err: *mut SiftErrBuf) {
    let _ = unsafe { sift_f2as_interrupts(err) };
}
pub unsafe fn sift_f2as_pg_ord_native_order_matches(
    scan: *mut sift_abi::HostIndexScan,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = expr::F2AsOrderMatches {
        scan: unsafe { (*scan.cast::<IndexScanPrefix>()).index_rel.cast() },
        ..Default::default()
    };
    unsafe { sift_f2as_order_matches(&mut r, err) == SiftStatus::Ok && r.matches }
}
pub unsafe fn sift_f2as_pg_ord_sort_begin(s: *mut c_void, os: *const c_void, err: *mut SiftErrBuf) {
    unsafe { crate::preagg::ord::f2_sort_begin_err(s, os, &mut *err) };
}
pub unsafe fn sift_f2as_pg_ord_sink_fn() -> *const c_void {
    cbs_main()[0]
}
pub unsafe fn sift_f2as_pg_view_datum_idx(
    d: *const c_void,
    cv: *const CColView,
    r: c_int,
    val: *mut u64,
    tupdesc: *const PgTupleDesc,
    att_idx: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut ar = expr::F2AsAttrInfo {
        index: att_idx,
        descriptor: (tupdesc.cast_mut()).cast(),
        ..Default::default()
    };
    if unsafe { sift_f2as_attr_info(&mut ar, err) } != SiftStatus::Ok {
        return false;
    }
    unsafe {
        crate::preagg::ord::f2_view_datum_err(
            d.cast(),
            cv,
            r,
            val.cast(),
            ar.by_value,
            ar.length as i16,
            &mut *err,
        )
    }
}
#[derive(Debug)]
pub struct SiftF2asPgOrdScanSlabArgs {
    pub rel: *mut HostRel,
    pub s: *mut HostF2Scan,
    pub f: *const CSiftF2Rel,
    pub schema: *const CSiftColSchema,
    pub e: *const CSiftPartitionEntry,
    pub l0_head: u32,
    pub px: *const sift_abi::HostPendingIndex,
    pub snap: *mut HostSnap,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_ord_scan_slab(
    SiftF2asPgOrdScanSlabArgs {
        rel,
        s,
        f,
        schema,
        e,
        l0_head,
        px,
        snap,
        err,
    }: SiftF2asPgOrdScanSlabArgs,
) {
    let mut r = expr::F2AsScanSlab {
        relation: rel.cast(),
        scan: s.cast(),
        store: f.cast_mut().cast(),
        schema: schema.cast_mut().cast(),
        entry: e.cast_mut().cast(),
        pending: px.cast_mut().cast(),
        snapshot: snap.cast(),
        head: l0_head,
    };
    let _ = unsafe { sift_f2as_scan_slab(&mut r, err) };
}
pub unsafe fn sift_f2as_pg_ord_qsort_rows(
    rows: *mut c_void,
    nrows: usize,
    stride: usize,
    os: *mut c_void,
) {
    let cmp = { cbs_main2()[2] }; // f2as_ord_row_qcmp
    unsafe { qsort_arg(rows.cast(), nrows, stride, cmp, os) };
}
pub unsafe fn sift_f2as_pg_ord_reg_release(
    pcx: *mut HostMemCtx,
    os: *mut c_void,
    err: *mut SiftErrBuf,
) {
    use sift_pg_f2_storage::storage::store::types_scan::CMemCtxCallback;
    let cb = unsafe { f2_palloc_in(pcx, size_of::<CMemCtxCallback>(), false, err) }
        .cast::<CMemCtxCallback>();
    if crate::common::err_failed(err) {
        return;
    }
    unsafe { super::pg_context::init_scan_callback(cb, cbs_main()[7], os) };
    let _ = unsafe {
        scan::sift_pg_f2scan_memory_context_register_reset_callback(pcx.cast(), cb.cast(), err)
    };
}
pub unsafe fn sift_f2as_pg_slab_wanted(
    rel: *mut HostRel,
    s: *const c_void,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = expr::F2AsSlabWanted {
        slab: (rel).cast(),
        keys: (s.cast_mut()).cast(),
        window: (e.cast_mut()).cast(),
        spec: (tv.cast_mut()).cast(),
        ..Default::default()
    };
    unsafe { sift_f2as_slab_wanted(&mut r, err) == SiftStatus::Ok && r.wanted }
}
pub unsafe fn sift_f2as_pg_ord_part_open(
    os: *mut c_void,
    c: *mut c_void,
    pin: *mut CSiftF2PartPin,
    d: *const CSiftPartDesc,
    pcx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> c_int {
    let os = os.cast::<OrderedScan>();
    let c = c.cast::<OrderedCursor>();

    if unsafe {
        scan::sift_pg_f2scan_f2_pin_slot_attach(
            pin.cast(),
            (&raw mut (*c).pin_slot).cast(),
            (&raw mut (*c).pin).cast(),
            err,
        )
    } != SiftStatus::Ok
    {
        return 0;
    }
    let s = unsafe { (*os).s };
    unsafe { (*s.cast::<ScanState>()).part = d }; // s->part = d
    let mut sr_index1: i32 = 0;
    let nspans = if unsafe {
        scan::sift_pg_f2scan_f2_granule_spans(
            (*os).rel.cast(),
            (*pin).part.cast(),
            (*os).f.cast_mut().cast(),
            (&raw mut (*s.cast::<ScanState>()).keys).cast(),
            (&raw mut (*s.cast::<ScanState>()).keyplan).cast(),
            (&raw mut (*c).spans).cast(),
            pcx.cast(),
            &raw mut sr_index1,
            err,
        )
    } == SiftStatus::Ok
    {
        sr_index1
    } else {
        0
    };
    unsafe { (*c).nspans = nspans };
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
    let os = os.cast::<OrderedScan>();
    let c = c.cast::<OrderedCursor>();
    let mut r = expr::F2AsOpenSlot {
        relation: unsafe { (*os).rel.cast() },
        scan: unsafe { (*os).s.cast() },
        slot: unsafe { (&raw mut (*c).slot).cast() },
        schema: unsafe { (*os).schema.cast_mut().cast() },
        entry: e.cast_mut().cast(),
        tail: tv.cast_mut().cast(),
        pin: unsafe { (*c).pin.cast() },
        snapshot: unsafe { (*os).snap.cast() },
        context: unsafe { (&raw mut (*c).remote_pf).cast() },
        manifest_version: mver,
        ..Default::default()
    };
    unsafe { sift_f2as_open_slot(&mut r, err) == SiftStatus::Ok && r.opened }
}
pub unsafe fn sift_f2as_pg_pin_slot_detach(slot: *mut sift_abi::HostSlot, pin: *mut c_void) {
    unsafe {
        sift_f2_pin_slot_detach(slot.cast());
        (*pin.cast::<CSiftF2PartPin>()).ext_holds -= 1;
        sift_f2_pin_release(pin.cast());
    }
}
pub unsafe fn sift_f2as_pg_active_snap(err: *mut SiftErrBuf) -> *mut c_void {
    let mut r = expr::F2AsSnapshot {
        ..Default::default()
    };
    let _ = unsafe { sift_f2as_snapshot(&mut r, err) };
    r.active.cast()
}
pub unsafe fn sift_f2as_pg_tupdesc_byval(td: *const PgTupleDesc, att_idx: c_int) -> bool {
    let mut r = expr::F2AsAttrInfo {
        ..Default::default()
    };
    let mut eb = SiftErrBuf::zero();
    r.index = att_idx;
    r.descriptor = td.cast_mut().cast();
    let _ = unsafe { sift_f2as_attr_info(&mut r, &mut eb) };
    r.by_value
}
pub unsafe fn sift_f2as_pg_compile_preds(
    s: *mut c_void,
    schema: *const CSiftColSchema,
    err: *mut SiftErrBuf,
) {
    let mut r = expr::F2AsCompilePreds {
        scan: (s).cast(),
        predicates: (schema.cast_mut()).cast(),
    };
    let _ = unsafe { sift_f2as_compile_preds(&mut r, err) };
}
pub unsafe fn sift_f2as_pg_scan_plan_get(
    rel: *mut HostRel,
    s: *mut c_void,
    plo_out: &mut c_int,
    phi_out: &mut c_int,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let scan_state = s.cast::<ScanState>();
    let mut r = expr::F2AsScanPlan {
        scan: rel.cast(),
        key: s.cast(),
        ..Default::default()
    };
    if unsafe { sift_f2as_scan_plan(&mut r, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    let plan = r.plan;
    let has_lo: bool = unsafe { (*scan_state).keys.hull.has_lo };
    let has_hi: bool = unsafe { (*scan_state).keys.hull.has_hi };
    let lo: *mut u8 = if has_lo {
        unsafe { (&raw mut (*scan_state).keys.hull.lo).cast() }
    } else {
        ptr::null_mut()
    };
    let hi = if has_hi {
        unsafe { &raw mut (*scan_state).keys.hull.hi }
    } else {
        ptr::null_mut()
    };
    let mut r1 = expr::F2AsScanBound {
        first: true,
        scan: (plan).cast(),
        bound: (lo).cast(),
        ..Default::default()
    };
    let _ = unsafe { sift_f2as_scan_bound(&mut r1, err) };
    let plo = r1.index;
    let mut r2 = expr::F2AsScanBound {
        first: false,
        count: plo,
        scan: (plan).cast(),
        bound: (hi).cast(),
        ..Default::default()
    };
    let _ = unsafe { sift_f2as_scan_bound(&mut r2, err) };
    *plo_out = plo;
    *phi_out = r2.index;
    plan.cast()
}
pub unsafe fn sift_f2as_pg_scan_sort_drain_begin(s: *mut c_void, err: *mut SiftErrBuf) {
    unsafe { crate::preagg::ord::f2_sort_begin_err(s, ptr::null(), &mut *err) };
    if crate::common::err_failed(err) {
        return;
    }
    let cbs = { cbs_main() };
    let mut r = expr::F2AsDrain {
        scan: (s).cast(),
        emit: (cbs[11]).cast(),
    };
    let _ = unsafe { sift_f2as_drain(&mut r, err) };
}
pub unsafe fn sift_f2as_pg_scan_sort_end_pg(
    sort: *mut c_void,
    put: *mut c_void,
    get: *mut c_void,
    err: *mut SiftErrBuf,
) {
    unsafe { sift_f2as_pg_tuplesort_op(sort, 4, err) };
    let mut r = expr::F2AsSlotDrop { slot: (put).cast() };
    let _ = unsafe { sift_f2as_slot_drop(&mut r, err) };
    r.slot = get.cast();
    let _ = unsafe { sift_f2as_slot_drop(&mut r, err) };
}
pub unsafe fn sift_f2as_pg_scan_survey(scan: *mut HostF2Scan, err: *mut SiftErrBuf) -> u64 {
    let s = unsafe { (*scan.cast::<IndexScanPrefix>()).opaque };
    unsafe { (*s.cast::<ScanState>()).survey = true };
    let mut ctx = [0u64; 32];
    unsafe { sift_f2as_pg_scan_errctx(scan.cast(), ctx.as_mut_ptr().cast(), true) };
    unsafe { sift_f2as_pg_scan_prepare_run(scan.cast(), s, err) };
    if !crate::common::err_failed(err) {
        unsafe { sift_f2as_pg_scan_collect(scan.cast(), s, err) };
    }
    unsafe { sift_f2as_pg_scan_errctx(scan.cast(), ctx.as_mut_ptr().cast(), false) };
    if crate::common::err_failed(err) {
        0
    } else {
        unsafe { (*s.cast::<ScanState>()).survey_granules }
    }
}
mod live_elements;
pub use live_elements::*;
/* ---- Map dim & dyn preds leaves (for agg_qual_dim.rs) ---- */
pub unsafe fn sift_f2as_pg_scan_set_dyn_preds(
    scan: *mut sift_abi::HostIndexScan,
    d: *const c_void,
    nd: c_int,
    _err: *mut SiftErrBuf,
) {
    unsafe { sift_f2_scan_set_dyn_preds(scan, d, nd) };
}
pub unsafe fn sift_f2as_pg_map_em_out(m: *const c_void) -> *const *const CSiftVec {
    let u = unsafe { (*m.cast::<crate::map::abi::CMapPreagg>()).u };
    unsafe { (*u).em.out.cast() }
}
pub unsafe fn sift_f2as_pg_pgexpr_eval(
    pg: *mut c_void,
    in_vecs: *const *const CSiftVec,
    bs: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_agg_pgexpr_eval(pg.cast(), (in_vecs.cast_mut()).cast(), bs.cast(), err)
    };
}

pub use live_elements::SiftR3PgLiveElemMeasAddI64Args;
