//! Rust-migrated `scan/am.c`, `scan/fetch.c`, and `scan/part_answer.c` orchestration,
//! eliminating `f2as_cursor_hooks.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::SiftErrBuf;

use crate::agg_exec_f2_ffi::f2_proj::CSiftPartDesc;
use crate::agg_plan_ffi::filter_adapt::sift_afilt_dense;
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred, SiftZone};
use crate::f2d_storage_ffi::abi::{CGranuleDesc, CVariantExcSummary};
use crate::f2d_storage_ffi::abi_structs::{CSiftF2PartPin, CSiftPart};
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2d_storage_ffi::view_api::{sift_f2_decode_elem_view, sift_f2_decode_view};
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPartDescHead};
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::scan_bridge::CSiftTidIndexEntry;
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::flip5_agg_exec::f2_bridge_stream::{sift_f2_stream_next, sift_f2_stream_rewind};
use crate::flip5_agg_exec::f2_prefetch::{sift_pf_survivor_spans, sift_pf_window_wanted};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2as_ffi::err_failed;
use crate::r3_f2as_ffi::pg_leaf::{
    CSiftLazyGranule, rd_off, sift_f2as_pg_am_beginscan, sift_f2as_pg_am_endscan_free,
    sift_f2as_pg_am_replay_check, sift_f2as_pg_call_gran_sink, sift_f2as_pg_cdi_map_granule,
    sift_f2as_pg_cdi_map_patch, sift_f2as_pg_err_raise, sift_f2as_pg_lazy_gran_load,
    sift_f2as_pg_part_dict_load, sift_f2as_pg_pin_aux, sift_f2as_pg_pin_exc,
    sift_f2as_pg_prefetch_cols, sift_f2as_pg_row_mask_empty, sift_f2as_pg_scan_collect,
    sift_f2as_pg_scan_count, sift_f2as_pg_scan_emit_tid, sift_f2as_pg_scan_errctx,
    sift_f2as_pg_scan_prepare_run, sift_f2as_pg_stat_add, sift_f2as_pg_tuplesort_get_tid,
    sift_f2as_pg_zone_bound_excludes, sift_f2e_pg_part_read_sec, sift_r3_pg_mcxt_switch, wr_off,
};
use crate::r3_f2as_ffi::scan_fetch_part::{sift_f2_pending_granule, sift_f2_scan_used_cols};
use crate::r3_f2as_ffi::scan_ord_exec::scan_sort_end_impl;
use crate::r3_f2as_ffi::scan_rescan::rescan_end_impl;
use crate::r3_f2as_ffi::sift_host_pg_mcxt_reset;

const SEC_ZONES: u16 = 2;
const SIFT_GVIS_HEAP: u32 = 0;
const SIFT_PF_WINDOW_SPANS: usize = 5;
const F2_SCAN_SIZE: usize = 5544;
const F2_TBM_SINK_SIZE: usize = 49168;
const SCANKEY_SIZE: usize = 72;

const OFF_SCAN_REL: usize = 8;
const OFF_SCAN_SNAP: usize = 16;
const OFF_SCAN_NKEYS: usize = 24;
const OFF_SCAN_NORDERBYS: usize = 28;
const OFF_SCAN_KEYDATA: usize = 32;
const OFF_SCAN_WANT_ITUP: usize = 48;
const OFF_SCAN_OPAQUE: usize = 56;

const OFF_S_HDR: usize = 0;
const OFF_S_SINK: usize = 8;
const OFF_S_SINK_ARG: usize = 16;
const OFF_S_PART_DICT_SINK: usize = 32;
const OFF_S_ZONE_SINK: usize = 40;
const OFF_S_BOUND: usize = 48;
const OFF_S_BOUND_SINK_LEAF: usize = 56;
const OFF_S_GRAN_ARG: usize = 64;
const OFF_S_GRAN_SINK: usize = 72;
const OFF_S_PART: usize = 80;
const OFF_S_CANDS: usize = 88;
const OFF_S_TIDS_UNNEEDED: usize = 96;
const OFF_S_SINK_LEAVES: usize = 104;
const OFF_S_NSINK_LEAVES: usize = 112;
const OFF_S_SINK_MAYBE: usize = 116;
const OFF_S_SINK_DICT: usize = 120;
const OFF_S_CX: usize = 128;
const OFF_S_CALLER_CX: usize = 144;
const OFF_S_PREDS: usize = 152;
const OFF_S_PSETS: usize = 160;
const OFF_S_NPRED: usize = 168;
const OFF_S_UNION_KEYS: usize = 1992;
const OFF_S_PREPARED: usize = 2041;
const OFF_S_COLLECTED: usize = 2042;
const OFF_S_RECHECK_ALL: usize = 2043;
const OFF_S_ITUPDESC: usize = 2048;
const OFF_S_WANT: usize = 2064;
const OFF_S_PROJECT: usize = 2072;
const OFF_S_NRET: usize = 2076;
const OFF_S_STREAM: usize = 2344;
const OFF_S_SORT: usize = 2352;
const OFF_S_GET: usize = 2368;
const OFF_S_NTIDS: usize = 2376;
const OFF_S_TBM: usize = 2384;
const OFF_S_LF_AF: usize = 2408;
const OFF_S_BRIDGE: usize = 3952;
const OFF_S_TID_RANGE: usize = 3984;
const OFF_S_ROUTER: usize = 4008;
const OFF_S_N_EXT_PREDS: usize = 4032;
const OFF_S_SURVEY: usize = 4038;
const OFF_S_NSKIP_GENS: usize = 4064;
const OFF_S_ROW_MASK: usize = 4072;
const OFF_S_PINNED_PLAN: usize = 4080;
const OFF_S_NROWCMP: usize = 5408;
const OFF_S_ORD: usize = 5424;
const OFF_S_ORD_OFF: usize = 5432;
const OFF_S_RESCANS: usize = 5436;
const OFF_S_RESCAN: usize = 5440;
const OFF_S_HAS_RESCAN_SNAP: usize = 5448;
const OFF_S_RESCAN_KEYS_BYVAL: usize = 5449;
const OFF_S_REPLAYED: usize = 5450;
const OFF_S_LAST_SNAP: usize = 5456;
const OFF_S_LAST_CURCID: usize = 5464;
const OFF_S_LAST_CMDID: usize = 5468;
const OFF_S_LAST_MVER: usize = 5472;
const OFF_S_NZONES: usize = 5488;
const OFF_S_GRANS: usize = 5512;
const OFF_S_DIRTY_ROWS: usize = 5520;
const OFF_S_PINWIN: usize = 5528;

