//! Rust implementations of the `F2Scan`, `F2TbmSink`, parallel scan, and morsel
//! helpers formerly in `postgres/exec/scan/delta.c`.

use super::types::{CPartCx, CPartPreds, CScanOp, CScanPgInfo, CSiftCfiltPred, CSiftF2Spans, CSiftLazyGranule};
use crate::f2::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::col_delta::CCdScanInfo;
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::meta::adaptive::SiftAdaptiveFilter;
use crate::f2::storage::root::scan::parallel::PreparedScan;
use crate::storage::store::types::pg_free;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::{HostF2Scan, HostIndexScan, HostMemCtx, HostPendingIndex, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::abi::agg_types::CSiftScanRowMask;
use sift_pg_base::abi::engine::CErrCtx;
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgMcxtGuard, pg_try_call};
use sift_pg_sys::pg as sys;

const F2_TID_BATCH: usize = 4096;

const KEYSET_HULL_OFF: usize = 1688;

#[repr(C)]
struct CSiftF2KeyHull {
    lo: [u8; 40],
    hi: [u8; 40],
    has_lo: bool,
    has_hi: bool,
    _pad: [u8; 6],
}

#[repr(C)]
struct CSiftF2BoundPrefix {
    active: bool,
}

#[repr(C)]
struct CSiftDaymaskPrefix {
    _pad: [u8; 24],
    col: u16,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CF2RowWin {
    lo: u16,
    hi: u16,
    keep: u16,
    fwd: bool,
    _pad: u8,
    end: u16,
}

/// C-ABI mirror of `F2Scan` (`postgres/include/col/f2/scan/int.h`, 5448 bytes).
#[repr(C)]
pub(crate) struct F2ScanMirror {
    _hdr: [u8; 8],
    sink: *mut c_void,
    _sink_arg: *mut c_void,
    part_sink: *mut c_void,
    part_dict_sink: *mut c_void,
    zone_sink: *mut c_void,
    bound: *const CSiftF2BoundPrefix,
    bound_sink_leaf: c_int,
    _pad0: c_int,
    gran_arg: *mut c_void,
    gran_sink: *mut c_void,
    part: *const CSiftPartDesc,
    cands: *const c_void,
    tids_unneeded: bool,
    _pad1: [u8; 7],
    sink_leaves: *const c_int,
    nsink_leaves: c_int,
    sink_maybe: bool,
    sink_deferred: bool,
    _pad2: [u8; 2],
    sink_dict: *const bool,
    cx: *mut HostMemCtx,
    part_cx: *mut HostMemCtx,
    caller_cx: *mut HostMemCtx,
    preds: *mut c_void,
    psets: *mut c_void,
    npreds: c_int,
    _pad3: c_int,
    keys: [u8; 1816],
    union_keys: *const c_void,
    time: [u8; 40],
    possible: bool,
    prepared: bool,
    collected: bool,
    recheck_all: bool,
    _pad4: [u8; 32],
    nret: c_int,
    _pad5: [u8; 128],
    ret_leaf: [c_int; 32],
    _pad6: [u8; 8],
    stream: *mut c_void,
    sort: *mut sys::Tuplesortstate,
    _pad7a: [u8; 16],
    ntids: i64,
    tbm: *mut F2TbmSink,
    cf: *mut CSiftCfiltPred,
    cf_ok: *mut bool,
    order: SiftAdaptiveFilter,
    keyplan: [u8; 1368],
    compiled: bool,
    _pad8: [u8; 7],
    bridge: *const c_void,
    bridge_seen: *mut u64,
    bridge_skipped: *mut u64,
    _bridge_parts_skipped: *mut u64,
    tid_range: bool,
    _pad9: [u8; 7],
    tid_lo: u64,
    tid_hi: u64,
    router: *const c_void,
    bscores: *mut f32,
    _pad10: [u8; 13],
    heap_decide: bool,
    survey: bool,
    _pad11: u8,
    survey_granules: u64,
    cd: *mut c_void,
    skip_gens: *const u64,
    nskip_gens: c_int,
    _pad12: c_int,
    row_mask: *const CSiftScanRowMask,
    pinned_plan: *const c_void,
    morsel: *mut c_void,
    _pad13: [u8; 1312],
    nrowcmp: c_int,
    rowwin: CF2RowWin,
    _pad14: [u8; 26],
    has_rescan_snap: bool,
    _pad15: [u8; 7],
    last_snap: *mut HostSnap,
    last_curcid: u32,
    last_cmdid: u32,
    _last_manifest_ver: u64,
    zones: *const c_void,
    nzones: c_int,
    _pad16: c_int,
    dyn_preds: *const c_void,
    ndyn_preds: c_int,
    _pad17: c_int,
    grans: *mut sift_pg_table::types::CSiftF2GranCounts,
    dirty_rows: u64,
    pinwin: *mut c_void,
    preloaded: *const c_void,
}

#[repr(C)]
struct F2TbmSink {
    tbm: *mut sys::TIDBitmap,
    ne: c_int,
    nm: c_int,
    exact: [sys::ItemPointerData; F2_TID_BATCH],
    maybe: [sys::ItemPointerData; F2_TID_BATCH],
}

const _: () = {
    assert!(size_of::<F2ScanMirror>() == 5448);
    assert!(offset_of!(F2ScanMirror, sink) == 8);
    assert!(offset_of!(F2ScanMirror, part_sink) == 24);
    assert!(offset_of!(F2ScanMirror, bound) == 48);
    assert!(offset_of!(F2ScanMirror, bound_sink_leaf) == 56);
    assert!(offset_of!(F2ScanMirror, gran_arg) == 64);
    assert!(offset_of!(F2ScanMirror, gran_sink) == 72);
    assert!(offset_of!(F2ScanMirror, part) == 80);
    assert!(offset_of!(F2ScanMirror, cands) == 88);
    assert!(offset_of!(F2ScanMirror, tids_unneeded) == 96);
    assert!(offset_of!(F2ScanMirror, sink_leaves) == 104);
    assert!(offset_of!(F2ScanMirror, nsink_leaves) == 112);
    assert!(offset_of!(F2ScanMirror, sink_maybe) == 116);
    assert!(offset_of!(F2ScanMirror, sink_deferred) == 117);
    assert!(offset_of!(F2ScanMirror, sink_dict) == 120);
    assert!(offset_of!(F2ScanMirror, cx) == 128);
    assert!(offset_of!(F2ScanMirror, part_cx) == 136);
    assert!(offset_of!(F2ScanMirror, caller_cx) == 144);
    assert!(offset_of!(F2ScanMirror, preds) == 152);
    assert!(offset_of!(F2ScanMirror, psets) == 160);
    assert!(offset_of!(F2ScanMirror, npreds) == 168);
    assert!(offset_of!(F2ScanMirror, keys) == 176);
    assert!(offset_of!(F2ScanMirror, union_keys) == 1992);
    assert!(offset_of!(F2ScanMirror, time) == 2000);
    assert!(offset_of!(F2ScanMirror, possible) == 2040);
    assert!(offset_of!(F2ScanMirror, prepared) == 2041);
    assert!(offset_of!(F2ScanMirror, collected) == 2042);
    assert!(offset_of!(F2ScanMirror, recheck_all) == 2043);
    assert!(offset_of!(F2ScanMirror, nret) == 2076);
    assert!(offset_of!(F2ScanMirror, ret_leaf) == 2208);
    assert!(offset_of!(F2ScanMirror, stream) == 2344);
    assert!(offset_of!(F2ScanMirror, sort) == 2352);
    assert!(offset_of!(F2ScanMirror, ntids) == 2376);
    assert!(offset_of!(F2ScanMirror, tbm) == 2384);
    assert!(offset_of!(F2ScanMirror, cf) == 2392);
    assert!(offset_of!(F2ScanMirror, cf_ok) == 2400);
    assert!(offset_of!(F2ScanMirror, order) == 2408);
    assert!(offset_of!(F2ScanMirror, keyplan) == 2480);
    assert!(offset_of!(F2ScanMirror, compiled) == 3848);
    assert!(offset_of!(F2ScanMirror, bridge) == 3856);
    assert!(offset_of!(F2ScanMirror, bridge_seen) == 3864);
    assert!(offset_of!(F2ScanMirror, bridge_skipped) == 3872);
    assert!(offset_of!(F2ScanMirror, tid_range) == 3888);
    assert!(offset_of!(F2ScanMirror, tid_lo) == 3896);
    assert!(offset_of!(F2ScanMirror, tid_hi) == 3904);
    assert!(offset_of!(F2ScanMirror, router) == 3912);
    assert!(offset_of!(F2ScanMirror, bscores) == 3920);
    assert!(offset_of!(F2ScanMirror, heap_decide) == 3941);
    assert!(offset_of!(F2ScanMirror, survey) == 3942);
    assert!(offset_of!(F2ScanMirror, survey_granules) == 3944);
    assert!(offset_of!(F2ScanMirror, cd) == 3952);
    assert!(offset_of!(F2ScanMirror, skip_gens) == 3960);
    assert!(offset_of!(F2ScanMirror, nskip_gens) == 3968);
    assert!(offset_of!(F2ScanMirror, row_mask) == 3976);
    assert!(offset_of!(F2ScanMirror, pinned_plan) == 3984);
    assert!(offset_of!(F2ScanMirror, morsel) == 3992);
    assert!(offset_of!(F2ScanMirror, nrowcmp) == 5312);
    assert!(offset_of!(F2ScanMirror, rowwin) == 5316);
    assert!(offset_of!(F2ScanMirror, has_rescan_snap) == 5352);
    assert!(offset_of!(F2ScanMirror, last_snap) == 5360);
    assert!(offset_of!(F2ScanMirror, last_curcid) == 5368);
    assert!(offset_of!(F2ScanMirror, last_cmdid) == 5372);
    assert!(offset_of!(F2ScanMirror, _last_manifest_ver) == 5376);
    assert!(offset_of!(F2ScanMirror, zones) == 5384);
    assert!(offset_of!(F2ScanMirror, nzones) == 5392);
    assert!(offset_of!(F2ScanMirror, dyn_preds) == 5400);
    assert!(offset_of!(F2ScanMirror, ndyn_preds) == 5408);
    assert!(offset_of!(F2ScanMirror, grans) == 5416);
    assert!(offset_of!(F2ScanMirror, dirty_rows) == 5424);
    assert!(offset_of!(F2ScanMirror, pinwin) == 5432);
    assert!(offset_of!(F2ScanMirror, preloaded) == 5440);
    assert!(size_of::<F2TbmSink>() == 49168);
    assert!(offset_of!(F2TbmSink, exact) == 16);
    assert!(offset_of!(F2TbmSink, maybe) == 24592);
    assert!(offset_of!(crate::host::CSiftF2KeySetPrefix, n_in_vals) == 1680);
    assert!(offset_of!(CSiftF2KeyHull, has_lo) == 80);
    assert!(offset_of!(CSiftF2KeyHull, has_hi) == 81);
};

// Cross-crate vtbl slots into `sift-pg-f2-agg` and `sift-pg-agg-exec` (matching `postgres/include/col/f2/scan/int.h`).
unsafe extern "C" {
    static sift_vtbl_f2_agg_host: [*const c_void; 50];
    static sift_vtbl_f2_agg_leaf: [*const c_void; 8];
    static sift_vtbl_agg_exec_host_pg: [*const c_void; 225];
}

#[inline]
unsafe fn f2_scan_prepare(scan: *mut sys::IndexScanDescData, s: *mut F2ScanMirror) {
    unsafe {
        let f: unsafe extern "C" fn(*mut sys::IndexScanDescData, *mut F2ScanMirror) =
            core::mem::transmute(sift_vtbl_f2_agg_host[40]);
        f(scan, s);
    }
}

#[inline]
unsafe fn f2_scan_sort_put(
    s: *mut F2ScanMirror,
    schema: *const CSiftColSchema,
    tid: u64,
    maybe: bool,
    views: *const c_void,
    row: c_int,
) {
    unsafe {
        let f: unsafe extern "C" fn(*mut F2ScanMirror, *const CSiftColSchema, u64, bool, *const c_void, c_int) =
            core::mem::transmute(sift_vtbl_f2_agg_leaf[4]);
        f(s, schema, tid, maybe, views, row);
    }
}

#[inline]
unsafe fn f2_stream_finish(s: *mut F2ScanMirror) {
    unsafe {
        let f: unsafe extern "C" fn(*mut F2ScanMirror) = core::mem::transmute(sift_vtbl_agg_exec_host_pg[107]);
        f(s);
    }
}

#[inline]
fn f2_tid_set(tid: &mut sys::ItemPointerData, addr: u64) {
    let blk = (addr >> 16) as u32;
    tid.ip_blkid.bi_hi = (blk >> 16) as u16;
    tid.ip_blkid.bi_lo = blk as u16;
    tid.ip_posid = (addr & 0xFFFF) as u16;
}

#[inline]
unsafe fn tbm_flush(k: &mut F2TbmSink) {
    unsafe {
        sys::tbm_add_tuples(k.tbm, k.exact.as_mut_ptr(), k.ne, false);
        sys::tbm_add_tuples(k.tbm, k.maybe.as_mut_ptr(), k.nm, true);
    }
    k.ne = 0;
    k.nm = 0;
}

#[inline]
fn cache_stats_ptr(grans: *mut sift_pg_table::types::CSiftF2GranCounts) -> *mut c_void {
    if grans.is_null() { ptr::null_mut() } else { unsafe { ptr::addr_of_mut!((*grans).cache_hits).cast() } }
}

#[inline]
fn whole_parts(s: &F2ScanMirror) -> bool {
    s.npreds == 0
        && s.nzones == 0
        && s.ndyn_preds == 0
        && s.bridge.is_null()
        && s.row_mask.is_null()
        && s.router.is_null()
        && !s.tid_range
        && s.nrowcmp == 0
}

#[inline]
fn frontier_ready(s: &F2ScanMirror) -> bool {
    !s.bound.is_null()
        && !s.survey
        && !s.sink.is_null()
        && !s.sink_leaves.is_null()
        && s.bound_sink_leaf >= 0
        && s.bound_sink_leaf < s.nsink_leaves
}

#[inline]
fn note_dirty_granule(s: &mut F2ScanMirror, nrows: u64) {
    if let Some(g) = unsafe { s.grans.as_mut() } {
        g.dirty_rows += nrows;
    } else {
        s.dirty_rows += nrows;
    }
}

pub(crate) unsafe fn cd_scan_info(s: *mut HostF2Scan) -> CCdScanInfo {
    unsafe {
        let s = &*s.cast::<F2ScanMirror>();
        let has_bound = !s.bound.is_null();
        let bound_leaf = if has_bound { *s.sink_leaves.add(s.bound_sink_leaf as usize) } else { -1 };
        CCdScanInfo {
            cd: s.cd,
            cx: s.cx,
            preds: s.preds.cast(),
            npreds: s.npreds,
            has_bound,
            _pad0: [0; 3],
            bound_leaf,
            has_union_keys: !s.union_keys.is_null(),
            _pad1: [0; 3],
        }
    }
}

pub(crate) unsafe fn cd_scan_set_cd(s: *mut HostF2Scan, cd: *mut c_void) {
    unsafe {
        (*s.cast::<F2ScanMirror>()).cd = cd;
    }
}

pub(crate) unsafe fn scan_pg_set(s: *mut HostF2Scan, field: c_int, val: usize) {
    unsafe {
        let s = &mut *s.cast::<F2ScanMirror>();
        match field {
            0 => s.collected = val != 0,
            1 => s.tids_unneeded = val != 0,
            2 => s.part = val as *const CSiftPartDesc,
            3 => s.cands = val as *const c_void,
            4 => s.caller_cx = val as *mut HostMemCtx,
            5 => s.pinned_plan = val as *const c_void,
            6 => s.part_cx = val as *mut HostMemCtx,
            7 => s.ntids += val as i64,
            8 => s.compiled = val != 0,
            9 => s._last_manifest_ver = val as u64,
            _ => {}
        }
    }
}

pub(crate) unsafe fn scan_pg_info(s: *mut HostF2Scan, out: *mut CScanPgInfo) {
    unsafe {
        let s = &*s.cast::<F2ScanMirror>();
        let keys = &*s.keys.as_ptr().cast::<crate::host::CSiftF2KeySetPrefix>();
        let hull = &*s.keys.as_ptr().add(KEYSET_HULL_OFF).cast::<CSiftF2KeyHull>();
        let has_keys = keys.n_in_vals > 0 || keys.n > 1 || hull.has_lo || hull.has_hi;
        let bound_active = s.bound.as_ref().is_some_and(|b| b.active);
        let flags = (u32::from(!s.sink.is_null()) << 0)
            | (u32::from(!s.part_sink.is_null()) << 1)
            | (u32::from(!s.part_dict_sink.is_null()) << 2)
            | (u32::from(!s.zone_sink.is_null()) << 3)
            | (u32::from(!s.gran_sink.is_null()) << 4)
            | (u32::from(!s.tbm.is_null()) << 5)
            | (u32::from(!s.stream.is_null()) << 6)
            | (u32::from(!s.sort.is_null()) << 7)
            | (u32::from(!s.pinwin.is_null()) << 8)
            | (u32::from(!s.row_mask.is_null()) << 9)
            | (u32::from(!s.cd.is_null()) << 10)
            | (u32::from(s.sink_maybe) << 11)
            | (u32::from(s.sink_deferred) << 12)
            | (u32::from(s.heap_decide) << 13)
            | (u32::from(s.tids_unneeded) << 14)
            | (u32::from(s.recheck_all) << 15)
            | (u32::from(s.survey) << 16)
            | (u32::from(s.possible) << 17)
            | (u32::from(s.compiled) << 18)
            | (u32::from(s.tid_range) << 19)
            | (u32::from(whole_parts(s)) << 20)
            | (u32::from(has_keys) << 21)
            | (u32::from(bound_active) << 22)
            | (u32::from(s.order.granules_seen() > 0) << 23)
            | (u32::from(frontier_ready(s)) << 24);
        let keys_lo = if hull.has_lo { hull.lo.as_ptr() } else { ptr::null() };
        let keys_hi = if hull.has_hi { hull.hi.as_ptr() } else { ptr::null() };
        *out = CScanPgInfo {
            cx: s.cx,
            part_cx: s.part_cx,
            caller_cx: s.caller_cx,
            preds: s.preds.cast(),
            psets: s.psets,
            cf: s.cf,
            cf_ok: s.cf_ok,
            ret_leaf: s.ret_leaf.as_ptr(),
            sink_leaves: s.sink_leaves,
            sink_dict: s.sink_dict,
            skip_gens: s.skip_gens,
            part: s.part,
            pinned_plan: s.pinned_plan.cast(),
            router: s.router,
            bridge: s.bridge,
            cands: s.cands.cast(),
            bound: s.bound.cast(),
            preloaded: s.preloaded.cast(),
            zones: s.zones,
            dyn_preds: s.dyn_preds,
            grans: s.grans.cast(),
            bscores: s.bscores,
            bridge_seen: s.bridge_seen,
            bridge_skipped: s.bridge_skipped,
            keys_lo,
            keys_hi,
            keys_ptr: s.keys.as_ptr().cast(),
            time_ptr: s.time.as_ptr().cast(),
            keyplan_ptr: s.keyplan.as_ptr().cast(),
            order: (&raw const s.order).cast_mut(),
            gran_sink: s.gran_sink,
            gran_arg: s.gran_arg,
            npreds: s.npreds,
            nret: s.nret,
            nsink_leaves: s.nsink_leaves,
            nskip_gens: s.nskip_gens,
            nzones: s.nzones,
            ndyn_preds: s.ndyn_preds,
            bound_sink_leaf: s.bound_sink_leaf,
            tid_lo: s.tid_lo,
            tid_hi: s.tid_hi,
            rowwin_hi: s.rowwin.hi,
            rowwin_fwd: s.rowwin.fwd,
            _pad0: 0,
            flags,
        };
    }
}

pub(crate) unsafe fn scan_pg_misc_cb(op: c_int, a: *mut CScanOp) {
    unsafe {
        let a = &mut *a;
        let s = a.s.cast::<F2ScanMirror>();
        match op {
            0 => crate::buf_page_pg::pin::cache_stats_pop(a.p0.cast()),
            2 => {
                let ptr = cache_stats_ptr((*s).grans);
                a.p0 = if !ptr.is_null() {
                    crate::buf_page_pg::pin::cache_stats_push(ptr.cast()).cast()
                } else {
                    ptr::null_mut()
                };
            }
            4 => {
                let scan = &*a.p0.cast::<sys::IndexScanDescData>();
                let irel = scan.indexRelation.cast::<HostRel>();
                a.rel = irel;
                a.f = crate::storage::root::rel::rel::sift_f2_rel(irel).cast();
                let cr = sift_pg_col::am::index_api::sift_col_rel(irel)
                    .cast::<sift_pg_col::am::index_options::CSiftColRel>();
                a.schema = (*cr).schema.cast();
                let snap = if !scan.xs_snapshot.is_null() { scan.xs_snapshot } else { sys::GetActiveSnapshot() };
                a.snap = snap.cast();
                a.b0 = sys::RecoveryInProgress();
                let s = &mut *s;
                if s.pinned_plan.is_null()
                    && !scan.xs_snapshot.is_null()
                    && (*scan.xs_snapshot).snapshot_type == sys::SnapshotType::SNAPSHOT_MVCC
                {
                    s.last_snap = scan.xs_snapshot.cast();
                    s.last_curcid = (*scan.xs_snapshot).curcid;
                    s.last_cmdid = sys::GetCurrentCommandId(false);
                    s.has_rescan_snap = true;
                }
            }
            6 => {
                let s = &*s;
                a.b0 = !a.px.is_null() || !s.bridge.is_null() || s.tid_range;
            }
            10 => {
                let s = &*s;
                a.p0 = match s.row_mask.as_ref() {
                    Some(rm) => (rm.rows)(rm.arg, (*s.part).part_gen, a.g).cast_mut().cast(),
                    None => ptr::null_mut(),
                };
            }
            13 => {
                let dm = (*a.pp).daymask.cast::<CSiftDaymaskPrefix>();
                a.k = if !dm.is_null() { c_int::from((*dm).col) } else { -1 };
            }
            14 => note_dirty_granule(&mut *s, a.u0),
            15 => (*s).survey_granules += a.u0,
            _ => {}
        }
    }
}

pub(crate) fn scan_put(
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    tid: u64,
    maybe: bool,
    views: *const c_void,
    row: c_int,
) -> Result<(), SiftError> {
    let sp = s.as_ptr().cast::<F2ScanMirror>();
    unsafe {
        pg_try_call(|| {
            if let Some(k) = (*sp).tbm.as_mut() {
                let slot = if maybe {
                    let i = k.nm as usize;
                    k.nm += 1;
                    &mut k.maybe[i]
                } else {
                    let i = k.ne as usize;
                    k.ne += 1;
                    &mut k.exact[i]
                };
                f2_tid_set(slot, tid);
                if k.ne as usize == F2_TID_BATCH || k.nm as usize == F2_TID_BATCH {
                    tbm_flush(k);
                }
            } else {
                f2_scan_sort_put(sp, schema, tid, maybe, views, row);
            }
        })
    }
}

pub(crate) fn scan_bind_filter(
    s: &HostF2Scan,
    preds: *mut crate::storage::abi::granule_gp::CCfiltPred,
    valid: *mut bool,
    order: &SiftAdaptiveFilter,
) -> Result<(), SiftError> {
    let sp = s.as_ptr().cast::<F2ScanMirror>();
    unsafe {
        pg_try_call(|| {
            let s = &mut *sp;
            s.cf = preds.cast();
            s.cf_ok = valid;
            s.psets = (crate::host::bindings().agg.sift_f2_pred_sets_new)(s.cx, s.npreds).cast();
            s.order = *order;
            s.compiled = true;
        })
    }
}

pub(crate) fn scan_load(
    s: &HostF2Scan,
    rel: &HostRel,
    lg: *mut CSiftLazyGranule,
    chunks: *const c_int,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
) -> Result<(), SiftError> {
    let sp = s.as_ptr().cast::<F2ScanMirror>();
    unsafe {
        pg_try_call(|| {
            let sd = (*sp).grans.as_mut().map_or(ptr::null_mut(), |g| &raw mut g.sparse_decodes);
            sift_pg_col::gran::tramps::sift_lazy_granule_load_framed(
                rel.as_ptr(),
                lg.cast(),
                chunks,
                n,
                rows,
                nrows,
                sd,
            );
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_take(
    s: &HostF2Scan,
    rel: &HostRel,
    schema: &CSiftColSchema,
    pin: *mut CSiftF2PartPin,
    pp: *const CPartPreds,
    g: u32,
    decided: *const bool,
    px: *const HostPendingIndex,
    snap: *mut HostSnap,
) -> Result<bool, SiftError> {
    let sp = s.as_ptr().cast::<F2ScanMirror>();
    unsafe {
        pg_try_call(|| {
            let pw = (*sp).pinwin.cast::<crate::storage::root::scan::pin_win::PinWin<'_>>();
            crate::storage::root::scan::pin_win::sift_pin_win_take(
                pw.as_mut(),
                Some(rel),
                sp.cast(),
                ptr::from_ref(schema).cast(),
                pin,
                pp.cast(),
                g,
                decided,
                px.cast(),
                snap,
            )
        })
    }
}

pub(crate) fn scan_finish(s: &HostF2Scan) -> Result<(), SiftError> {
    let sp = s.as_ptr().cast::<F2ScanMirror>();
    unsafe {
        pg_try_call(|| {
            let s = &mut *sp;
            if let Some(k) = s.tbm.as_mut() {
                tbm_flush(k);
            } else if !s.stream.is_null() {
                f2_stream_finish(s);
            } else if !s.sort.is_null() {
                sys::tuplesort_performsort(s.sort);
            }
        })
    }
}

pub(crate) fn f2e_parallel_prepare(scan: &HostIndexScan) -> Result<PreparedScan, SiftError> {
    let sd = scan.as_ptr().cast::<sys::IndexScanDescData>();
    unsafe {
        pg_try_call(|| {
            let scan_r = &mut *sd;
            let s = scan_r.opaque.cast::<F2ScanMirror>();
            let rel = scan_r.indexRelation.cast::<HostRel>();
            let snap = if !scan_r.xs_snapshot.is_null() { scan_r.xs_snapshot } else { sys::GetActiveSnapshot() };
            if !(*s).prepared {
                f2_scan_prepare(sd, s);
            }
            if (*s).possible && !(*s).compiled {
                let cr =
                    sift_pg_col::am::index_api::sift_col_rel(rel).cast::<sift_pg_col::am::index_options::CSiftColRel>();
                super::compile_preds(s.cast(), (*cr).schema.cast());
            }
            let heard =
                crate::storage::root::dml::track::sift_f2_deletes_heard(rel, scan_r.heapRelation.cast(), snap.cast());
            let heard_xmin = if heard { crate::storage::part::vis::sift_vis_snap_xmin(snap.cast()) } else { 0 };
            PreparedScan {
                irel: rel,
                snap: snap.cast(),
                scan_s: s.cast(),
                f: crate::storage::root::rel::rel::sift_f2_rel(rel).cast(),
                router: (*s).router.cast_mut(),
                keys: ptr::addr_of_mut!((*s).keys).cast(),
                time: ptr::addr_of_mut!((*s).time).cast(),
                possible: (*s).possible,
                union_keys: !(*s).union_keys.is_null(),
                survey: (*s).survey,
                recovery: sys::RecoveryInProgress(),
                npreds: (*s).npreds,
                heard_xmin,
            }
        })
    }
}

pub(crate) fn f2e_parallel_spans(
    rel: *mut HostRel,
    scan: *mut c_void,
    metadata: *mut c_void,
    desc: *mut sift_abi::PgTupleDesc,
    part_id: u32,
) -> Result<(c_int, *mut u32), SiftError> {
    unsafe {
        pg_try_call(|| {
            let s = &*scan.cast::<F2ScanMirror>();
            let part = crate::storage::part::base::api::sift_part_open_desc(rel, desc.cast(), part_id);
            let mut sp: CSiftF2Spans = sift_pg_base::zero::FromZeros::new_zeroed();
            let count = crate::storage::part::prune::time_bounds::sift_f2_granule_spans(
                &*rel,
                part,
                metadata.cast(),
                s.keys.as_ptr().cast(),
                s.keyplan.as_ptr().cast(),
                ptr::addr_of_mut!(sp).cast(),
                sift_pg_base::pg::mcxt_current(),
            );
            let mut items = ptr::null_mut();
            if count > 0 {
                let bytes = (count as usize) * size_of::<[u32; 2]>();
                let dst = pg_alloc_cur(bytes, false);
                if let Ok(dst) = dst {
                    ptr::copy_nonoverlapping(sp.items.cast::<u8>(), dst, bytes);
                    items = dst.cast();
                }
            }
            if sp.items != (&raw const sp.local).cast_mut().cast() {
                pg_free(sp.items);
            }
            (count, items)
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn f2e_parallel_units(
    rel: *mut HostRel,
    scan: *mut c_void,
    snapshot: *mut HostSnap,
    staged: *const u64,
    n: c_int,
    collect: unsafe extern "C" fn(*mut c_void, *mut c_void, *const super::types::CF2Unit, *mut c_void),
    arg: *mut c_void,
    magic: u64,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try_call(|| {
            let s = scan.cast::<F2ScanMirror>();
            let mut plan = super::sift_f2_scan_plan_get(rel, s.cast());
            let sh = pg_alloc_cur(size_of::<sys::StringInfoData>(), true)
                .map_or(ptr::null_mut(), |p| p.cast::<sys::StringInfoData>());
            sys::initStringInfo(sh);
            let hdr = [magic, n as u64];
            crate::manifest::mf::rt_tail::sift_plan_ensure_hydrated(rel, ptr::addr_of_mut!(plan).cast(), (*s).cx);
            sift_pg_base::pg::externs::appendBinaryStringInfo(
                sh.cast(),
                hdr.as_ptr().cast(),
                size_of::<[u64; 2]>() as c_int,
            );
            if n > 0 {
                sift_pg_base::pg::externs::appendBinaryStringInfo(
                    sh.cast(),
                    staged.cast(),
                    (n as usize * size_of::<u64>()) as c_int,
                );
            }
            super::exec_walk::walk_units(
                rel,
                s.cast(),
                plan,
                snapshot,
                staged,
                n,
                false,
                collect as *const c_void,
                arg,
            );
            sh.cast()
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn f2e_morsel_init(
    scan: *mut HostIndexScan,
    sink: *mut c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    n: c_int,
    morsel: *mut c_void,
    drop_cb: unsafe extern "C" fn(*mut c_void),
) -> Result<(bool, *mut HostMemCtx, *mut CPartCx), SiftError> {
    let sd = scan.cast::<sys::IndexScanDescData>();
    unsafe {
        pg_try_call(|| {
            let s = (*sd).opaque.cast::<F2ScanMirror>();
            let _cx = PgMcxtGuard::switch((*s).cx);
            crate::manifest::core_f2_dsm_rt::sift_standby_recycled_attach();
            (*s).sink = sink;
            (*s)._sink_arg = arg;
            (*s).sink_leaves = leaves;
            (*s).nsink_leaves = n;
            f2_scan_prepare(sd, s);
            let recheck = (*s).recheck_all;
            let mut part_cx = ptr::null_mut();
            let mut part = ptr::null_mut();
            if !recheck {
                if !(*s).compiled {
                    let cr = sift_pg_col::am::index_api::sift_col_rel((*sd).indexRelation.cast())
                        .cast::<sift_pg_col::am::index_options::CSiftColRel>();
                    super::compile_preds(s.cast(), (*cr).schema.cast());
                }
                sift_pg_base::pg::owned::sift_on_reset(&*(*s).cx, Some(drop_cb), morsel.cast());
                (*s).morsel = morsel;
                part_cx = (crate::host::bindings().crt.sift_mem_allocset_exact_create)(
                    (*s).cx,
                    c"sift f2 morsel part".as_ptr(),
                );
                part = McxtRef::from_raw((*s).cx).zeroed::<CPartCx>().map_or(ptr::null_mut(), |b| b.leak());
            }
            (recheck, part_cx, part)
        })
    }
}

#[inline]
pub(crate) unsafe fn f2e_morsel_get(scan: *mut HostIndexScan) -> *mut c_void {
    unsafe {
        let sd = &*scan.cast::<sys::IndexScanDescData>();
        (*sd.opaque.cast::<F2ScanMirror>()).morsel
    }
}

struct MorselGuard {
    s: *mut F2ScanMirror,
    prev_cx: *mut HostMemCtx,
    prev_cache: *mut c_void,
    errctx: CErrCtx,
}

impl MorselGuard {
    unsafe fn enter(rel: *mut HostRel, s: *mut F2ScanMirror) -> Self {
        unsafe {
            let prev_cx = sift_pg_base::pg::externs::CurrentMemoryContext;
            sift_pg_base::pg::externs::CurrentMemoryContext = (*s).cx;
            let cache_ptr = cache_stats_ptr((*s).grans);
            let prev_cache = if !cache_ptr.is_null() {
                crate::buf_page_pg::pin::cache_stats_push(cache_ptr.cast()).cast()
            } else {
                ptr::null_mut()
            };
            let mut g = Self { s, prev_cx, prev_cache, errctx: core::mem::zeroed() };
            (crate::host::bindings().crt.sift_errctx_push)(&raw mut g.errctx, sys::RelationGetRelid(rel.cast()));
            g
        }
    }
}

impl Drop for MorselGuard {
    fn drop(&mut self) {
        unsafe {
            (crate::host::bindings().crt.sift_errctx_pop)(&raw mut self.errctx);
            if !(*self.s).grans.is_null() {
                crate::buf_page_pg::pin::cache_stats_pop(self.prev_cache.cast());
            }
            sift_pg_base::pg::externs::CurrentMemoryContext = self.prev_cx;
        }
    }
}

unsafe fn with_morsel<T>(
    scan: *mut HostIndexScan,
    f: impl FnOnce(*mut HostRel, *mut F2ScanMirror, *const CSiftColSchema, *mut HostSnap) -> T,
) -> Result<T, SiftError> {
    let sd = scan.cast::<sys::IndexScanDescData>();
    unsafe {
        pg_try_call(|| {
            let scan_r = &*sd;
            let rel = scan_r.indexRelation.cast::<HostRel>();
            let s = scan_r.opaque.cast::<F2ScanMirror>();
            let cr =
                sift_pg_col::am::index_api::sift_col_rel(rel).cast::<sift_pg_col::am::index_options::CSiftColRel>();
            let schema = (*cr).schema.cast::<CSiftColSchema>();
            let snap = if !scan_r.xs_snapshot.is_null() { scan_r.xs_snapshot } else { sys::GetActiveSnapshot() };
            let _g = MorselGuard::enter(rel, s);
            f(rel, s, schema, snap.cast())
        })
    }
}

pub(crate) fn f2e_morsel_pending(
    scan: *mut HostIndexScan,
    part_id: u64,
    head: u32,
    staged: *const c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        with_morsel(scan, |rel, _s, _schema, snap| {
            crate::storage::root::entry::sift_f2_pending_index_head(rel, part_id, head, snap, staged.cast()).cast()
        })
    }
}

pub(crate) fn f2e_morsel_slab(
    scan: *mut HostIndexScan,
    entry: *const c_void,
    pending: *const c_void,
    head: u32,
) -> Result<(), SiftError> {
    unsafe {
        with_morsel(scan, |rel, s, schema, snap| {
            let f = crate::storage::root::rel::rel::sift_f2_rel(rel);
            super::exec_walk::scan_slab(rel, s.cast(), f.cast(), schema, entry.cast(), head, pending.cast(), snap);
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn f2e_morsel_open(
    scan: *mut HostIndexScan,
    desc: *const CSiftPartDesc,
    slot: *mut c_void,
    cx: *mut HostMemCtx,
    entry: *const CSiftPartitionEntry,
    tail: *const CSiftPartTailView,
    part: *mut CPartCx,
    part_id: u32,
    version: u64,
    held: *mut *mut CSiftF2PartPin,
) -> Result<bool, SiftError> {
    unsafe {
        with_morsel(scan, |rel, s, schema, snap| {
            let pin = crate::storage::root::trampolines::sift_f2_scan_pin(rel, desc.cast(), part_id);
            *held = pin.cast();
            let pin_slot = &mut *slot.cast::<crate::storage::root::stor::gbuf::CGbufPinSlot>();
            pin_slot.slot = held.cast();
            crate::storage::root::stor::gbuf::pin_slot_attach(&*pin, pin_slot);
            (**held).ext_holds += 1;
            (*s).part = desc;
            (*s).tids_unneeded = false;
            (*s).cands = ptr::null();
            #[cfg(feature = "testing")]
            {
                super::op_dispatch::sift_f2_scan_stats[0] += 1;
            }
            let _pcx = PgMcxtGuard::switch(cx);
            super::exec_gran::part_open(rel, s.cast(), schema, entry, tail, version, *held, snap, u32::MAX, part)
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn f2e_morsel_span(
    scan: *mut HostIndexScan,
    pin: *mut CSiftF2PartPin,
    part: *const CPartCx,
    pending: *const c_void,
    first: u32,
    count: u32,
    opened: bool,
    tids_unneeded: bool,
) -> Result<(), SiftError> {
    unsafe {
        with_morsel(scan, |rel, s, schema, snap| {
            (*s).tids_unneeded = tids_unneeded;
            if opened {
                super::exec_gran::scan_span(
                    rel,
                    s.cast(),
                    schema,
                    pin,
                    ptr::addr_of!((*part).pp),
                    first,
                    first + count,
                    pending.cast(),
                    snap,
                );
            } else if let Some(g) = (*s).grans.as_mut() {
                g.pruned_dict += u64::from(count);
            }
        })
    }
}
