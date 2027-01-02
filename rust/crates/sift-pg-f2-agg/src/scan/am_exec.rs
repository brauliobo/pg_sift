use super::layout::{PartPin, ScanState, scan_state};
use crate::common::call_eb;
use crate::consts::{SIFT_GVIS_HEAP, SK_ISNULL, SK_SEARCHNOTNULL, SK_SEARCHNULL};
use crate::leaf::pg::{
    sift_f2as_pg_am_endscan_free, sift_f2as_pg_am_replay_check, sift_f2as_pg_call_gran_sink, sift_f2as_pg_err_raise,
    sift_f2as_pg_lazy_gran_load, sift_f2as_pg_part_dict_load, sift_f2as_pg_pin_aux, sift_f2as_pg_prefetch_cols,
    sift_f2as_pg_row_mask_empty, sift_f2as_pg_scan_collect, sift_f2as_pg_scan_count, sift_f2as_pg_scan_emit_tid,
    sift_f2as_pg_scan_errctx, sift_f2as_pg_scan_prepare_run, sift_f2as_pg_stat_add, sift_f2as_pg_tuplesort_get_tid,
    sift_f2as_pg_zone_bound_excludes,
};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPartDescHead};
use crate::scan::ord_exec::scan_sort_end_impl;
use crate::scan::rescan::rescan_end_impl;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::ptr::NonNull;
use sift_abi::{HostF2Scan, HostRel};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftGranuleDict;
use sift_pg_agg_exec::f2_bridge_stream::{sift_f2_stream_next, sift_f2_stream_rewind};
use sift_pg_agg_exec::f2_prefetch::{sift_pf_survivor_spans, sift_pf_window_wanted};
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_agg_exec::store_scan::ScanCallback;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::gateway::palloc_aligned_in_checked;
use sift_pg_base::pg::mcxt::host_mcxt_reset;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::abi::PartViewRef;
use sift_pg_f2_storage::storage::build::scan::exec_gran::PrefetchWindow;
use sift_pg_f2_storage::storage::build::scan::sparse_gran::F2DeferredLoadCtx;
use sift_pg_f2_storage::storage::build::scan::types::CPartPreds;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
use sift_pg_f2_storage::storage::root::view::sift_f2_decode_elem_view;
use sift_pg_sys::pg::{IndexScanDescData, ScanKeyData, TIDBitmap};
use sift_pg_table::col::api::SiftColSchema;
const SIFT_PF_WINDOW_SPANS: usize = 5;
const F2_TBM_SINK_SIZE: usize = 49168;
#[inline]
pub(super) fn scan_whole_parts(state: &ScanState) -> bool {
    state.npred.get() == 0
        && state.bridge.get().is_null()
        && state.router.get().is_null()
        && !state.tid_range.get()
        && state.row_mask.get().is_null()
        && state.nzones.get() == 0
        && state.bound.get().is_null()
}
pub fn same_key(a: &ScanKeyData, b: &ScanKeyData) -> bool {
    a.sk_flags == b.sk_flags
        && a.sk_attno == b.sk_attno
        && a.sk_strategy == b.sk_strategy
        && a.sk_subtype == b.sk_subtype
        && a.sk_collation == b.sk_collation
        && (a.sk_flags & (SK_ISNULL | SK_SEARCHNULL | SK_SEARCHNOTNULL) != 0
            || (a.sk_argument == b.sk_argument
                && a.sk_func.fn_oid == b.sk_func.fn_oid
                && a.sk_func.fn_expr == b.sk_func.fn_expr))
}
fn rescan_replay_impl(
    scan: &sift_abi::HostIndexScan,
    state: &ScanState,
    keys: Option<&[ScanKeyData]>,
    norderbys: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let index_scan = &*scan.as_ptr().cast::<IndexScanDescData>();
        let Some(keys) = keys else { return Ok(false) };
        let basic = state.has_rescan_snap.get()
            && state.rescan_keys_byval.get()
            && state.collected.get()
            && state.prepared.get()
            && state.sink.get().is_null()
            && state.tbm.get().is_null()
            && state.sort.get().is_null()
            && state.ord.get().is_null()
            && state.nret.get() == 0
            && !index_scan.xs_want_itup
            && state.pinned_plan.get().is_null()
            && state.bridge.get().is_null()
            && state.router.get().is_null()
            && state.row_mask.get().is_null()
            && !state.survey.get()
            && !state.tid_range.get()
            && state.n_ext_preds.get() == 0
            && state.nskip_gens.get() == 0
            && state.nzones.get() == 0
            && state.union_keys.get().is_null()
            && state.nrowcmp.get() == 0
            && norderbys == 0
            && index_scan.numberOfOrderBys == 0
            && keys.len() as i32 == index_scan.numberOfKeys;
        if !basic {
            return Ok(false);
        }
        if !keys.is_empty()
            && (index_scan.keyData.is_null()
                || !opt_slice(index_scan.keyData, keys.len()).iter().zip(keys).all(|(a, b)| same_key(a, b)))
        {
            return Ok(false);
        }
        let snap = index_scan.xs_snapshot.cast_const().cast::<c_void>();
        if snap.is_null() || snap != state.last_snap.get() {
            return Ok(false);
        }
        let ok = call_eb(|eb| {
            sift_f2as_pg_am_replay_check(
                index_scan.indexRelation.cast(),
                snap.cast(),
                state.last_curcid.get(),
                state.last_cmdid.get(),
                state.last_mver.get(),
                eb,
            )
        })?;
        if !ok {
            return Ok(false);
        }
        sift_f2_stream_rewind(state.host().as_ptr().cast());
        state.rescans.set(state.rescans.get() + 1);
        state.replayed.set(true);
        Ok(true)
    }
}
pub(crate) fn scan_amrescan_impl(
    scan: &sift_abi::HostIndexScan,
    keys: Option<&[ScanKeyData]>,
    norderbys: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let index_scan = &*scan.as_ptr().cast::<IndexScanDescData>();
        let state = scan_state(&*scan);
        if rescan_replay_impl(scan, state, keys, norderbys)? {
            return Ok(());
        }
        if let Some(keys) = keys {
            sift_pg_base::guard::copy_opt(keys.as_ptr(), index_scan.keyData, keys.len());
        }
        scan_sort_end_impl(state)?;
        let cx = state.cx.get();
        host_mcxt_reset(cx)?;
        let (hdr, itupdesc, want, project, ord_off, rescans, rescan) = (
            state.hdr.get(),
            state.itupdesc.get(),
            state.want.get(),
            state.project.get(),
            state.ord_off.get(),
            state.rescans.get(),
            state.rescan.get(),
        );
        state.host().as_ptr().cast::<u8>().write_bytes(0, size_of::<ScanState>());
        state.hdr.set(hdr);
        state.cx.set(cx);
        state.itupdesc.set(itupdesc);
        state.want.set(want);
        state.project.set(project);
        state.ord_off.set(ord_off);
        state.rescans.set(rescans + 1);
        state.rescan.set(rescan);
        Ok(())
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) scan_sink_run_impl(scan: &HostF2Scan, callback: ScanCallback<'_, Option<NonNull<c_void>>>, leaves: Option<&[c_int]>, maybe: bool,) -> Result<(), SiftError> => {
        let state = scan_state(&*scan.as_ptr().cast());
        let mut ctx = [0u64; 32];
        state.sink_maybe.set(maybe);
        let (sink, arg) = callback.parts();
        state.sink.set(sink.map_or(ptr::null(), |s| s.as_ptr()));
        state.sink_arg.set(arg);
        state.sink_leaves.set(leaves.map_or(ptr::null(), <[i32]>::as_ptr));
        state.nsink_leaves.set(leaves.map_or(0, |l| l.len() as i32));
        sift_f2as_pg_scan_errctx(scan.as_ptr().cast(), ctx.as_mut_ptr().cast(), true);
        let res = (|| -> Result<(), SiftError> {
            call_eb(|eb| sift_f2as_pg_scan_prepare_run(scan.as_ptr().cast(), state.host().as_ptr().cast(), eb))?;
            if state.recheck_all.get() {
                return call_eb(|eb| {
                    sift_f2as_pg_err_raise(
                        0,
                        ptr::null_mut(),
                        0,
                        c"a qual of the aggregate cannot be decided on the stored values".as_ptr(),
                        c"Run the statement with sift.enable_agg = off: the heap decides such a qual.".as_ptr(),
                        eb,
                    );
                });
            }
            call_eb(|eb| sift_f2as_pg_scan_collect(scan.as_ptr().cast(), state.host().as_ptr().cast(), eb))
        })();
        sift_f2as_pg_scan_errctx(scan.as_ptr().cast(), ctx.as_mut_ptr().cast(), false);
        res
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) scan_collected(scan: &HostF2Scan, tbm: Option<NonNull<TIDBitmap>>) -> Result<&ScanState, SiftError> => {
        let state = scan_state(&*scan.as_ptr().cast());
        let mut ctx = [0u64; 32];
        sift_f2as_pg_scan_errctx(scan.as_ptr().cast(), ctx.as_mut_ptr().cast(), true);
        let res = (|| -> Result<(), SiftError> {
            if state.replayed.get() {
                state.replayed.set(false);
                if tbm.is_none() || state.ntids.get() == 0 {
                    return call_eb(|eb| sift_f2as_pg_scan_count(scan.as_ptr().cast(), eb));
                }
                state.collected.set(false);
            }
            if !state.prepared.get() {
                call_eb(|eb| sift_f2as_pg_scan_prepare_run(scan.as_ptr().cast(), state.host().as_ptr().cast(), eb))?;
            }
            if !state.collected.get() {
                if let Some(tbm) = tbm {
                    let ts = palloc_aligned_in_checked(state.cx.get(), F2_TBM_SINK_SIZE, 8, true)?;
                    ts.cast::<NonNull<TIDBitmap>>().write(tbm);
                    state.tbm.set(ts.cast());
                }
                call_eb(|eb| sift_f2as_pg_scan_count(scan.as_ptr().cast(), eb))?;
                call_eb(|eb| sift_f2as_pg_scan_collect(scan.as_ptr().cast(), state.host().as_ptr().cast(), eb))?;
            }
            Ok(())
        })();
        sift_f2as_pg_scan_errctx(scan.as_ptr().cast(), ctx.as_mut_ptr().cast(), false);
        res.map(|()| state)
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) scan_amgettuple_impl(scan: &HostF2Scan, dir: c_int) -> Result<bool, SiftError> => {
        let state = scan_collected(scan, None)?;
        let mut t = 0u64;
        let got = if !state.stream.get().is_null() {
            let Some(key) = sift_f2_stream_next(state.host(), dir) else { return Ok(false) };
            t = key;
            true
        } else if !state.sort.get().is_null() && dir != 0 {
            call_eb(|eb| sift_f2as_pg_tuplesort_get_tid(state.sort.get(), state.get.get().cast(), dir > 0, &mut t, eb))?
        } else {
            false
        };
        if !got {
            return Ok(false);
        }
        call_eb(|eb| sift_f2as_pg_scan_emit_tid(scan.as_ptr().cast(), state.host().as_ptr().cast(), t, eb))?;
        Ok(true)
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) scan_amendscan_impl(scan: &sift_abi::HostIndexScan) -> Result<(), SiftError> => {
        let state = scan_state(&*scan.as_ptr().cast());
        if state.dirty_rows.get() > 0 && state.grans.get().is_null() {
            sift_f2as_pg_stat_add(5, state.dirty_rows.get());
        }
        scan_sort_end_impl(state)?;
        rescan_end_impl(state)?;
        call_eb(|eb| sift_f2as_pg_am_endscan_free(state.host().as_ptr().cast(), state.cx.get(), eb))
    };
}
crate::scan::pg_safe_fns! {
    pub pa_deferred_leaf_zone_impl(load: &F2DeferredLoadCtx, leaf: i32) -> Result<Option<(SiftZone, u32)>, SiftError> => {
    if load.has_cdi || leaf < 0 {
        return Ok(None);
    }
    {
        let Some(part) = core::ptr::NonNull::new(load.part.cast_mut().cast())
            .map(sift_pg_col::host::types::OpenPart::from_non_null)
            .map(PartViewRef::from)
        else {
            return Ok(None);
        };
        if let Some(p) = load.pp.cast::<CPartPreds>().as_ref() {
            if (p.nexc > 0 && sift_f2_exc_has(p.exc, p.nexc, load.g, leaf))
                || (p.npatch > 0 && sift_f2_exc_has(p.patch, p.npatch, load.g, leaf))
            {
                return Ok(None);
            }
        }
        let Some(section) = crate::abi_readers::zone_section(part) else { return Ok(None) };
        Ok(crate::abi_readers::read_zone_at(&*load.rel, section, leaf, load.g)?.map(|zone| (zone, load.n as u32)))
    }
    };
}
crate::scan::pg_safe_fns! {
    pub pa_deferred_load_elems_impl(ctx: &mut F2DeferredLoadCtx, leaf: c_int, elems: &[u16]) -> Result<(), SiftError> => {
        if leaf < 0 || elems.is_empty() {
            return Ok(());
        }
        let load = ctx;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(load.gcx);
        let is_loaded = opt_slice((&*load.lg).loaded, (leaf + 2) as usize).last().copied().unwrap_or(false);
        if !is_loaded {
            let ch = leaf + 1;
            call_eb(|eb| sift_f2as_pg_lazy_gran_load(load.rel, load.lg, &ch, 1, eb))?;
        }
        let schema = &*load.schema.cast::<SiftColSchema>();
        let index = leaf as usize;
        let col = &schema.cols()[index];
        let view = &mut sift_pg_base::guard::opt_slice_mut(load.views, index + 1)[index];
        sift_f2_decode_elem_view(&*ptr::from_ref(col).cast(), &*load.v, leaf, elems, view);
        Ok(())
    };
}
pub fn pa_prefetch_window_impl(
    PrefetchWindow {
        rel,
        scan,
        pin,
        pp,
        schema,
        g0,
        snap,
        px,
        zones,
        bound_zones,
        window,
        tix,
        offer_zones,
        offer_exc,
    }: PrefetchWindow<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let state = ScanState::of(scan);
        let pin = ptr::NonNull::from(pin);
        let schema = &*ptr::from_ref(schema).cast::<SiftColSchema>();
        let (w_base, wn) = (window.base, window.end - window.base);
        let skipped = &mut window.skipped[..wn as usize];
        let (decided, npreds) = (window.decided, state.npred.get());
        let np = npreds.max(1) as usize;
        let (exc, nexc) = (pp.exc, pp.nexc);
        let gdir = pin.as_ref().granules();
        let decided = opt_slice(decided, (wn as usize) * np);
        for (iu, skip) in skipped.iter_mut().enumerate() {
            if *skip {
                continue;
            }
            let g = w_base + iu as u32;
            if let Some(bound_zones) = bound_zones {
                let sl = opt_slice(state.sink_leaves.get(), (state.bound_sink_leaf.get() as usize) + 1)
                    .last()
                    .copied()
                    .unwrap_or(0);
                let he = sift_f2_exc_has(exc, nexc, g, sl);
                if sift_f2as_pg_zone_bound_excludes(state.bound.get().cast(), &bound_zones[g as usize], he) {
                    sift_f2as_pg_stat_add(0, 1);
                    if let Some(grans) = state.grans.get().as_mut() {
                        grans.pruned_zone += 1;
                    }
                    *skip = true;
                    continue;
                }
            }
            if state.survey.get() {
                continue;
            }
            let mut has_mask = false;
            if !state.row_mask.get().is_null() {
                let pgen = pin.as_ref().desc.get().part_gen;
                let nrows = c_int::from(gdir[g as usize].nrows);
                let empty = call_eb(|eb| {
                    sift_f2as_pg_row_mask_empty(state.row_mask.get().cast(), pgen, g, nrows, &mut has_mask, eb)
                })?;
                if empty {
                    if let Some(grans) = state.grans.get().as_mut() {
                        grans.pruned_tid += 1;
                    }
                    *skip = true;
                    continue;
                }
            }
            if !has_mask
                && !state.gran_sink.get().is_null()
                && state.bridge.get().is_null()
                && state.cands.get().is_null()
            {
                let pend_hit = pp.pending_granule(g, px, tix.map(|t| &t[g as usize]));
                let dg = call_eb(|eb| sift_f2as_pg_pin_aux(rel.as_ptr(), pin.as_ptr(), 1, g, eb))?;
                let preds = state.preds.get();
                let npu = npreds.max(0) as usize;
                for (((&zk, pr), oz), oe) in
                    zones.iter().zip(opt_slice(preds, npu)).zip(&mut *offer_zones).zip(&mut *offer_exc)
                {
                    let g_off = (g - g0) as usize;
                    *oz = opt_slice(zk, g_off + 1).get(g_off).map_or(ptr::null(), ptr::from_ref);
                    *oe = nexc > 0 && sift_f2_exc_has(exc, nexc, g, pr.col);
                }
                let offer = GranuleOffer::new(CSiftF2GranOffer {
                    rel: rel.as_ptr(),
                    part: pin.as_ref().part_ptr(),
                    desc: state.part.get().cast::<CSiftPartDescHead>(),
                    schema: ptr::from_ref(schema),
                    g,
                    gd: &gdir[g as usize],
                    dead: dg,
                    snap: snap.map_or(core::ptr::null_mut(), sift_abi::HostSnap::as_ptr),
                    preds,
                    psets: state.psets.get().cast(),
                    npreds,
                    decided: decided[iu * np..(iu + 1) * np].as_ptr(),
                    zones: offer_zones.as_ptr(),
                    exceptions: offer_exc.as_ptr(),
                    pend_hit,
                    patch: sift_pg_f2_storage::storage::col_delta::srv_scan::sift_cdi_map_granule(pp.cd_map.cast(), g)
                        .cast(),
                    patch_attno: ptr::null(),
                    px: px.map_or(core::ptr::null_mut(), |h| h.as_ptr()),
                    vis: SIFT_GVIS_HEAP as u32,
                    phys: ptr::null(),
                    rows_pass: false,
                });
                let _mcxt = (!state.caller_cx.get().is_null())
                    .then(|| sift_pg_base::pg::PgMcxtGuard::switch(state.caller_cx.get()));
                if call_eb(|eb| sift_f2as_pg_call_gran_sink(state.gran_sink.get(), state.gran_arg.get(), &offer, eb))? {
                    *skip = true;
                }
            }
        }
        let dense = !state.router.get().is_null() || state.order.get().is_dense();
        let mut spans = [[0u32; 2]; SIFT_PF_WINDOW_SPANS];
        if !state.survey.get()
            && state.pinwin.get().is_null()
            && !gdir.is_empty()
            && sift_pf_window_wanted(w_base - g0, dense)
        {
            let ns = sift_pf_survivor_spans(skipped, w_base, wn, spans.as_mut_ptr());
            if ns > 0 {
                let ncols = schema.ncols_raw().max(1) as usize;
                let mut used = vec![false; ncols];
                let mut defer = false;
                if npreds > 0 && !state.order.get().is_dense() {
                    let dec = decided;
                    'outer: for (i, &skip) in skipped.iter().enumerate() {
                        if !skip && dec.get(i * np..i * np + npreds as usize).is_some_and(|row| row.iter().any(|&d| !d))
                        {
                            defer = true;
                            break 'outer;
                        }
                    }
                }
                let want_tids = !defer && !state.tids_unneeded.get();
                let nused = state.used_cols(schema, &mut used, defer);
                let all_used = nused == ncols;
                if nused > 0 || want_tids {
                    let part = pin.as_ref().part_ptr();
                    let pf = call_eb(|eb| {
                        sift_f2as_pg_prefetch_cols(
                            rel.as_ptr(),
                            part,
                            gdir.as_ptr(),
                            &spans,
                            ns,
                            if all_used { ptr::null() } else { used.as_ptr() },
                            want_tids,
                            eb,
                        )
                    })?;
                    if pf > 0 {
                        sift_f2as_pg_stat_add(4, pf);
                        if let Some(grans) = state.grans.get().as_mut() {
                            grans.aio_batches += 1;
                            grans.aio_blocks += pf;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
pub(crate) fn pa_part_dicts_answer_impl(
    rel: &HostRel,
    state: &ScanState,
    has_col_delta: bool,
    pin: PartPin,
    has_pending: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let desc = pin.as_ref().desc.get();
        let desc_r = &*core::ptr::from_ref(&desc).cast::<CSiftPartDesc>();
        if state.part_dict_sink.get().is_null()
            || state.sink_dict.get().is_null()
            || !scan_whole_parts(state)
            || has_pending
            || has_col_delta
            || desc.dv_blk != u32::MAX
            || desc_r.ndead != 0
        {
            return Ok(false);
        }
        let nsink = state.nsink_leaves.get().max(0) as usize;
        let mut dicts: Vec<CSiftGranuleDict> = vec![sift_pg_base::zero::FromZeros::new_zeroed(); nsink.max(1)];
        for ((&want, &lf), dict) in opt_slice(state.sink_dict.get(), nsink)
            .iter()
            .zip(opt_slice(state.sink_leaves.get(), nsink))
            .zip(&mut dicts)
        {
            if want {
                call_eb(|eb| {
                    sift_f2as_pg_part_dict_load(rel.as_ptr(), pin.as_ref().part_ptr(), lf, dict, eb);
                })?;
            }
        }
        call_eb(|eb| {
            crate::leaf::pg::sift_f2as_pg_pa_call_part_dict_sink(
                state.host().as_ptr().cast(),
                core::ptr::from_ref(&desc).cast(),
                &dicts,
                eb,
            )
        })
    }
}