const OFF_GRANS_PRUNED_ZONE: usize = 8;
const OFF_GRANS_PRUNED_TID: usize = 48;
const OFF_GRANS_AIO_BATCHES: usize = 168;
const OFF_GRANS_AIO_BLOCKS: usize = 176;

const OFF_PP_CD_MAP: usize = 24;
const OFF_PP_EXC: usize = 32;
const OFF_PP_NEXC: usize = 40;
const OFF_PP_PATCH: usize = 48;
const OFF_PP_NPATCH: usize = 56;

const OFF_W_SKIPPED: usize = 0;
const OFF_W_DECIDED: usize = 8;
const OFF_W_BASE: usize = 24;
const OFF_W_END: usize = 28;

const OFF_DEF_REL: usize = 0;
const OFF_DEF_PART: usize = 16;
const OFF_DEF_PP: usize = 24;
const OFF_DEF_SCHEMA: usize = 32;
const OFF_DEF_LG: usize = 40;
const OFF_DEF_V: usize = 48;
const OFF_DEF_G: usize = 56;
const OFF_DEF_VIEWS: usize = 64;
const OFF_DEF_N: usize = 88;
const OFF_DEF_HAS_CDI: usize = 92;
const OFF_DEF_GCX: usize = 96;

#[inline]
unsafe fn scan_whole_parts(s: *const c_void) -> bool {
    unsafe {
        rd_off::<c_int>(s, OFF_S_NPRED) == 0
            && rd_off::<*const c_void>(s, OFF_S_BRIDGE).is_null()
            && rd_off::<*const c_void>(s, OFF_S_ROUTER).is_null()
            && !rd_off::<bool>(s, OFF_S_TID_RANGE)
            && rd_off::<*const c_void>(s, OFF_S_ROW_MASK).is_null()
            && rd_off::<c_int>(s, OFF_S_NZONES) == 0
            && rd_off::<*const c_void>(s, OFF_S_BOUND).is_null()
    }
}

