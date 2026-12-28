use super::layout::ScanState;
use crate::common::{err_failed, host_alloc_in, sift_host_pg_mcxt_reset};
use crate::consts::{SCANKEY_SIZE, SIFT_GVIS_HEAP};
use crate::leaf::pg::{
    SiftF2asPgPrefetchColsArgs, sift_f2as_pg_am_endscan_free, sift_f2as_pg_am_replay_check,
    sift_f2as_pg_call_gran_sink, sift_f2as_pg_cdi_map_patch, sift_f2as_pg_err_raise,
    sift_f2as_pg_lazy_gran_load, sift_f2as_pg_part_dict_load, sift_f2as_pg_pin_aux,
    sift_f2as_pg_pin_exc, sift_f2as_pg_prefetch_cols, sift_f2as_pg_row_mask_empty,
    sift_f2as_pg_scan_collect, sift_f2as_pg_scan_count, sift_f2as_pg_scan_emit_tid,
    sift_f2as_pg_scan_errctx, sift_f2as_pg_scan_prepare_run, sift_f2as_pg_stat_add,
    sift_f2as_pg_tuplesort_get_tid, sift_f2as_pg_zone_bound_excludes, sift_f2e_pg_part_read_sec,
    sift_r3_pg_mcxt_switch,
};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPartDescHead};
use crate::scan::bridge::CSiftTidIndexEntry;
use crate::scan::fetch_part::{sift_f2_pending_granule, sift_f2_scan_used_cols};
use crate::scan::layout::IndexScanPrefix;
use crate::scan::ord_exec::scan_sort_end_impl;
use crate::scan::rescan::rescan_end_impl;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostF2Scan, HostPendingIndex, HostRel, HostSnap, SiftErrBuf};
use sift_pg_agg_exec::CSiftGranuleDict;
use sift_pg_agg_exec::f2_bridge_stream::{sift_f2_stream_next, sift_f2_stream_rewind};
use sift_pg_agg_exec::f2_prefetch::{sift_pf_survivor_spans, sift_pf_window_wanted};
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_agg_plan::plan::qual::adaptive::sift_afilt_dense;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::consts::SEC_ZONES;
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::{CSiftF2PartPin, CSiftPart};
use sift_pg_f2_storage::storage::build::scan::sparse_gran::F2DeferredLoadCtx;
use sift_pg_f2_storage::storage::build::scan::types::CPartPreds;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::part::base::read::sift_part_section;
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
use sift_pg_f2_storage::storage::root::view::{sift_f2_decode_elem_view, sift_f2_decode_view};
use sift_pg_table::col::api::SiftColSchema;
const SIFT_PF_WINDOW_SPANS: usize = 5;
const F2_SCAN_SIZE: usize = 5544;
const F2_TBM_SINK_SIZE: usize = 49168;
#[inline]
unsafe fn scan_whole_parts(s: *const HostF2Scan) -> bool {
    let state = s.cast::<ScanState>();
    unsafe {
        (*state).npred == 0
            && (*state).bridge.is_null()
            && (*state).router.is_null()
            && !(*state).tid_range
            && (*state).row_mask.is_null()
            && (*state).nzones == 0
            && (*state).bound.is_null()
    }
}
unsafe fn rescan_replay_impl(
    scan: *mut sift_abi::HostIndexScan,
    s: *mut c_void,
    scankey: *const c_void,
    nscankeys: c_int,
    norderbys: c_int,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let index_scan = scan.cast::<IndexScanPrefix>();
        let state = s.cast::<ScanState>();
        let basic = {
            (*state).has_rescan_snap
                && (*state).rescan_keys_byval
                && (*state).collected
                && (*state).prepared
                && (*state).sink.is_null()
                && (*state).tbm.is_null()
                && (*state).sort.is_null()
                && (*state).ord.is_null()
                && (*state).nret == 0
                && !(*index_scan).want_itup
                && (*state).pinned_plan.is_null()
                && (*state).bridge.is_null()
                && (*state).router.is_null()
                && (*state).row_mask.is_null()
                && !(*state).survey
                && !(*state).tid_range
                && (*state).n_ext_preds == 0
                && (*state).nskip_gens == 0
                && (*state).nzones == 0
                && (*state).union_keys.is_null()
                && (*state).nrowcmp == 0
                && norderbys == 0
                && (*index_scan).norderbys == 0
                && nscankeys == (*index_scan).nkeys
        };
        if !basic {
            return false;
        }
        if nscankeys > 0 {
            if scankey.is_null() {
                return false;
            }
            let kd = (*index_scan).keys;
            let bytes = (nscankeys as usize) * SCANKEY_SIZE;
            let a = core::slice::from_raw_parts(kd, bytes);
            let b = core::slice::from_raw_parts(scankey.cast::<u8>(), bytes);
            if a != b {
                return false;
            }
        }
        let snap = (*index_scan).snapshot.cast_const();
        if snap.is_null() || snap != (*state).last_snap {
            return false;
        }
        let ok = {
            sift_f2as_pg_am_replay_check(
                (*index_scan).index_rel.cast(),
                snap.cast(),
                (*state).last_curcid,
                (*state).last_cmdid,
                (*state).last_mver,
                err,
            )
        };
        if err_failed(err) || !ok {
            return false;
        }
        {
            sift_f2_stream_rewind(s.cast());
            let rc = (*state).rescans;
            (*state).rescans = rc + 1;
            (*state).replayed = true;
        }
        true
    }
}
pub(crate) unsafe fn scan_amrescan_impl(
    scan: *mut sift_abi::HostIndexScan,
    scankey: *const c_void,
    nscankeys: c_int,
    _orderbys: *mut c_void,
    norderbys: c_int,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let index_scan = scan.cast::<IndexScanPrefix>();
        let s = (*index_scan).opaque;
        let state = s.cast::<ScanState>();
        if rescan_replay_impl(scan, s, scankey, nscankeys, norderbys, &mut *err) || err_failed(err)
        {
            return;
        }
        if nscankeys > 0 {
            let kd = (*index_scan).keys;
            {
                ptr::copy_nonoverlapping(
                    scankey.cast::<u8>(),
                    kd,
                    (nscankeys as usize) * SCANKEY_SIZE,
                )
            };
        }
        scan_sort_end_impl(s, err);
        return_on_error!(err);
        let cx = (*state).cx;
        sift_host_pg_mcxt_reset(cx, err);
        return_on_error!(err);
        {
            let hdr = (*state).hdr;
            let itupdesc = (*state).itupdesc;
            let want = (*state).want;
            let project = (*state).project;
            let ord_off = (*state).ord_off;
            let rescans = (*state).rescans;
            let rescan = (*state).rescan;
            ptr::write_bytes(s.cast::<u8>(), 0, F2_SCAN_SIZE);
            (*state).hdr = hdr;
            (*state).cx = cx;
            (*state).itupdesc = itupdesc;
            (*state).want = want;
            (*state).project = project;
            (*state).ord_off = ord_off;
            (*state).rescans = rescans + 1;
            (*state).rescan = rescan;
        }
    }
}
pub(crate) unsafe fn scan_sink_run_impl(
    scan: *mut HostF2Scan,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    maybe: bool,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let index_scan = scan.cast::<IndexScanPrefix>();
        let s = (*index_scan).opaque;
        let state = s.cast::<ScanState>();
        let mut ctx = [0u64; 32];
        {
            (*state).sink_maybe = maybe;
            (*state).sink = sink;
            (*state).sink_arg = arg;
            (*state).sink_leaves = leaves;
            (*state).nsink_leaves = nleaves;
            sift_f2as_pg_scan_errctx(scan.cast(), ctx.as_mut_ptr().cast(), true);
            sift_f2as_pg_scan_prepare_run(scan.cast(), s, err);
        }
        if !err_failed(err) && (*state).recheck_all {
            {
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
            sift_f2as_pg_scan_collect(scan.cast(), s, err);
        }
        sift_f2as_pg_scan_errctx(scan.cast(), ctx.as_mut_ptr().cast(), false);
    }
}
unsafe fn scan_collected(
    scan: *mut HostF2Scan,
    tbm: *mut c_void,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let index_scan = scan.cast::<IndexScanPrefix>();
    unsafe {
        let s = (*index_scan).opaque;
        let state = s.cast::<ScanState>();
        let mut ctx = [0u64; 32];
        sift_f2as_pg_scan_errctx(scan.cast(), ctx.as_mut_ptr().cast(), true);
        if (*state).replayed {
            (*state).replayed = false;
            if tbm.is_null() || (*state).ntids == 0 {
                sift_f2as_pg_scan_count(scan.cast(), err);
                sift_f2as_pg_scan_errctx(scan.cast(), ctx.as_mut_ptr().cast(), false);
                return s;
            }
            (*state).collected = false;
        }
        if !((*state).prepared) {
            sift_f2as_pg_scan_prepare_run(scan.cast(), s, err);
        }
        if !err_failed(err) && !((*state).collected) {
            if !tbm.is_null() {
                let cx = (*state).cx;
                let ts = host_alloc_in(cx, F2_TBM_SINK_SIZE, 8, true);
                ts.cast::<*mut c_void>().write(tbm);
                (*state).tbm = ts.cast();
            }
            sift_f2as_pg_scan_count(scan.cast(), err);
            if !err_failed(err) {
                sift_f2as_pg_scan_collect(scan.cast(), s, err);
            }
        }
        sift_f2as_pg_scan_errctx(scan.cast(), ctx.as_mut_ptr().cast(), false);
        s
    }
}
pub(crate) unsafe fn scan_amgetbitmap_impl(
    scan: *mut HostF2Scan,
    tbm: *mut c_void,
    err: &mut SiftErrBuf,
) -> i64 {
    unsafe {
        let s = scan_collected(scan, tbm, err);
        let state = s.cast::<ScanState>();
        if err_failed(err) { 0 } else { (*state).ntids }
    }
}
pub(crate) unsafe fn scan_amgettuple_impl(
    scan: *mut HostF2Scan,
    dir: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let s = scan_collected(scan, ptr::null_mut(), &mut *err);
        let state = s.cast::<ScanState>();
        return_on_error!(err, false);
        let mut t = 0u64;
        let got = if !(*state).stream.is_null() {
            sift_f2_stream_next(s.cast(), dir, &mut t)
        } else {
            let sort_ptr = (*state).sort;
            if !sort_ptr.is_null() && dir != 0 {
                let get = (*state).get;
                sift_f2as_pg_tuplesort_get_tid(sort_ptr, get, dir > 0, &mut t, &mut *err)
            } else {
                false
            }
        };
        if err_failed(err) || !got {
            return false;
        }
        sift_f2as_pg_scan_emit_tid(scan.cast(), s, t, &mut *err);
        !err_failed(err)
    }
}
pub(crate) unsafe fn scan_amendscan_impl(scan: *mut sift_abi::HostIndexScan, err: *mut SiftErrBuf) {
    unsafe {
        let index_scan = scan.cast::<IndexScanPrefix>();
        let s = (*index_scan).opaque;
        let state = s.cast::<ScanState>();
        let dirty = (*state).dirty_rows;
        let grans = (*state).grans.cast::<u8>();
        if dirty > 0 && grans.is_null() {
            sift_f2as_pg_stat_add(5, dirty);
        }
        scan_sort_end_impl(s, err);
        return_on_error!(err);
        rescan_end_impl(s, &mut *err);
        return_on_error!(err);
        let cx = (*state).cx;
        sift_f2as_pg_am_endscan_free(s, cx, &mut *err);
    }
}
pub(crate) struct PaCallGranSinkImplArgs<'a0> {
    pub(crate) s: *mut HostF2Scan,
    pub(crate) rel: *mut HostRel,
    pub(crate) pin: *mut c_void,
    pub(crate) pp: *const c_void,
    pub(crate) schema: *const SiftColSchema,
    pub(crate) g: u32,
    pub(crate) g0: u32,
    pub(crate) zones: *const *const SiftZone,
    pub(crate) dg: *const c_void,
    pub(crate) snap: *mut HostSnap,
    pub(crate) decided: *mut bool,
    pub(crate) offer_zones: *mut *const SiftZone,
    pub(crate) offer_exc: *mut bool,
    pub(crate) pend_hit: bool,
    pub(crate) px: *const HostPendingIndex,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn pa_call_gran_sink_impl(
    PaCallGranSinkImplArgs {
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
        decided,
        offer_zones,
        offer_exc,
        pend_hit,
        px,
        err,
    }: PaCallGranSinkImplArgs<'_>,
) -> bool {
    let part_preds = pp.cast::<CPartPreds>();
    let state = s.cast::<ScanState>();
    unsafe {
        let (npreds, preds, exc, nexc) = (
            (*state).npred,
            (*state).preds,
            (*part_preds).exc,
            (*part_preds).nexc,
        );
        for (k, &zk) in opt_slice(zones, npreds.max(0) as usize).iter().enumerate() {
            *offer_zones.add(k) = if !zk.is_null() {
                zk.add((g - g0) as usize)
            } else {
                ptr::null()
            };
            *offer_exc.add(k) = nexc > 0 && sift_f2_exc_has(exc, nexc, g, (*preds.add(k)).col);
        }
        let pin_ref = &*pin.cast::<CSiftF2PartPin>();
        let cd_map = (*part_preds).cd_map;
        let offer = CSiftF2GranOffer {
            rel,
            part: pin_ref.part,
            desc: { (*state).part.cast::<CSiftPartDescHead>() },
            schema,
            g,
            gd: pin_ref.gdir.add(g as usize),
            dead: dg,
            snap,
            preds,
            psets: (*state).psets,
            npreds,
            decided,
            zones: offer_zones,
            exceptions: offer_exc,
            pend_hit,
            patch: sift_pg_f2_storage::storage::col_delta::srv_scan::sift_cdi_map_granule(
                cd_map.cast(),
                g,
            )
            .cast(),
            patch_attno: ptr::null(),
            px,
            vis: SIFT_GVIS_HEAP as u32,
            phys: ptr::null(),
            rows_pass: false,
        };
        let caller_cx = (*state).caller_cx;
        let old = if !caller_cx.is_null() {
            sift_r3_pg_mcxt_switch(caller_cx)
        } else {
            ptr::null_mut()
        };
        let gran_sink = (*state).gran_sink;
        let gran_arg = (*state).gran_arg;
        let ok = sift_f2as_pg_call_gran_sink(gran_sink, gran_arg, &offer, err);
        if !caller_cx.is_null() {
            sift_r3_pg_mcxt_switch(old);
        }
        ok
    }
}
pub(crate) struct PaBatchLeafZoneImplArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part: *const sift_abi::handles::SiftPart,
    pub(crate) pp: *const c_void,
    pub(crate) g: u32,
    pub(crate) nrows: u32,
    pub(crate) has_cdi: bool,
    pub(crate) leaf: c_int,
    pub(crate) zone_out: *mut SiftZone,
    pub(crate) nrows_out: *mut u32,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn pa_batch_leaf_zone_impl(
    PaBatchLeafZoneImplArgs {
        rel,
        part,
        pp,
        g,
        nrows,
        has_cdi,
        leaf,
        zone_out,
        nrows_out,
        err,
    }: PaBatchLeafZoneImplArgs<'_>,
) -> bool {
    unsafe {
        let part_preds = pp.cast::<CPartPreds>();
        if part.is_null() || has_cdi || leaf < 0 {
            return false;
        }
        let pt = &*part.cast::<CSiftPart>();
        let ncols = u32::from(pt.hdr.ncols);
        if (leaf as u32) >= ncols {
            return false;
        }
        if !pp.is_null() {
            let (exc, nexc, patch, npatch) = {
                (
                    (*part_preds).exc,
                    (*part_preds).nexc,
                    (*part_preds).patch,
                    (*part_preds).npatch,
                )
            };
            if (nexc > 0 && sift_f2_exc_has(exc, nexc, g, leaf))
                || (npatch > 0 && sift_f2_exc_has(patch, npatch, g, leaf))
            {
                return false;
            }
        }
        let zs = sift_part_section(part.cast(), SEC_ZONES);
        let ng = pt.hdr.ngranules;
        let zsz = size_of::<SiftZone>() as u64;
        if zs.is_null() || (*zs).len != u64::from(ncols) * u64::from(ng) * zsz {
            return false;
        }
        let off = ((leaf as u64) * u64::from(ng) + u64::from(g)) * zsz;
        if !sift_f2e_pg_part_read_sec(rel, part.cast(), zs.cast(), off, zsz, zone_out.cast(), err)
            || err_failed(err)
        {
            return false;
        }
        *nrows_out = nrows;
        true
    }
}
pub(crate) unsafe fn pa_deferred_leaf_zone_impl(
    ctx: *mut c_void,
    leaf: c_int,
    zone_out: *mut SiftZone,
    nrows_out: *mut u32,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let load = ctx.cast::<F2DeferredLoadCtx>();
        pa_batch_leaf_zone_impl(PaBatchLeafZoneImplArgs {
            rel: (*load).rel,
            part: (*load).part.cast(),
            pp: (*load).pp.cast(),
            g: (*load).g,
            nrows: (*load).n as u32,
            has_cdi: (*load).has_cdi,
            leaf,
            zone_out,
            nrows_out,
            err,
        })
    }
}
pub(crate) unsafe fn pa_deferred_load_elems_impl(
    ctx: *mut c_void,
    leaf: c_int,
    elems: *const u16,
    nelems: c_int,
    err: &mut SiftErrBuf,
) {
    unsafe {
        if leaf < 0 || nelems <= 0 {
            return;
        }
        let load = ctx.cast::<F2DeferredLoadCtx>();
        let gcx = (*load).gcx;
        let old = sift_r3_pg_mcxt_switch(gcx);
        let lg = (*load).lg;
        let rel = (*load).rel;
        if !*(*lg).loaded.add((leaf + 1) as usize) {
            let ch = leaf + 1;
            sift_f2as_pg_lazy_gran_load(rel, lg, &ch, 1, err);
            if err_failed(err) {
                sift_r3_pg_mcxt_switch(old);
                return;
            }
        }
        let (has_cdi, pp) = ((*load).has_cdi, (*load).pp);
        let (cd_map, views, schema, v) = (
            (*pp).cd_map,
            (*load).views,
            &*(*load).schema.cast::<SiftColSchema>(),
            (*load).v,
        );
        let n = (*load).n;
        let lfu = leaf as usize;
        let col = schema.cols.add(lfu);
        if has_cdi && !cd_map.is_null() {
            if (*views.add(lfu)).isnull.is_null() {
                *views.add(lfu) =
                    sift_f2_decode_view(col.cast(), v, leaf, n, false, ptr::null(), 0);
            }
            let g = (*load).g;
            sift_f2as_pg_cdi_map_patch(cd_map, ptr::from_ref(schema).cast(), g, views, n, gcx, err);
        } else {
            sift_f2_decode_elem_view(col.cast(), v, leaf, elems, nelems, views.add(lfu));
        }
        sift_r3_pg_mcxt_switch(old);
    }
}
pub(crate) struct PaPrefetchWindowImplArgs {
    pub(crate) rel: *mut HostRel,
    pub(crate) s: *mut HostF2Scan,
    pub(crate) pin: *mut c_void,
    pub(crate) pp: *const c_void,
    pub(crate) schema: *const SiftColSchema,
    pub(crate) dir: *const c_void,
    pub(crate) zones: *const *const SiftZone,
    pub(crate) bound_zones: *const SiftZone,
    pub(crate) g0: u32,
    pub(crate) w: *mut c_void,
    pub(crate) tix: *const CSiftTidIndexEntry,
    pub(crate) snap: *mut HostSnap,
    pub(crate) offer_zones: *mut *const SiftZone,
    pub(crate) offer_exc: *mut bool,
    pub(crate) px: *const HostPendingIndex,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn pa_prefetch_window_impl(
    PaPrefetchWindowImplArgs {
        rel,
        s,
        pin,
        pp,
        schema,
        dir,
        zones,
        bound_zones,
        g0,
        w,
        tix,
        snap,
        offer_zones,
        offer_exc,
        px,
        err,
    }: PaPrefetchWindowImplArgs,
) {
    let f2_part_pin = pin.cast::<CSiftF2PartPin>();
    let part_preds = pp.cast::<CPartPreds>();
    let state = s.cast::<ScanState>();
    unsafe {
        let window = w.cast::<sift_pg_f2_storage::storage::build::scan::types::CGranuleWindow>();
        let (w_base, w_end) = ((*window).base, (*window).end);
        let wn = w_end - w_base;
        let (skipped, decided, npreds) = (
            &mut (&mut (*window).skipped)[..wn as usize],
            (*window).decided,
            (*state).npred,
        );
        let np = npreds.max(1) as usize;
        let (survey, row_mask, gran_sink, bridge) = (
            (*state).survey,
            (*state).row_mask,
            (*state).gran_sink,
            (*state).bridge,
        );
        let (cands, grans, exc, nexc) = (
            (*state).cands,
            (*state).grans,
            (*part_preds).exc,
            (*part_preds).nexc,
        );
        let cd_map = (*part_preds).cd_map;
        let gdir = dir.cast::<CGranuleDesc>();
        for (iu, skip) in skipped.iter_mut().enumerate() {
            let i = iu as u32;
            if *skip {
                continue;
            }
            let g = w_base + i;
            if !bound_zones.is_null() {
                let sl = { *(*state).sink_leaves.add((*state).bound_sink_leaf as usize) };
                let he = sift_f2_exc_has(exc, nexc, g, sl);
                let bound = (*state).bound;
                if sift_f2as_pg_zone_bound_excludes(bound.cast(), bound_zones.add(g as usize), he) {
                    sift_f2as_pg_stat_add(0, 1);
                    if !grans.is_null() {
                        (*grans).pruned_zone += 1;
                    }
                    *skip = true;
                    continue;
                }
            }
            if survey {
                continue;
            }
            let mut has_mask = false;
            if !row_mask.is_null() {
                let pgen = (*(*state).part).part_gen;
                let nrows = c_int::from((*gdir.add(g as usize)).nrows);
                let empty =
                    sift_f2as_pg_row_mask_empty(row_mask, pgen, g, nrows, &mut has_mask, &mut *err);
                return_on_error!(err);
                if empty {
                    if !grans.is_null() {
                        (*grans).pruned_tid += 1;
                    }
                    *skip = true;
                    continue;
                }
            }
            if !has_mask && !gran_sink.is_null() && bridge.is_null() && cands.is_null() {
                let dg = sift_f2as_pg_pin_aux(rel, f2_part_pin, 1, g, err);
                return_on_error!(err);
                let tix_g = if !tix.is_null() {
                    tix.add(g as usize)
                } else {
                    ptr::null()
                };
                let ph = sift_f2_pending_granule(cd_map, g, px, tix_g);
                let ans = pa_call_gran_sink_impl(PaCallGranSinkImplArgs {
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
                    decided: decided.add(iu * np),
                    offer_zones,
                    offer_exc,
                    pend_hit: ph,
                    px,
                    err: &mut *err,
                });
                return_on_error!(err);
                if ans {
                    *skip = true;
                }
            }
        }
        let (pinwin, router, af) = (
            (*state).pinwin,
            (*state).router,
            (&raw mut (*state).lazy_filter).cast(),
        );
        let dense = !router.is_null() || sift_afilt_dense(af);
        let mut spans = [[0u32; 2]; SIFT_PF_WINDOW_SPANS];
        if !survey
            && pinwin.is_null()
            && !dir.is_null()
            && sift_pf_window_wanted(w_base - g0, dense)
        {
            let ns = sift_pf_survivor_spans(
                opt_slice(skipped.as_ptr(), wn as usize),
                w_base,
                wn,
                spans.as_mut_ptr(),
            );
            if ns > 0 {
                let sch = &*schema;
                let ncols = sch.ncols.max(1) as usize;
                let mut used = vec![false; ncols];
                let mut all_used = false;
                let mut want_tids = false;
                let mut defer = false;
                if npreds > 0 && !sift_afilt_dense(af) {
                    'outer: for (i, &skip) in skipped.iter().enumerate() {
                        if !skip {
                            for k in 0..npreds as usize {
                                if !*decided.add(i * np + k) {
                                    defer = true;
                                    break 'outer;
                                }
                            }
                        }
                    }
                }
                let nused = if !defer {
                    want_tids = !((*state).tids_unneeded);
                    sift_f2_scan_used_cols(s, schema, used.as_mut_ptr(), &mut all_used)
                } else {
                    let preds = { (*state).preds };
                    let cols = sch.cols;
                    let mut nu = 0i32;
                    for k in 0..npreds as usize {
                        let pr = preds.add(k);
                        let col0 = (*pr).col;
                        let nl = crate::leaf::pg::sift_f2_pred_nleaves(cols, pr);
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
                    let part = (*f2_part_pin).part;
                    let pf = sift_f2as_pg_prefetch_cols(SiftF2asPgPrefetchColsArgs {
                        rel: rel,
                        part: part,
                        dir: gdir,
                        spans: spans.as_ptr(),
                        ns: ns,
                        want: if all_used { ptr::null() } else { used.as_ptr() },
                        want_tids: want_tids,
                        err: err,
                    });
                    if !err_failed(err) && pf > 0 {
                        sift_f2as_pg_stat_add(4, pf);
                        if !grans.is_null() {
                            (*grans).aio_batches += 1;
                            (*grans).aio_blocks += pf;
                        }
                    }
                }
            }
        }
    }
}
pub(crate) unsafe fn pa_part_dicts_answer_impl(
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    has_col_delta: bool,
    pin: *mut c_void,
    px: *const HostPendingIndex,
    err: *mut SiftErrBuf,
) -> bool {
    let state = s.cast::<ScanState>();
    unsafe {
        let (sink_fn, sink_dict, pin_ref) = (
            (*state).part_dict_sink,
            (*state).sink_dict,
            &*pin.cast::<CSiftF2PartPin>(),
        );
        if sink_fn.is_null()
            || sink_dict.is_null()
            || !scan_whole_parts(s)
            || !px.is_null()
            || has_col_delta
            || pin_ref.desc.dv_blk != u32::MAX
            || (*(&raw const pin_ref.desc).cast::<CSiftPartDesc>()).ndead != 0
        {
            return false;
        }
        let nsink = (*state).nsink_leaves.max(0) as usize;
        let leaves = (*state).sink_leaves;
        let mut dicts: Vec<CSiftGranuleDict> = vec![core::mem::zeroed(); nsink.max(1)];
        for j in 0..nsink {
            if *sink_dict.add(j) {
                let lf = *leaves.add(j);
                sift_f2as_pg_part_dict_load(rel, pin_ref.part, lf, &mut dicts[j], &mut *err);
                return_on_error!(err, false);
            }
        }
        crate::leaf::pg::sift_f2as_pg_pa_call_part_dict_sink(
            s,
            ptr::from_ref(&pin_ref.desc).cast(),
            dicts.as_ptr(),
            &mut *err,
        )
    }
}
pub(crate) struct PaZonesCheckImplArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) s: *mut HostF2Scan,
    pub(crate) pin: *mut c_void,
    pub(crate) has_col_delta: bool,
    pub(crate) d: *const CSiftPartDesc,
    pub(crate) px: *const HostPendingIndex,
    pub(crate) ng_out: &'a0 mut u32,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn pa_zones_check_impl(
    PaZonesCheckImplArgs {
        rel,
        s,
        pin,
        has_col_delta,
        d,
        px,
        ng_out,
        err,
    }: PaZonesCheckImplArgs<'_>,
) -> bool {
    unsafe {
        let state = s.cast::<ScanState>();
        let zone_sink = (*state).zone_sink;
        let nsink = (*state).nsink_leaves;
        if zone_sink.is_null()
            || !scan_whole_parts(s)
            || nsink == 0
            || !px.is_null()
            || (*d).dv_blk != u32::MAX
            || has_col_delta
        {
            return false;
        }
        let pin_p = pin.cast::<CSiftF2PartPin>();
        let mut nexc = 0i32;
        let _ = sift_f2as_pg_pin_exc(rel, pin_p, &mut nexc, &mut *err);
        return_on_error!(err, false);
        *ng_out = (*(*pin_p).part).hdr.ngranules;
        nexc == 0
    }
}
