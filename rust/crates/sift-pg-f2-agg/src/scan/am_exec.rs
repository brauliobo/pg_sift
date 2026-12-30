use super::layout::ScanState;
use crate::common::{call_eb, host_alloc_in, result_to_status, sift_host_pg_mcxt_reset};
use crate::consts::{SCANKEY_SIZE, SIFT_GVIS_HEAP};
use crate::leaf::pg::{
    sift_f2as_pg_am_endscan_free, sift_f2as_pg_am_replay_check, sift_f2as_pg_call_gran_sink,
    sift_f2as_pg_cdi_map_patch, sift_f2as_pg_err_raise, sift_f2as_pg_lazy_gran_load,
    sift_f2as_pg_part_dict_load, sift_f2as_pg_pin_aux, sift_f2as_pg_pin_exc,
    sift_f2as_pg_prefetch_cols, sift_f2as_pg_row_mask_empty, sift_f2as_pg_scan_collect,
    sift_f2as_pg_scan_count, sift_f2as_pg_scan_emit_tid, sift_f2as_pg_scan_errctx,
    sift_f2as_pg_scan_prepare_run, sift_f2as_pg_stat_add, sift_f2as_pg_tuplesort_get_tid,
    sift_f2as_pg_zone_bound_excludes, sift_f2e_pg_part_read_sec,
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
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftGranuleDict;
use sift_pg_agg_exec::f2_bridge_stream::{sift_f2_stream_next, sift_f2_stream_rewind};
use sift_pg_agg_exec::f2_prefetch::{sift_pf_survivor_spans, sift_pf_window_wanted};
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_agg_plan::plan::qual::adaptive::sift_afilt_dense;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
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
unsafe fn scan_whole_parts(state: &ScanState) -> bool {
    state.npred == 0
        && state.bridge.is_null()
        && state.router.is_null()
        && !state.tid_range
        && state.row_mask.is_null()
        && state.nzones == 0
        && state.bound.is_null()
}
unsafe fn rescan_replay_impl(
    scan: *mut sift_abi::HostIndexScan,
    s: *mut c_void,
    scankey: *const c_void,
    nscankeys: c_int,
    norderbys: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let index_scan = &*scan.cast::<IndexScanPrefix>();
        let state = &mut *s.cast::<ScanState>();
        let basic = state.has_rescan_snap
            && state.rescan_keys_byval
            && state.collected
            && state.prepared
            && state.sink.is_null()
            && state.tbm.is_null()
            && state.sort.is_null()
            && state.ord.is_null()
            && state.nret == 0
            && !index_scan.want_itup
            && state.pinned_plan.is_null()
            && state.bridge.is_null()
            && state.router.is_null()
            && state.row_mask.is_null()
            && !state.survey
            && !state.tid_range
            && state.n_ext_preds == 0
            && state.nskip_gens == 0
            && state.nzones == 0
            && state.union_keys.is_null()
            && state.nrowcmp == 0
            && norderbys == 0
            && index_scan.norderbys == 0
            && nscankeys == index_scan.nkeys;
        if !basic {
            return Ok(false);
        }
        if nscankeys > 0 {
            if scankey.is_null() {
                return Ok(false);
            }
            let bytes = (nscankeys as usize) * SCANKEY_SIZE;
            let a = sift_pg_base::guard::opt_slice(index_scan.keys, bytes);
            let b = sift_pg_base::guard::opt_slice(scankey.cast::<u8>(), bytes);
            if a != b {
                return Ok(false);
            }
        }
        let snap = index_scan.snapshot.cast_const();
        if snap.is_null() || snap != state.last_snap {
            return Ok(false);
        }
        let ok = call_eb(|eb| {
            sift_f2as_pg_am_replay_check(
                index_scan.index_rel.cast(),
                snap.cast(),
                state.last_curcid,
                state.last_cmdid,
                state.last_mver,
                eb,
            )
        })?;
        if !ok {
            return Ok(false);
        }
        sift_f2_stream_rewind(s.cast());
        state.rescans += 1;
        state.replayed = true;
        Ok(true)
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
        let res = (|| -> Result<(), SiftError> {
            let index_scan = &*scan.cast::<IndexScanPrefix>();
            let s = index_scan.opaque;
            if rescan_replay_impl(scan, s, scankey, nscankeys, norderbys)? {
                return Ok(());
            }
            if nscankeys > 0 {
                sift_pg_base::guard::copy_opt(
                    scankey.cast::<u8>(),
                    index_scan.keys,
                    (nscankeys as usize) * SCANKEY_SIZE,
                );
            }
            scan_sort_end_impl(s)?;
            let state = &mut *s.cast::<ScanState>();
            let cx = state.cx;
            sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(cx, eb))?;
            let (hdr, itupdesc, want, project, ord_off, rescans, rescan) = (
                state.hdr,
                state.itupdesc,
                state.want,
                state.project,
                state.ord_off,
                state.rescans,
                state.rescan,
            );
            sift_pg_base::guard::opt_slice_mut(s.cast::<u8>(), F2_SCAN_SIZE).fill(0);
            state.hdr = hdr;
            state.cx = cx;
            state.itupdesc = itupdesc;
            state.want = want;
            state.project = project;
            state.ord_off = ord_off;
            state.rescans = rescans + 1;
            state.rescan = rescan;
            Ok(())
        })();
        let _ = result_to_status(err, res);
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
        let s = (&*scan.cast::<IndexScanPrefix>()).opaque;
        let state = &mut *s.cast::<ScanState>();
        let mut ctx = [0u64; 32];
        state.sink_maybe = maybe;
        state.sink = sink;
        state.sink_arg = arg;
        state.sink_leaves = leaves;
        state.nsink_leaves = nleaves;
        sift_f2as_pg_scan_errctx(scan.cast(), ctx.as_mut_ptr().cast(), true);
        let res = (|| -> Result<(), SiftError> {
            call_eb(|eb| sift_f2as_pg_scan_prepare_run(scan.cast(), s, eb))?;
            if state.recheck_all {
                return call_eb(|eb| {
                    sift_f2as_pg_err_raise(
                        0,
                        ptr::null_mut(),
                        0,
                        c"a qual of the aggregate cannot be decided on the stored values".as_ptr(),
                        c"Run the statement with sift.enable_agg = off: the heap decides such a qual."
                            .as_ptr(),
                        eb,
                    );
                });
            }
            call_eb(|eb| sift_f2as_pg_scan_collect(scan.cast(), s, eb))
        })();
        sift_f2as_pg_scan_errctx(scan.cast(), ctx.as_mut_ptr().cast(), false);
        let _ = result_to_status(err, res);
    }
}
unsafe fn scan_collected(
    scan: *mut HostF2Scan,
    tbm: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let s = (&*scan.cast::<IndexScanPrefix>()).opaque;
        let state = &mut *s.cast::<ScanState>();
        let mut ctx = [0u64; 32];
        sift_f2as_pg_scan_errctx(scan.cast(), ctx.as_mut_ptr().cast(), true);
        let res = (|| -> Result<(), SiftError> {
            if state.replayed {
                state.replayed = false;
                if tbm.is_null() || state.ntids == 0 {
                    return call_eb(|eb| sift_f2as_pg_scan_count(scan.cast(), eb));
                }
                state.collected = false;
            }
            if !state.prepared {
                call_eb(|eb| sift_f2as_pg_scan_prepare_run(scan.cast(), s, eb))?;
            }
            if !state.collected {
                if !tbm.is_null() {
                    let ts = host_alloc_in(state.cx, F2_TBM_SINK_SIZE, 8, true);
                    ts.cast::<*mut c_void>().write(tbm);
                    state.tbm = ts.cast();
                }
                call_eb(|eb| sift_f2as_pg_scan_count(scan.cast(), eb))?;
                call_eb(|eb| sift_f2as_pg_scan_collect(scan.cast(), s, eb))?;
            }
            Ok(())
        })();
        sift_f2as_pg_scan_errctx(scan.cast(), ctx.as_mut_ptr().cast(), false);
        res.map(|()| s)
    }
}
pub(crate) unsafe fn scan_amgetbitmap_impl(
    scan: *mut HostF2Scan,
    tbm: *mut c_void,
    err: &mut SiftErrBuf,
) -> i64 {
    unsafe {
        match scan_collected(scan, tbm) {
            Ok(s) => (&*s.cast::<ScanState>()).ntids,
            Err(e) => {
                let _ = result_to_status(err, Err(e));
                0
            }
        }
    }
}
pub(crate) unsafe fn scan_amgettuple_impl(
    scan: *mut HostF2Scan,
    dir: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let res = (|| -> Result<bool, SiftError> {
            let s = scan_collected(scan, ptr::null_mut())?;
            let state = &*s.cast::<ScanState>();
            let mut t = 0u64;
            let got = if !state.stream.is_null() {
                sift_f2_stream_next(s.cast(), dir, &mut t)
            } else if !state.sort.is_null() && dir != 0 {
                call_eb(|eb| {
                    sift_f2as_pg_tuplesort_get_tid(state.sort, state.get, dir > 0, &mut t, &mut *eb)
                })?
            } else {
                false
            };
            if !got {
                return Ok(false);
            }
            call_eb(|eb| sift_f2as_pg_scan_emit_tid(scan.cast(), s, t, &mut *eb))?;
            Ok(true)
        })();
        match res {
            Ok(v) => v,
            Err(e) => {
                let _ = result_to_status(err, Err(e));
                false
            }
        }
    }
}
pub(crate) unsafe fn scan_amendscan_impl(scan: *mut sift_abi::HostIndexScan, err: *mut SiftErrBuf) {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let s = (&*scan.cast::<IndexScanPrefix>()).opaque;
            let state = &*s.cast::<ScanState>();
            if state.dirty_rows > 0 && state.grans.is_null() {
                sift_f2as_pg_stat_add(5, state.dirty_rows);
            }
            scan_sort_end_impl(s)?;
            call_eb(|eb| rescan_end_impl(s, &mut *eb))?;
            call_eb(|eb| sift_f2as_pg_am_endscan_free(s, state.cx, &mut *eb))
        })();
        let _ = result_to_status(err, res);
    }
}
pub(crate) unsafe fn pa_call_gran_sink_impl(
    s: *mut HostF2Scan,
    rel: *mut HostRel,
    pin: *mut c_void,
    pp: *const c_void,
    schema: *const SiftColSchema,
    g: u32,
    g0: u32,
    zones: *const *const SiftZone,
    dg: *const c_void,
    snap: *mut HostSnap,
    decided: *mut bool,
    offer_zones: *mut *const SiftZone,
    offer_exc: *mut bool,
    pend_hit: bool,
    px: *const HostPendingIndex,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let part_preds = &*pp.cast::<CPartPreds>();
        let state = &*s.cast::<ScanState>();
        let (npreds, preds, exc, nexc) = (state.npred, state.preds, part_preds.exc, part_preds.nexc);
        let npu = npreds.max(0) as usize;
        for (((&zk, pr), oz), oe) in opt_slice(zones, npu)
            .iter()
            .zip(opt_slice(preds, npu))
            .zip(opt_slice_mut(offer_zones, npu))
            .zip(opt_slice_mut(offer_exc, npu))
        {
            *oz = if !zk.is_null() {
                zk.add((g - g0) as usize)
            } else {
                ptr::null()
            };
            *oe = nexc > 0 && sift_f2_exc_has(exc, nexc, g, pr.col);
        }
        let pin_ref = &*pin.cast::<CSiftF2PartPin>();
        let offer = CSiftF2GranOffer {
            rel,
            part: pin_ref.part,
            desc: state.part.cast::<CSiftPartDescHead>(),
            schema,
            g,
            gd: pin_ref.gdir.add(g as usize),
            dead: dg,
            snap,
            preds,
            psets: state.psets,
            npreds,
            decided,
            zones: offer_zones,
            exceptions: offer_exc,
            pend_hit,
            patch: sift_pg_f2_storage::storage::col_delta::srv_scan::sift_cdi_map_granule(
                part_preds.cd_map.cast(),
                g,
            )
            .cast(),
            patch_attno: ptr::null(),
            px,
            vis: SIFT_GVIS_HEAP as u32,
            phys: ptr::null(),
            rows_pass: false,
        };
        let _mcxt = (!state.caller_cx.is_null())
            .then(|| sift_pg_base::pg::PgMcxtGuard::switch(state.caller_cx));
        sift_f2as_pg_call_gran_sink(state.gran_sink, state.gran_arg, &offer, err)
    }
}
pub(crate) unsafe fn pa_batch_leaf_zone_impl(
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    pp: *const c_void,
    g: u32,
    nrows: u32,
    has_cdi: bool,
    leaf: c_int,
    zone_out: *mut SiftZone,
    nrows_out: *mut u32,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        if part.is_null() || has_cdi || leaf < 0 {
            return false;
        }
        let pt = &*part.cast::<CSiftPart>();
        let ncols = u32::from(pt.hdr.ncols);
        if (leaf as u32) >= ncols {
            return false;
        }
        if let Some(part_preds) = pp.cast::<CPartPreds>().as_ref() {
            let (exc, nexc, patch, npatch) = (
                part_preds.exc,
                part_preds.nexc,
                part_preds.patch,
                part_preds.npatch,
            );
            if (nexc > 0 && sift_f2_exc_has(exc, nexc, g, leaf))
                || (npatch > 0 && sift_f2_exc_has(patch, npatch, g, leaf))
            {
                return false;
            }
        }
        let zs = sift_part_section(part.cast(), SEC_ZONES);
        let ng = pt.hdr.ngranules;
        let zsz = size_of::<SiftZone>() as u64;
        if zs.as_ref().is_none_or(|z| z.len != u64::from(ncols) * u64::from(ng) * zsz) {
            return false;
        }
        let off = ((leaf as u64) * u64::from(ng) + u64::from(g)) * zsz;
        let ok = call_eb(|eb| {
            sift_f2e_pg_part_read_sec(rel, part.cast(), zs.cast(), off, zsz, zone_out.cast(), eb)
        });
        match ok {
            Ok(true) => {
                *nrows_out = nrows;
                true
            }
            Ok(false) => false,
            Err(e) => {
                let _ = result_to_status(err, Err(e));
                false
            }
        }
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
        let load = &*ctx.cast::<F2DeferredLoadCtx>();
        pa_batch_leaf_zone_impl(
            load.rel,
            load.part.cast(),
            load.pp.cast(),
            load.g,
            load.n as u32,
            load.has_cdi,
            leaf,
            zone_out,
            nrows_out,
            err,
        )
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
        let res = (|| -> Result<(), SiftError> {
            let load = &*ctx.cast::<F2DeferredLoadCtx>();
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(load.gcx);
            let is_loaded = opt_slice((&*load.lg).loaded, (leaf + 2) as usize)
                .last()
                .copied()
                .unwrap_or(false);
            if !is_loaded {
                let ch = leaf + 1;
                call_eb(|eb| sift_f2as_pg_lazy_gran_load(load.rel, load.lg, &ch, 1, eb))?;
            }
            let cd_map = (&*load.pp).cd_map;
            let schema = &*load.schema.cast::<SiftColSchema>();
            let lfu = leaf as usize;
            let col = schema.cols.add(lfu);
            if load.has_cdi && !cd_map.is_null() {
                if let Some(view) = opt_slice_mut(load.views, schema.ncols.max(0) as usize).get_mut(lfu)
                    && view.isnull.is_null()
                {
                    *view = sift_f2_decode_view(
                        col.cast(),
                        load.v,
                        leaf,
                        load.n,
                        false,
                        ptr::null(),
                        0,
                    );
                }
                call_eb(|eb| {
                    sift_f2as_pg_cdi_map_patch(
                        cd_map,
                        ptr::from_ref(schema).cast(),
                        load.g,
                        load.views,
                        load.n,
                        load.gcx,
                        eb,
                    );
                })?;
            } else {
                sift_f2_decode_elem_view(
                    col.cast(),
                    load.v,
                    leaf,
                    elems,
                    nelems,
                    load.views.add(lfu),
                );
            }
            Ok(())
        })();
        let _ = result_to_status(err, res);
    }
}
pub(crate) unsafe fn pa_prefetch_window_impl(
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    pin: *mut c_void,
    pp: *const c_void,
    schema: *const SiftColSchema,
    dir: *const c_void,
    zones: *const *const SiftZone,
    bound_zones: *const SiftZone,
    g0: u32,
    w: *mut c_void,
    tix: *const CSiftTidIndexEntry,
    snap: *mut HostSnap,
    offer_zones: *mut *const SiftZone,
    offer_exc: *mut bool,
    px: *const HostPendingIndex,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let f2_part_pin = pin.cast::<CSiftF2PartPin>();
            let part_preds = &*pp.cast::<CPartPreds>();
            let state = &mut *s.cast::<ScanState>();
            let window =
                &mut *w.cast::<sift_pg_f2_storage::storage::build::scan::types::CGranuleWindow>();
            let (w_base, wn) = (window.base, window.end - window.base);
            let skipped = &mut window.skipped[..wn as usize];
            let (decided, npreds) = (window.decided, state.npred);
            let np = npreds.max(1) as usize;
            let (exc, nexc, cd_map) = (part_preds.exc, part_preds.nexc, part_preds.cd_map);
            let gdir = dir.cast::<CGranuleDesc>();
            for (iu, skip) in skipped.iter_mut().enumerate() {
                if *skip {
                    continue;
                }
                let g = w_base + iu as u32;
                if !bound_zones.is_null() {
                    let sl = opt_slice(state.sink_leaves, (state.bound_sink_leaf as usize) + 1)
                        .last()
                        .copied()
                        .unwrap_or(0);
                    let he = sift_f2_exc_has(exc, nexc, g, sl);
                    if sift_f2as_pg_zone_bound_excludes(
                        state.bound.cast(),
                        bound_zones.add(g as usize),
                        he,
                    ) {
                        sift_f2as_pg_stat_add(0, 1);
                        if let Some(grans) = state.grans.as_mut() {
                            grans.pruned_zone += 1;
                        }
                        *skip = true;
                        continue;
                    }
                }
                if state.survey {
                    continue;
                }
                let mut has_mask = false;
                if !state.row_mask.is_null() {
                    let pgen = (&*state.part).part_gen;
                    let nrows = opt_slice(gdir, (g as usize) + 1)
                        .last()
                        .map_or(0, |d| c_int::from(d.nrows));
                    let empty = call_eb(|eb| {
                        sift_f2as_pg_row_mask_empty(
                            state.row_mask,
                            pgen,
                            g,
                            nrows,
                            &mut has_mask,
                            &mut *eb,
                        )
                    })?;
                    if empty {
                        if let Some(grans) = state.grans.as_mut() {
                            grans.pruned_tid += 1;
                        }
                        *skip = true;
                        continue;
                    }
                }
                if !has_mask
                    && !state.gran_sink.is_null()
                    && state.bridge.is_null()
                    && state.cands.is_null()
                {
                    let dg = call_eb(|eb| sift_f2as_pg_pin_aux(rel, f2_part_pin, 1, g, eb))?;
                    let tix_g = if !tix.is_null() {
                        tix.add(g as usize)
                    } else {
                        ptr::null()
                    };
                    let ph = sift_f2_pending_granule(cd_map, g, px, tix_g);
                    if call_eb(|eb| {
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
                            &mut *eb,
                        )
                    })? {
                        *skip = true;
                    }
                }
            }
            let af = (&raw mut state.lazy_filter).cast();
            let dense = !state.router.is_null() || sift_afilt_dense(af);
            let mut spans = [[0u32; 2]; SIFT_PF_WINDOW_SPANS];
            if !state.survey
                && state.pinwin.is_null()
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
                        let dec = opt_slice(decided, (wn as usize) * np);
                        'outer: for (i, &skip) in skipped.iter().enumerate() {
                            if !skip
                                && dec
                                    .get(i * np..i * np + npreds as usize)
                                    .is_some_and(|row| row.iter().any(|&d| !d))
                            {
                                defer = true;
                                break 'outer;
                            }
                        }
                    }
                    let nused = if !defer {
                        want_tids = !state.tids_unneeded;
                        sift_f2_scan_used_cols(s, schema, used.as_mut_ptr(), &mut all_used)
                    } else {
                        let cols = sch.cols;
                        let mut nu = 0i32;
                        for pr in opt_slice(state.preds, npreds as usize) {
                            let col0 = pr.col;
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
                        let part = (&*f2_part_pin).part;
                        let pf = call_eb(|eb| {
                            sift_f2as_pg_prefetch_cols(
                                rel,
                                part,
                                gdir,
                                spans.as_ptr(),
                                ns,
                                if all_used { ptr::null() } else { used.as_ptr() },
                                want_tids,
                                eb,
                            )
                        })?;
                        if pf > 0 {
                            sift_f2as_pg_stat_add(4, pf);
                            if let Some(grans) = state.grans.as_mut() {
                                grans.aio_batches += 1;
                                grans.aio_blocks += pf;
                            }
                        }
                    }
                }
            }
            Ok(())
        })();
        let _ = result_to_status(err, res);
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
    unsafe {
        let res = (|| -> Result<bool, SiftError> {
            let state = &*s.cast::<ScanState>();
            let pin_ref = &*pin.cast::<CSiftF2PartPin>();
            let desc_r = &*(&raw const pin_ref.desc).cast::<CSiftPartDesc>();
            if state.part_dict_sink.is_null()
                || state.sink_dict.is_null()
                || !scan_whole_parts(state)
                || !px.is_null()
                || has_col_delta
                || pin_ref.desc.dv_blk != u32::MAX
                || desc_r.ndead != 0
            {
                return Ok(false);
            }
            let nsink = state.nsink_leaves.max(0) as usize;
            let mut dicts: Vec<CSiftGranuleDict> =
                vec![sift_pg_base::zero::FromZeros::new_zeroed(); nsink.max(1)];
            for ((&want, &lf), dict) in opt_slice(state.sink_dict, nsink)
                .iter()
                .zip(opt_slice(state.sink_leaves, nsink))
                .zip(&mut dicts)
            {
                if want {
                    call_eb(|eb| {
                        sift_f2as_pg_part_dict_load(rel, pin_ref.part, lf, dict, &mut *eb);
                    })?;
                }
            }
            call_eb(|eb| {
                crate::leaf::pg::sift_f2as_pg_pa_call_part_dict_sink(
                    s,
                    ptr::from_ref(&pin_ref.desc).cast(),
                    dicts.as_ptr(),
                    &mut *eb,
                )
            })
        })();
        match res {
            Ok(v) => v,
            Err(e) => {
                let _ = result_to_status(err, Err(e));
                false
            }
        }
    }
}
pub(crate) unsafe fn pa_zones_check_impl(
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    pin: *mut c_void,
    has_col_delta: bool,
    d: *const CSiftPartDesc,
    px: *const HostPendingIndex,
    ng_out: &mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let (state, dr) = (&*s.cast::<ScanState>(), &*d);
        if state.zone_sink.is_null()
            || !scan_whole_parts(state)
            || state.nsink_leaves == 0
            || !px.is_null()
            || dr.dv_blk != u32::MAX
            || has_col_delta
        {
            return false;
        }
        let pin_p = pin.cast::<CSiftF2PartPin>();
        let mut nexc = 0i32;
        if let Err(e) = call_eb(|eb| sift_f2as_pg_pin_exc(rel, pin_p, &mut nexc, &mut *eb)) {
            let _ = result_to_status(err, Err(e));
            return false;
        }
        *ng_out = (&*(&*pin_p).part).hdr.ngranules;
        nexc == 0
    }
}