unsafe fn rescan_replay_impl(
    scan: *mut c_void,
    s: *mut c_void,
    scankey: *const c_void,
    nscankeys: c_int,
    norderbys: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let basic = unsafe {
        rd_off::<bool>(s, OFF_S_HAS_RESCAN_SNAP)
            && rd_off::<bool>(s, OFF_S_RESCAN_KEYS_BYVAL)
            && rd_off::<bool>(s, OFF_S_COLLECTED)
            && rd_off::<bool>(s, OFF_S_PREPARED)
            && rd_off::<*const c_void>(s, OFF_S_SINK).is_null()
            && rd_off::<*const c_void>(s, OFF_S_TBM).is_null()
            && rd_off::<*const c_void>(s, OFF_S_SORT).is_null()
            && rd_off::<*const c_void>(s, OFF_S_ORD).is_null()
            && rd_off::<c_int>(s, OFF_S_NRET) == 0
            && !rd_off::<bool>(scan, OFF_SCAN_WANT_ITUP)
            && rd_off::<*const c_void>(s, OFF_S_PINNED_PLAN).is_null()
            && rd_off::<*const c_void>(s, OFF_S_BRIDGE).is_null()
            && rd_off::<*const c_void>(s, OFF_S_ROUTER).is_null()
            && rd_off::<*const c_void>(s, OFF_S_ROW_MASK).is_null()
            && !rd_off::<bool>(s, OFF_S_SURVEY)
            && !rd_off::<bool>(s, OFF_S_TID_RANGE)
            && rd_off::<c_int>(s, OFF_S_N_EXT_PREDS) == 0
            && rd_off::<c_int>(s, OFF_S_NSKIP_GENS) == 0
            && rd_off::<c_int>(s, OFF_S_NZONES) == 0
            && rd_off::<*const c_void>(s, OFF_S_UNION_KEYS).is_null()
            && rd_off::<c_int>(s, OFF_S_NROWCMP) == 0
            && norderbys == 0
            && rd_off::<c_int>(scan, OFF_SCAN_NORDERBYS) == 0
            && nscankeys == rd_off::<c_int>(scan, OFF_SCAN_NKEYS)
    };
    if !basic {
        return false;
    }
    if nscankeys > 0 {
        if scankey.is_null() {
            return false;
        }
        let kd = unsafe { rd_off::<*const u8>(scan, OFF_SCAN_KEYDATA) };
        let bytes = (nscankeys as usize) * SCANKEY_SIZE;
        let a = unsafe { core::slice::from_raw_parts(kd, bytes) };
        let b = unsafe { core::slice::from_raw_parts(scankey.cast::<u8>(), bytes) };
        if a != b {
            return false;
        }
    }
    let snap = unsafe { rd_off::<*const c_void>(scan, OFF_SCAN_SNAP) };
    if snap.is_null() || snap != unsafe { rd_off::<*const c_void>(s, OFF_S_LAST_SNAP) } {
        return false;
    }
    let ok = unsafe {
        sift_f2as_pg_am_replay_check(
            rd_off::<*mut c_void>(scan, OFF_SCAN_REL),
            snap,
            rd_off::<u32>(s, OFF_S_LAST_CURCID),
            rd_off::<u32>(s, OFF_S_LAST_CMDID),
            rd_off::<u64>(s, OFF_S_LAST_MVER),
            err,
        )
    };
    if err_failed(err) || !ok {
        return false;
    }
    unsafe {
        sift_f2_stream_rewind(s);
        let rc = rd_off::<u32>(s, OFF_S_RESCANS);
        wr_off(s, OFF_S_RESCANS, rc + 1);
        wr_off(s, OFF_S_REPLAYED, true);
    }
    true
}

/// Rust-migrated `sift_f2_ambeginscan`.
pub(crate) unsafe fn scan_ambeginscan_impl(
    index: *mut c_void,
    nkeys: c_int,
    norderbys: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe { sift_f2as_pg_am_beginscan(index, nkeys, norderbys, err) }
}

/// Rust-migrated `sift_f2_amrescan`.
pub(crate) unsafe fn scan_amrescan_impl(
    scan: *mut c_void,
    scankey: *const c_void,
    nscankeys: c_int,
    _orderbys: *mut c_void,
    norderbys: c_int,
    err: *mut SiftErrBuf,
) {
    let s = unsafe { rd_off::<*mut c_void>(scan, OFF_SCAN_OPAQUE) };
    if unsafe { rescan_replay_impl(scan, s, scankey, nscankeys, norderbys, err) } || err_failed(err)
    {
        return;
    }
    if nscankeys > 0 {
        let kd = unsafe { rd_off::<*mut u8>(scan, OFF_SCAN_KEYDATA) };
        unsafe {
            ptr::copy_nonoverlapping(
                scankey.cast::<u8>(),
                kd,
                (nscankeys as usize) * SCANKEY_SIZE,
            )
        };
    }
    unsafe { scan_sort_end_impl(s, err) };
    if err_failed(err) {
        return;
    }
    let cx = unsafe { rd_off::<*mut HostMemCtx>(s, OFF_S_CX) };
    unsafe { sift_host_pg_mcxt_reset(cx, err) };
    if err_failed(err) {
        return;
    }
    unsafe {
        let hdr = rd_off::<*const c_void>(s, OFF_S_HDR);
        let itupdesc = rd_off::<*const c_void>(s, OFF_S_ITUPDESC);
        let want = rd_off::<*mut c_void>(s, OFF_S_WANT);
        let project = rd_off::<bool>(s, OFF_S_PROJECT);
        let ord_off = rd_off::<bool>(s, OFF_S_ORD_OFF);
        let rescans = rd_off::<u32>(s, OFF_S_RESCANS);
        let rescan = rd_off::<*mut c_void>(s, OFF_S_RESCAN);
        ptr::write_bytes(s.cast::<u8>(), 0, F2_SCAN_SIZE);
        wr_off(s, OFF_S_HDR, hdr);
        wr_off(s, OFF_S_CX, cx);
        wr_off(s, OFF_S_ITUPDESC, itupdesc);
        wr_off(s, OFF_S_WANT, want);
        wr_off(s, OFF_S_PROJECT, project);
        wr_off(s, OFF_S_ORD_OFF, ord_off);
        wr_off(s, OFF_S_RESCANS, rescans + 1);
        wr_off(s, OFF_S_RESCAN, rescan);
    }
}

/// Rust-migrated `sift_f2_scan_sink` / `sift_f2_scan_sink_maybe`.
pub(crate) unsafe fn scan_sink_run_impl(
    scan: *mut c_void,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    maybe: bool,
    err: *mut SiftErrBuf,
) {
    let s = unsafe { rd_off::<*mut c_void>(scan, OFF_SCAN_OPAQUE) };
    let mut ctx = [0u64; 32];
    unsafe {
        wr_off(s, OFF_S_SINK_MAYBE, maybe);
        wr_off(s, OFF_S_SINK, sink);
        wr_off(s, OFF_S_SINK_ARG, arg);
        wr_off(s, OFF_S_SINK_LEAVES, leaves);
        wr_off(s, OFF_S_NSINK_LEAVES, nleaves);
        sift_f2as_pg_scan_errctx(scan, ctx.as_mut_ptr().cast(), true);
        sift_f2as_pg_scan_prepare_run(scan, s, err);
    }
    if !err_failed(err) && unsafe { rd_off::<bool>(s, OFF_S_RECHECK_ALL) } {
        unsafe {
            sift_f2as_pg_err_raise(
                0,
                ptr::null_mut(),
                0,
                c"a qual of the aggregate cannot be decided on the stored values".as_ptr(),
                c"Run the statement with sift.enable_agg = off: the heap decides such a qual."
                    .as_ptr(),
                err,
            );
        }
    }
    if !err_failed(err) {
        unsafe { sift_f2as_pg_scan_collect(scan, s, err) };
    }
    unsafe { sift_f2as_pg_scan_errctx(scan, ctx.as_mut_ptr().cast(), false) };
}

unsafe fn scan_collected(scan: *mut c_void, tbm: *mut c_void, err: *mut SiftErrBuf) -> *mut c_void {
    let s = unsafe { rd_off::<*mut c_void>(scan, OFF_SCAN_OPAQUE) };
    let mut ctx = [0u64; 32];
    unsafe { sift_f2as_pg_scan_errctx(scan, ctx.as_mut_ptr().cast(), true) };
    if unsafe { rd_off::<bool>(s, OFF_S_REPLAYED) } {
        unsafe { wr_off(s, OFF_S_REPLAYED, false) };
        if tbm.is_null() || unsafe { rd_off::<i64>(s, OFF_S_NTIDS) } == 0 {
            unsafe {
                sift_f2as_pg_scan_count(scan, err);
                sift_f2as_pg_scan_errctx(scan, ctx.as_mut_ptr().cast(), false);
            }
            return s;
        }
        unsafe { wr_off(s, OFF_S_COLLECTED, false) };
    }
    if !unsafe { rd_off::<bool>(s, OFF_S_PREPARED) } {
        unsafe { sift_f2as_pg_scan_prepare_run(scan, s, err) };
    }
    if !err_failed(err) && !unsafe { rd_off::<bool>(s, OFF_S_COLLECTED) } {
        if !tbm.is_null() {
            let cx = unsafe { rd_off::<*mut HostMemCtx>(s, OFF_S_CX) };
            let ts = unsafe { host_alloc_in(cx, F2_TBM_SINK_SIZE, 8, true) };
            unsafe {
                wr_off(ts, 0, tbm);
                wr_off(s, OFF_S_TBM, ts);
            }
        }
        unsafe {
            sift_f2as_pg_scan_count(scan, err);
            if !err_failed(err) {
                sift_f2as_pg_scan_collect(scan, s, err);
            }
        }
    }
    unsafe { sift_f2as_pg_scan_errctx(scan, ctx.as_mut_ptr().cast(), false) };
    s
}

/// Rust-migrated `sift_f2_amgetbitmap`.
pub(crate) unsafe fn scan_amgetbitmap_impl(
    scan: *mut c_void,
    tbm: *mut c_void,
    err: *mut SiftErrBuf,
) -> i64 {
    let s = unsafe { scan_collected(scan, tbm, err) };
    if err_failed(err) {
        0
    } else {
        unsafe { rd_off::<i64>(s, OFF_S_NTIDS) }
    }
}

/// Rust-migrated `sift_f2_amgettuple`.
pub(crate) unsafe fn scan_amgettuple_impl(
    scan: *mut c_void,
    dir: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let s = unsafe { scan_collected(scan, ptr::null_mut(), err) };
    if err_failed(err) {
        return false;
    }
    let mut t = 0u64;
    let got = if !unsafe { rd_off::<*const c_void>(s, OFF_S_STREAM) }.is_null() {
        unsafe { sift_f2_stream_next(s, dir, &mut t) }
    } else {
        let sort_ptr = unsafe { rd_off::<*mut c_void>(s, OFF_S_SORT) };
        if !sort_ptr.is_null() && dir != 0 {
            let get = unsafe { rd_off::<*mut c_void>(s, OFF_S_GET) };
            unsafe { sift_f2as_pg_tuplesort_get_tid(sort_ptr, get, dir > 0, &mut t, err) }
        } else {
            false
        }
    };
    if err_failed(err) || !got {
        return false;
    }
    unsafe { sift_f2as_pg_scan_emit_tid(scan, s, t, err) };
    !err_failed(err)
}

/// Rust-migrated `sift_f2_amendscan`.
pub(crate) unsafe fn scan_amendscan_impl(scan: *mut c_void, err: *mut SiftErrBuf) {
    let s = unsafe { rd_off::<*mut c_void>(scan, OFF_SCAN_OPAQUE) };
    let dirty = unsafe { rd_off::<u64>(s, OFF_S_DIRTY_ROWS) };
    let grans = unsafe { rd_off::<*const c_void>(s, OFF_S_GRANS) };
    if dirty > 0 && grans.is_null() {
        unsafe { sift_f2as_pg_stat_add(2, dirty) };
    }
    unsafe { scan_sort_end_impl(s, err) };
    if err_failed(err) {
        return;
    }
    unsafe { rescan_end_impl(s, err) };
    if err_failed(err) {
        return;
    }
    let cx = unsafe { rd_off::<*mut HostMemCtx>(s, OFF_S_CX) };
    unsafe { sift_f2as_pg_am_endscan_free(s, cx, err) };
}

/// Rust-migrated `sift_f2_call_gran_sink`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pa_call_gran_sink_impl(
    s: *mut c_void,
    rel: *mut c_void,
    pin: *mut c_void,
    pp: *const c_void,
    schema: *const SiftColSchema,
    g: u32,
    g0: u32,
    zones: *const *const SiftZone,
    dg: *const c_void,
    snap: *mut c_void,
    decided: *mut bool,
    offer_zones: *mut *const SiftZone,
    offer_exc: *mut bool,
    pend_hit: bool,
    px: *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let npreds = unsafe { rd_off::<c_int>(s, OFF_S_NPRED) };
    let preds = unsafe { rd_off::<*const SiftColPred>(s, OFF_S_PREDS) };
    let exc = unsafe { rd_off::<*const CVariantExcSummary>(pp, OFF_PP_EXC) };
    let nexc = unsafe { rd_off::<c_int>(pp, OFF_PP_NEXC) };
    for k in 0..npreds.max(0) as usize {
        let zk = unsafe { *zones.add(k) };
        unsafe {
            *offer_zones.add(k) = if !zk.is_null() {
                zk.add((g - g0) as usize)
            } else {
                ptr::null()
            };
            *offer_exc.add(k) = nexc > 0 && sift_f2_exc_has(exc, nexc, g, (*preds.add(k)).col);
        }
    }
    let pin_ref = unsafe { &*pin.cast::<CSiftF2PartPin>() };
    let cd_map = unsafe { rd_off::<*const c_void>(pp, OFF_PP_CD_MAP) };
    let offer = CSiftF2GranOffer {
        rel,
        part: pin_ref.part.cast(),
        desc: unsafe { rd_off::<*const CSiftPartDescHead>(s, OFF_S_PART) },
        schema,
        g,
        gd: unsafe { pin_ref.gdir.add(g as usize) },
        dead: dg,
        snap,
        preds,
        psets: unsafe { rd_off(s, OFF_S_PSETS) },
        npreds,
        decided,
        zones: offer_zones,
        exceptions: offer_exc,
        pend_hit,
        patch: unsafe { sift_f2as_pg_cdi_map_granule(cd_map, g) },
        patch_attno: ptr::null(),
        px,
        vis: SIFT_GVIS_HEAP,
        phys: ptr::null(),
        rows_pass: false,
    };
    let caller_cx = unsafe { rd_off::<*mut HostMemCtx>(s, OFF_S_CALLER_CX) };
    let old = if !caller_cx.is_null() {
        unsafe { sift_r3_pg_mcxt_switch(caller_cx) }
    } else {
        ptr::null_mut()
    };
    let gran_sink = unsafe {
        rd_off::<Option<unsafe extern "C" fn(*mut c_void, *const c_void) -> bool>>(
            s,
            OFF_S_GRAN_SINK,
        )
    };
    let gran_arg = unsafe { rd_off::<*mut c_void>(s, OFF_S_GRAN_ARG) };
    let ok = unsafe { sift_f2as_pg_call_gran_sink(gran_sink, gran_arg, &offer, err) };
    if !caller_cx.is_null() {
        unsafe { sift_r3_pg_mcxt_switch(old) };
    }
    ok
}

/// Rust-migrated `pa_batch_leaf_zone` (uses `f2_agg_pg_prim.c:sift_f2e_pg_part_read_sec`).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pa_batch_leaf_zone_impl(
    rel: *mut c_void,
    part: *const c_void,
    pp: *const c_void,
    g: u32,
    nrows: u32,
    has_cdi: bool,
    leaf: c_int,
    zone_out: *mut SiftZone,
    nrows_out: *mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    if part.is_null() || has_cdi || leaf < 0 {
        return false;
    }
    let pt = unsafe { &*part.cast::<CSiftPart>() };
    let ncols = u32::from(pt.hdr.ncols);
    if (leaf as u32) >= ncols {
        return false;
    }
    if !pp.is_null() {
        let exc = unsafe { rd_off::<*const CVariantExcSummary>(pp, OFF_PP_EXC) };
        let nexc = unsafe { rd_off::<c_int>(pp, OFF_PP_NEXC) };
        let patch = unsafe { rd_off::<*const CVariantExcSummary>(pp, OFF_PP_PATCH) };
        let npatch = unsafe { rd_off::<c_int>(pp, OFF_PP_NPATCH) };
        if (nexc > 0 && unsafe { sift_f2_exc_has(exc, nexc, g, leaf) })
            || (npatch > 0 && unsafe { sift_f2_exc_has(patch, npatch, g, leaf) })
        {
            return false;
        }
    }
    let zs = unsafe { sift_part_section(part, SEC_ZONES) };
    let ng = pt.hdr.ngranules;
    let zsz = size_of::<SiftZone>() as u64;
    if zs.is_null() || unsafe { (*zs).len } != u64::from(ncols) * u64::from(ng) * zsz {
        return false;
    }
    let off = ((leaf as u64) * u64::from(ng) + u64::from(g)) * zsz;
    if !unsafe { sift_f2e_pg_part_read_sec(rel, part, zs.cast(), off, zsz, zone_out.cast(), err) }
        || err_failed(err)
    {
        return false;
    }
    unsafe { *nrows_out = nrows };
    true
}

/// Rust-migrated `pa_deferred_leaf_zone`.
pub(crate) unsafe fn pa_deferred_leaf_zone_impl(
    ctx: *mut c_void,
    leaf: c_int,
    zone_out: *mut SiftZone,
    nrows_out: *mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        pa_batch_leaf_zone_impl(
            rd_off(ctx, OFF_DEF_REL),
            rd_off(ctx, OFF_DEF_PART),
            rd_off(ctx, OFF_DEF_PP),
            rd_off(ctx, OFF_DEF_G),
            rd_off::<c_int>(ctx, OFF_DEF_N) as u32,
            rd_off(ctx, OFF_DEF_HAS_CDI),
            leaf,
            zone_out,
            nrows_out,
            err,
        )
    }
}

/// Rust-migrated `pa_deferred_load_elems`.
pub(crate) unsafe fn pa_deferred_load_elems_impl(
    ctx: *mut c_void,
    leaf: c_int,
    elems: *const u16,
    nelems: c_int,
    err: *mut SiftErrBuf,
) {
    if leaf < 0 || nelems <= 0 {
        return;
    }
    let gcx = unsafe { rd_off::<*mut HostMemCtx>(ctx, OFF_DEF_GCX) };
    let old = unsafe { sift_r3_pg_mcxt_switch(gcx) };
    let lg = unsafe { rd_off::<*mut CSiftLazyGranule>(ctx, OFF_DEF_LG) };
    let rel = unsafe { rd_off::<*mut c_void>(ctx, OFF_DEF_REL) };
    if unsafe { !*(*lg).loaded.add((leaf + 1) as usize) } {
        let ch = leaf + 1;
        unsafe { sift_f2as_pg_lazy_gran_load(rel, lg, &ch, 1, err) };
        if err_failed(err) {
            unsafe { sift_r3_pg_mcxt_switch(old) };
            return;
        }
    }
    let has_cdi = unsafe { rd_off::<bool>(ctx, OFF_DEF_HAS_CDI) };
    let pp = unsafe { rd_off::<*const c_void>(ctx, OFF_DEF_PP) };
    let cd_map = unsafe { rd_off::<*const c_void>(pp, OFF_PP_CD_MAP) };
    let views = unsafe { rd_off::<*mut CColView>(ctx, OFF_DEF_VIEWS) };
    let schema = unsafe { &*rd_off::<*const SiftColSchema>(ctx, OFF_DEF_SCHEMA) };
    let v = unsafe { rd_off::<*const c_void>(ctx, OFF_DEF_V) };
    let n = unsafe { rd_off::<c_int>(ctx, OFF_DEF_N) };
    let lfu = leaf as usize;
    let col = unsafe { schema.cols.add(lfu) };
    if has_cdi && !cd_map.is_null() {
        if unsafe { (*views.add(lfu)).isnull.is_null() } {
            unsafe {
                *views.add(lfu) = sift_f2_decode_view(col.cast(), v, leaf, n, false, ptr::null(), 0)
            };
        }
        let g = unsafe { rd_off::<u32>(ctx, OFF_DEF_G) };
        unsafe {
            sift_f2as_pg_cdi_map_patch(cd_map, ptr::from_ref(schema).cast(), g, views, n, gcx, err)
        };
    } else {
        unsafe { sift_f2_decode_elem_view(col.cast(), v, leaf, elems, nelems, views.add(lfu)) };
    }
    unsafe { sift_r3_pg_mcxt_switch(old) };
}

/// Rust-migrated `pa_prefetch_window`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pa_prefetch_window_impl(
    rel: *mut c_void,
    s: *mut c_void,
    pin: *mut c_void,
    pp: *const c_void,
    schema: *const SiftColSchema,
    dir: *const c_void,
    zones: *const *const SiftZone,
    bound_zones: *const SiftZone,
    g0: u32,
    w: *mut c_void,
    tix: *const CSiftTidIndexEntry,
    snap: *mut c_void,
    offer_zones: *mut *const SiftZone,
    offer_exc: *mut bool,
    px: *const c_void,
    err: *mut SiftErrBuf,
) {
    let w_base = unsafe { rd_off::<u32>(w, OFF_W_BASE) };
    let w_end = unsafe { rd_off::<u32>(w, OFF_W_END) };
    let wn = w_end - w_base;
    let skipped = unsafe { w.cast::<u8>().add(OFF_W_SKIPPED).cast::<bool>() };
    let decided = unsafe { rd_off::<*mut bool>(w, OFF_W_DECIDED) };
    let npreds = unsafe { rd_off::<c_int>(s, OFF_S_NPRED) };
    let np = npreds.max(1) as usize;
    let survey = unsafe { rd_off::<bool>(s, OFF_S_SURVEY) };
    let row_mask = unsafe { rd_off::<*const c_void>(s, OFF_S_ROW_MASK) };
    let gran_sink = unsafe { rd_off::<*const c_void>(s, OFF_S_GRAN_SINK) };
    let bridge = unsafe { rd_off::<*const c_void>(s, OFF_S_BRIDGE) };
    let cands = unsafe { rd_off::<*const c_void>(s, OFF_S_CANDS) };
    let grans = unsafe { rd_off::<*mut u8>(s, OFF_S_GRANS) };
    let exc = unsafe { rd_off::<*const CVariantExcSummary>(pp, OFF_PP_EXC) };
    let nexc = unsafe { rd_off::<c_int>(pp, OFF_PP_NEXC) };
    let cd_map = unsafe { rd_off::<*const c_void>(pp, OFF_PP_CD_MAP) };
    let gdir = dir.cast::<CGranuleDesc>();
    for i in 0..wn {
        let iu = i as usize;
        if unsafe { *skipped.add(iu) } {
            continue;
        }
        let g = w_base + i;
        if !bound_zones.is_null() {
            let sl = unsafe {
                *rd_off::<*const c_int>(s, OFF_S_SINK_LEAVES)
                    .add(rd_off::<c_int>(s, OFF_S_BOUND_SINK_LEAF) as usize)
            };
            let he = unsafe { sift_f2_exc_has(exc, nexc, g, sl) };
            let bound = unsafe { rd_off::<*const c_void>(s, OFF_S_BOUND) };
            if unsafe { sift_f2as_pg_zone_bound_excludes(bound, bound_zones.add(g as usize), he) } {
                unsafe {
                    sift_f2as_pg_stat_add(0, 1);
                    if !grans.is_null() {
                        *grans.add(OFF_GRANS_PRUNED_ZONE).cast::<u64>() += 1;
                    }
                    *skipped.add(iu) = true;
                }
                continue;
            }
        }
        if survey {
            continue;
        }
        let mut has_mask = false;
        if !row_mask.is_null() {
            let pgen = unsafe { (*rd_off::<*const CSiftPartDesc>(s, OFF_S_PART)).part_gen };
            let nrows = c_int::from(unsafe { (*gdir.add(g as usize)).nrows });
            let empty = unsafe {
                sift_f2as_pg_row_mask_empty(row_mask, pgen, g, nrows, &mut has_mask, err)
            };
            if err_failed(err) {
                return;
            }
            if empty {
                unsafe {
                    if !grans.is_null() {
                        *grans.add(OFF_GRANS_PRUNED_TID).cast::<u64>() += 1;
                    }
                    *skipped.add(iu) = true;
                }
                continue;
            }
        }
        if !has_mask && !gran_sink.is_null() && bridge.is_null() && cands.is_null() {
            let dg = unsafe { sift_f2as_pg_pin_aux(rel, pin.cast::<CSiftF2PartPin>(), 1, g, err) };
            if err_failed(err) {
                return;
            }
            let tix_g = if !tix.is_null() {
                unsafe { tix.add(g as usize) }
            } else {
                ptr::null()
            };
            let ph = unsafe { sift_f2_pending_granule(cd_map, g, px, tix_g) };
            let ans = unsafe {
                pa_call_gran_sink_impl(
                    s,
                    rel,
                    pin,
                    pp,
                    schema,
                    g,
                    g0,
                    zones,
                    dg,
                    snap,
                    decided.add(iu * np),
                    offer_zones,
                    offer_exc,
                    ph,
                    px,
                    err,
                )
            };
            if err_failed(err) {
                return;
            }
            if ans {
                unsafe { *skipped.add(iu) = true };
            }
        }
    }
    let pinwin = unsafe { rd_off::<*const c_void>(s, OFF_S_PINWIN) };
    let router = unsafe { rd_off::<*const c_void>(s, OFF_S_ROUTER) };
    let af = unsafe { s.cast::<u8>().add(OFF_S_LF_AF).cast() };
    let dense = !router.is_null() || unsafe { sift_afilt_dense(af) };
    let mut spans = [[0u32; 2]; SIFT_PF_WINDOW_SPANS];
    if !survey && pinwin.is_null() && !dir.is_null() && sift_pf_window_wanted(w_base - g0, dense) {
        let ns = unsafe { sift_pf_survivor_spans(skipped, w_base, wn, spans.as_mut_ptr()) };
        if ns > 0 {
            let sch = unsafe { &*schema };
            let ncols = sch.ncols.max(1) as usize;
            let mut used = vec![false; ncols];
            let mut all_used = false;
            let mut want_tids = false;
            let mut defer = false;
            if npreds > 0 && !unsafe { sift_afilt_dense(af) } {
                'outer: for i in 0..wn as usize {
                    if unsafe { !*skipped.add(i) } {
                        for k in 0..npreds as usize {
                            if unsafe { !*decided.add(i * np + k) } {
                                defer = true;
                                break 'outer;
                            }
                        }
                    }
                }
            }
            let nused = if !defer {
                want_tids = !unsafe { rd_off::<bool>(s, OFF_S_TIDS_UNNEEDED) };
                unsafe { sift_f2_scan_used_cols(s, schema, used.as_mut_ptr(), &mut all_used) }
            } else {
                let preds = unsafe { rd_off::<*const SiftColPred>(s, OFF_S_PREDS) };
                let cols = sch.cols.cast::<SiftColDef>();
                let mut nu = 0i32;
                for k in 0..npreds as usize {
                    let pr = unsafe { preds.add(k) };
                    let col0 = unsafe { (*pr).col };
                    let nl = unsafe { crate::r3_f2as_ffi::pg_leaf::sift_f2_pred_nleaves(cols, pr) };
                    for c in col0..(col0 + nl) {
                        if !used[c as usize] {
                            used[c as usize] = true;
                            nu += 1;
                        }
                    }
                }
                all_used = nu == sch.ncols;
                nu
            };
            if nused > 0 || want_tids {
                let part = unsafe { (*pin.cast::<CSiftF2PartPin>()).part };
                let pf = unsafe {
                    sift_f2as_pg_prefetch_cols(
                        rel,
                        part,
                        gdir,
                        spans.as_ptr(),
                        ns,
                        if all_used { ptr::null() } else { used.as_ptr() },
                        want_tids,
                        err,
                    )
                };
                if !err_failed(err) && pf > 0 {
                    unsafe {
                        sift_f2as_pg_stat_add(3, pf);
                        if !grans.is_null() {
                            *grans.add(OFF_GRANS_AIO_BATCHES).cast::<u64>() += 1;
                            *grans.add(OFF_GRANS_AIO_BLOCKS).cast::<u64>() += pf;
                        }
                    }
                }
            }
        }
    }
}

/// Rust-migrated `pa_part_dicts_answer`.
pub(crate) unsafe fn pa_part_dicts_answer_impl(
    rel: *mut c_void,
    s: *mut c_void,
    has_col_delta: bool,
    pin: *mut c_void,
    px: *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let sink_fn = unsafe { rd_off::<*const c_void>(s, OFF_S_PART_DICT_SINK) };
    let sink_dict = unsafe { rd_off::<*const bool>(s, OFF_S_SINK_DICT) };
    let pin_ref = unsafe { &*pin.cast::<CSiftF2PartPin>() };
    if sink_fn.is_null()
        || sink_dict.is_null()
        || !unsafe { scan_whole_parts(s) }
        || !px.is_null()
        || has_col_delta
        || pin_ref.desc.dv_blk != u32::MAX
        || unsafe { rd_off::<u64>(ptr::from_ref(&pin_ref.desc).cast(), 64) } != 0
    {
        return false;
    }
    let nsink = unsafe { rd_off::<c_int>(s, OFF_S_NSINK_LEAVES) }.max(0) as usize;
    let leaves = unsafe { rd_off::<*const c_int>(s, OFF_S_SINK_LEAVES) };
    let mut dicts: Vec<CSiftGranuleDict> = vec![unsafe { core::mem::zeroed() }; nsink.max(1)];
    for j in 0..nsink {
        if unsafe { *sink_dict.add(j) } {
            let lf = unsafe { *leaves.add(j) };
            unsafe {
                sift_f2as_pg_part_dict_load(rel, pin_ref.part, lf, &mut dicts[j], err);
            }
            if err_failed(err) {
                return false;
            }
        }
    }
    unsafe {
        crate::r3_f2as_ffi::pg_leaf::sift_f2as_pg_pa_call_part_dict_sink(
            s,
            ptr::from_ref(&pin_ref.desc).cast(),
            dicts.as_ptr(),
            err,
        )
    }
}

/// Rust-migrated `pa_zones_check`.
pub(crate) unsafe fn pa_zones_check_impl(
    rel: *mut c_void,
    s: *mut c_void,
    pin: *mut c_void,
    has_col_delta: bool,
    d: *const CSiftPartDesc,
    px: *const c_void,
    ng_out: *mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    let zone_sink = unsafe { rd_off::<*const c_void>(s, OFF_S_ZONE_SINK) };
    let nsink = unsafe { rd_off::<c_int>(s, OFF_S_NSINK_LEAVES) };
    if zone_sink.is_null()
        || !unsafe { scan_whole_parts(s) }
        || nsink == 0
        || !px.is_null()
        || unsafe { (*d).dv_blk } != u32::MAX
        || has_col_delta
    {
        return false;
    }
    let pin_p = pin.cast::<CSiftF2PartPin>();
    let mut nexc = 0i32;
    let _ = unsafe { sift_f2as_pg_pin_exc(rel, pin_p, &mut nexc, err) };
    if err_failed(err) {
        return false;
    }
    unsafe { *ng_out = (*(*pin_p).part).hdr.ngranules };
    nexc == 0
}
