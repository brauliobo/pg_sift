use super::op_dispatch::{CSiftPendDelIndex, sift_f2st_phase_visit};
use super::types::{
    CSiftScopeRouter, PG_INVALID_BLOCK, SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_TAIL_BACKED, pg_alloc0,
};
use super::types_scan::{
    CSiftColDeltaGranMap, CSiftF2GranuleBuf, CSiftPartRead, CSiftStorePart, CSiftStoreScan, CSiftStoreScanOpts,
    CSiftTblVis, CSiftTidBridge,
};
use crate::f2::storage::abi::base::CColPred;
use crate::f2::storage::abi::structs::{
    CColView, CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftF2Store, CSiftKeyPlan, CSiftPart, CSiftPartDesc,
    CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::types::CSiftF2Spans;
use crate::f2::storage::compact::runner::pg_try::{part_has_col_delta, pg_try};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{
    SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_ICONTAINS, SIFT_COL_CMP_IN,
    SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL,
    SIFT_COL_CMP_PREFIX, SIFT_COL_CMP_SUFFIX,
};
use sift_abi::{HostRel, HostSnap};
pub(crate) use sift_f2_wire::store_op_dispatch_scan_records::CParPartRefFull;
use sift_host::SiftError;
use sift_pg_base::abi::agg_types::CSiftScanRowMask;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::PgRef;
const _: () = assert!(size_of::<CParPartRefFull>() == 456);
use crate::f2::storage::root::stor::gbuf::sift_f2_gbuf_open_sliced;
pub use crate::pg::externs::list_free;
#[inline]
pub(crate) fn colop_prior(op: c_int, unit: f64, null_pass: f64) -> (f64, f64) {
    let op_u = op as u32;
    if op_u == SIFT_COL_CMP_ISNULL {
        return (null_pass, 0.1);
    }
    if op_u == SIFT_COL_CMP_NOTNULL {
        return (1.0 - null_pass, 0.1);
    }
    if op_u == SIFT_COL_CMP_CONTAINS || op_u == SIFT_COL_CMP_ICONTAINS || op_u == SIFT_COL_CMP_SUFFIX {
        return (0.2, 15.0);
    }
    let pass = match op_u {
        x if x == SIFT_COL_CMP_EQ => 0.1,
        x if x == SIFT_COL_CMP_IN || x == SIFT_COL_CMP_PREFIX => 0.2,
        x if x == SIFT_COL_CMP_LT || x == SIFT_COL_CMP_LE || x == SIFT_COL_CMP_GT || x == SIFT_COL_CMP_GE => 0.5,
        x if x == SIFT_COL_CMP_NE || x == SIFT_COL_CMP_NOTIN => 0.9,
        _ => 0.5,
    };
    (pass, unit)
}
#[inline]
pub(crate) fn skip_kind_is_bloom(sk: c_int) -> bool {
    sk == 4 || sk == 5
}
pub(super) unsafe fn visible_row(
    vis: &mut CSiftTblVis,
    buffer: &CSiftF2GranuleBuf,
    pending: Option<&CSiftPendDelIndex>,
    row: u64,
) -> Result<bool, SiftError> {
    unsafe { crate::host::sift_tbl_f2_vis_row(vis, buffer, row as u16, pending) }
}
pub(super) unsafe fn visible_granule(
    vis: &mut CSiftTblVis,
    buffer: &CSiftF2GranuleBuf,
    dst: &mut [u64],
) -> Result<(), SiftError> {
    let mask = dst.try_into().map_err(|_| SiftError::invariant("invalid granule mask length"))?;
    unsafe { crate::host::sift_tbl_f2_vis_granule(vis, buffer, None, mask).map(|_| ()) }
}
pub(super) unsafe fn pending_index(
    rel: &HostRel,
    snapshot: &HostSnap,
    staged: Option<&CSiftPendDelIndex>,
    part_id: u64,
    head: u64,
    table: bool,
) -> Result<*mut sift_abi::HostPendingIndex, SiftError> {
    let (rel, snapshot, staged) =
        (rel.as_ptr(), snapshot.as_ptr(), staged.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut().cast()));
    unsafe {
        pg_try(move || {
            if table {
                crate::host::sift_tbl_f2_pending_index_head(rel, part_id, head as u32, snapshot).cast()
            } else {
                crate::f2::storage::root::entry::sift_f2_pending_index_head(rel, part_id, head as u32, snapshot, staged)
                    .cast()
            }
        })
    }
}
pub(super) unsafe fn release_pending(
    index: Option<PgRef<'_, sift_abi::HostPendingIndex>>,
    parent: Option<PgRef<'_, sift_abi::HostPendingIndex>>,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_release(
                index.map_or(ptr::null_mut(), PgRef::as_ptr).cast(),
                parent.map_or(ptr::null_mut(), PgRef::as_ptr).cast(),
            );
        })
    }
}
pub(super) unsafe fn staged_index(tids: &[u64]) -> Result<*mut sift_abi::HostPendingIndex, SiftError> {
    unsafe { pg_try(move || crate::f2::storage::root::entry::sift_f2_staged_index(tids)) }
}
pub(super) unsafe fn begin_visibility(rel: &HostRel, snap: &HostSnap, vis: &mut CSiftTblVis) -> Result<(), SiftError> {
    let (snap, vis) = (snap.as_ptr(), ptr::from_mut(vis));
    unsafe {
        crate::host::sift_tbl_f2_predicate_scan(rel, &*snap)?;
        pg_try(move || {
            crate::host::sift_tbl_f2_vis_begin(vis.cast(), rel.as_ptr(), snap);
        })
    }
}
pub(super) unsafe fn probe_tid(bridge: &mut CSiftTidBridge, tid: u64) -> Result<(c_int, f64), SiftError> {
    let bridge = ptr::from_mut(bridge).cast();
    unsafe {
        pg_try(move || {
            let mut sc: f32 = 0.0;
            let status: c_int =
                sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_probe_tid(bridge, tid, &mut sc) as c_int;
            (status, f64::from(sc))
        })
    }
}
pub(super) unsafe fn bridge_matches(
    bridge: &mut CSiftTidBridge,
    lo: u64,
    hi: u64,
    bloom: u64,
) -> Result<bool, SiftError> {
    let bridge = ptr::from_mut(bridge).cast();
    unsafe {
        pg_try(move || {
            sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_granule_may_match(bridge, lo, hi, bloom)
        })
    }
}
pub(super) unsafe fn router_wants(
    router: &mut CSiftScopeRouter,
    generation: u64,
    granule: u64,
) -> Result<bool, SiftError> {
    let router = ptr::from_mut(router).cast();
    unsafe {
        pg_try(move || crate::f2::storage::cube::scope::sift_scope_router_wants(router, generation, granule as u32))
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn take_pin(
    window: PgRef<'_, crate::storage::root::scan::pin_win::PinWin<'_>>,
    rel: &HostRel,
    schema: &CSiftColSchema,
    entry: &CSiftPartitionEntry,
    pin: &mut CSiftF2PartPin,
    replay: unsafe extern "C" fn(*mut c_void, *const c_void, *mut CSiftF2PartPin, u32),
    granule: u64,
    eligible: bool,
    scan_arg: PgRef<'_, CSiftStoreScan>,
) -> Result<bool, SiftError> {
    let (schema, entry, pin) =
        (ptr::from_ref(schema).cast_mut().cast(), ptr::from_ref(entry).cast_mut().cast(), ptr::from_mut(pin).cast());
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::scan::pin_win::sift_pin_win_take_table(
                window.as_ptr(),
                rel.as_ptr(),
                schema,
                entry,
                pin,
                granule as u32,
                eligible,
                (replay as *const ()).cast(),
                scan_arg.as_ptr().cast(),
            )
        })
    }
}
pub(super) unsafe fn pin_predicates(
    window: &sift_abi::handles::SiftPinWin,
    schema: &CSiftColSchema,
    preds: &[CColPred],
) -> Result<(), SiftError> {
    let (window, schema, preds_ptr, count) = (
        window.as_ptr().cast(),
        ptr::from_ref(schema).cast_mut().cast(),
        preds.as_ptr().cast_mut().cast(),
        preds.len() as c_int,
    );
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::scan::pin_win::sift_pin_win_table_preds(window, schema, preds_ptr, count);
        })
    }
}
pub(super) unsafe fn open_buffer(
    rel: &HostRel,
    store: &CSiftF2Store,
    pin: &mut CSiftF2PartPin,
    cx: McxtRef<'_>,
    granule: u64,
) -> Result<*mut CSiftF2GranuleBuf, SiftError> {
    let (store, pin, cx) = (ptr::from_ref(store).cast_mut(), ptr::from_mut(pin).cast(), cx.as_ptr());
    unsafe { pg_try(move || sift_f2_gbuf_open_sliced(rel.as_ptr(), store, pin, granule as u32, cx)).map(|p| p.cast()) }
}
pub(super) unsafe fn unref_buffer(buffer: PgRef<'_, CSiftF2GranuleBuf>) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref(buffer.as_ptr().cast());
        })
    }
}
pub(super) unsafe fn decode_buffer(buffer: &mut CSiftF2GranuleBuf, phys: c_int, kind: c_int) -> Result<(), SiftError> {
    let buffer = ptr::from_mut(buffer).cast();
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_decode(buffer, phys, kind);
        })
    }
}
pub(super) unsafe fn begin_delta(
    rel: &HostRel,
    vis: &mut CSiftTblVis,
    cx: McxtRef<'_>,
) -> Result<*mut c_void, SiftError> {
    let mut scan = core::ptr::null_mut();
    unsafe {
        crate::host::sift_rs_col_delta_scan_begin(
            rel.as_ptr(),
            ptr::from_mut(vis).cast(),
            cx.as_ptr(),
            false,
            &mut scan,
        )
    }?;
    Ok(scan.cast())
}
pub(super) unsafe fn attach_delta(
    delta: &sift_abi::handles::SiftColDeltaScan,
    entry: &CSiftPartitionEntry,
    buffer: &mut CSiftF2GranuleBuf,
) -> Result<(), SiftError> {
    unsafe {
        crate::host::sift_rs_col_delta_scan_attach(
            delta.as_ptr().cast(),
            ptr::from_ref(entry).cast(),
            ptr::from_mut(buffer).cast(),
        )
    }
}
pub(super) unsafe fn patch_granule(
    patch: &CSiftColDeltaGranMap,
    parents: Option<&[i16]>,
    attrs: Option<&[i16]>,
    views: &mut [CColView],
    cx: McxtRef<'_>,
    load: Option<crate::manifest::fm_entry::LoadLeavesFn>,
    nrows: c_int,
    part: &CSiftStorePart,
) -> Result<(), SiftError> {
    let (patch, ncols, views, cx, callback_arg) = (
        ptr::from_ref(patch),
        views.len() as c_int,
        views.as_mut_ptr(),
        cx.as_ptr(),
        ptr::from_ref(part).cast_mut().cast(),
    );
    unsafe {
        pg_try(move || {
            crate::f2::manifest::fm_entry::sift_cdi_patch_granule_att(
                patch,
                ncols,
                parents,
                attrs,
                views,
                ptr::null_mut(),
                nrows,
                <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(cx),
                load,
                callback_arg,
            );
        })
    }
}
pub(super) unsafe fn has_delta(rel: &HostRel, entry: &CSiftPartitionEntry) -> Result<bool, SiftError> {
    let entry = ptr::from_ref(entry).cast();
    unsafe { pg_try(move || part_has_col_delta(rel.as_ptr(), entry)) }
}
pub(super) unsafe fn matching_view(
    rel: &HostRel,
    store: &CSiftF2Store,
    ks: &[u8; size_of::<sift_pg_table::types::CF2KeySet>()],
    cx: McxtRef<'_>,
) -> Result<*mut c_void, SiftError> {
    const { assert!(core::mem::offset_of!(CSiftStoreScan, ks) % align_of::<sift_pg_table::types::CF2KeySet>() == 0) };
    unsafe {
        crate::storage::root::scan::slab_view::view_matching_res(rel, store, Some(&*ks.as_ptr().cast()), cx)
            .map(|view| view.cast_mut().cast())
    }
}
pub(super) unsafe fn init_scan(scan: &mut CSiftStoreScan) -> Result<bool, SiftError> {
    let scan = ptr::from_mut(scan);
    unsafe {
        pg_try(move || {
            let s = &mut *scan;
            let o = &*s.o;
            s.f = crate::f2::storage::part::marks::sift_f2_store_rel(o.store.cast());
            s.psets = (crate::host::bindings().agg.sift_f2_pred_sets_new)(s.cx, o.npreds).cast();
            let ks_ok = crate::f2::storage::part::prune::sift_f2_key_set(
                o.rel,
                (&raw const s.f).cast(),
                o.preds,
                o.npreds,
                (&raw mut s.ks).cast(),
            );
            let valid: bool = ks_ok
                && crate::f2::storage::part::prune::sift_f2_time_window(
                    (&raw const s.f).cast(),
                    o.preds,
                    o.npreds,
                    &raw mut s.tw,
                );
            let cols = (*(*o.store).schema).cols_ptr();
            crate::f2::storage::part::marks::sift_f2_key_plan(
                (&raw const s.f).cast(),
                cols.cast(),
                o.preds,
                o.npreds,
                (&raw mut s.ks).cast(),
                (&raw mut s.plan).cast(),
            );
            valid
        })
    }
}
pub(super) unsafe fn run_scan(
    options: &CSiftStoreScanOpts,
    sink: super::types_scan::BatchSink,
) -> Result<(), SiftError> {
    let arg = sink.argument;
    let sink = sink.function.map_or(ptr::null(), |emit| emit as *const c_void);
    let options = ptr::from_ref(options);
    unsafe {
        pg_try(move || {
            let o = &*options;
            if !o.bridge.is_null() {
                (crate::host::bindings().agg.sift_f2_scan_set_bridge)(
                    o.scan.cast(),
                    o.bridge.cast(),
                    o.bridge_seen,
                    o.bridge_skipped,
                );
            }
            if o.nskip_gens > 0 {
                (crate::host::bindings().agg.sift_f2_scan_skip_parts)(o.scan.cast(), o.skip_gens, o.nskip_gens);
            }
            if o.emit_maybe {
                (crate::host::bindings().agg.sift_f2_scan_sink_maybe)(o.scan.cast(), sink, arg, o.leaves, o.nleaves);
            } else {
                (crate::host::bindings().agg.sift_f2_scan_sink)(o.scan.cast(), sink, arg, o.leaves, o.nleaves);
            }
        })
    }
}
pub(super) unsafe fn parallel_entry(
    reference: &CParPartRefFull,
    tail: &mut CSiftPartTailView,
    delta: *mut c_void,
    entry: &mut CSiftPartitionEntry,
    offset: u64,
) -> Result<(), SiftError> {
    let (reference, tail, entry) = (ptr::from_ref(reference), ptr::from_mut(tail), ptr::from_mut(entry));
    unsafe {
        pg_try(move || {
            let r = &*reference;
            let tail_backed = (r.entry_flags & SIFT_PARTENTRY_TAIL_BACKED) != 0;
            let tv = tail;
            *tv = sift_pg_base::zero::FromZeros::new_zeroed();
            (*tv).tail_blk = if tail_backed { r.pend_del_blk } else { PG_INVALID_BLOCK };
            (*tv).l0_head = r.l0_head;
            (*tv).pd_head = r.pd_head;
            (*tv).col_delta = ptr::read((&raw const r.col_delta).cast());
            (*tv).tail_backed = tail_backed;
            (*tv).has_col_delta = (r.entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
            if !delta.is_null() {
                crate::host::sift_par_cdview_attach(delta.cast(), offset as u32, tv.cast());
            }
            let e = entry;
            *e = sift_pg_base::zero::FromZeros::new_zeroed();
            (*e).part_id = r.part_id;
            (*e).l0_slab_blk = r.l0_slab_blk;
            (*e).pend_del_blk = r.pend_del_blk;
            (*e).flags = r.entry_flags;
            (*e).manifest_gen = r.manifest_gen;
            (*e).manifest_blk = r.manifest_blk;
            (*e).key_lo = r.key_lo;
        })
    }
}
pub(super) unsafe fn offer_granule(
    options: &CSiftStoreScanOpts,
    offer: &crate::f2::storage::build::scan::types::CSiftF2GranOffer,
) -> Result<bool, SiftError> {
    let (sink, arg) = (options.gran_sink, options.gran_arg);
    let offer = ptr::from_ref(offer).cast();
    unsafe {
        pg_try(move || {
            let f: unsafe extern "C" fn(*mut c_void, *const c_void) -> bool = *(&raw const sink).cast();
            f(arg, offer)
        })
    }
}
pub(super) unsafe fn finish_sink(sink: super::types_scan::Flush) -> Result<(), SiftError> {
    let finish = sift_pg_base::guard::require_cb(sink.function, "scan flush")?;
    pg_try(move || unsafe { finish(sink.argument) })
}
pub(super) unsafe fn row_mask(
    mask: &CSiftScanRowMask,
    generation: u64,
    granule: u64,
) -> Result<*mut c_void, SiftError> {
    let mask = ptr::from_ref(mask);
    unsafe {
        pg_try(move || {
            let rm = &*mask;
            (rm.rows)(rm.arg, generation, granule as u32).cast_mut().cast()
        })
    }
}
pub(super) unsafe fn offer_dicts(
    scan: &CSiftStoreScan,
    desc: &CSiftPartDesc,
    dicts: &[super::types::CSiftGranuleDict],
) -> Result<bool, SiftError> {
    let (sink, arg) = (unsafe { (*scan.o).part_dict_sink }, scan.sink.argument);
    let (desc, dicts) = (ptr::from_ref(desc).cast(), dicts.as_ptr().cast());
    unsafe {
        pg_try(move || {
            let f: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void) -> bool = *(&raw const sink).cast();
            f(arg, desc, dicts)
        })
    }
}
pub(super) unsafe fn read_delta(
    reader: super::types_scan::DeltaReader,
    cx: McxtRef<'_>,
    offset: u64,
) -> Result<*mut c_void, SiftError> {
    let cx = cx.as_ptr();
    let read = sift_pg_base::guard::require_cb(reader.function, "column delta reader")?;
    pg_try(move || unsafe { read(reader.argument, offset as u32, cx.cast()) })
}
pub(super) unsafe fn lookup_index(
    lookup: super::types_scan::PendingLookup,
) -> Result<*mut sift_abi::HostPendingIndex, SiftError> {
    unsafe {
        sift_f2st_phase_visit(1);
        let Some(fn_ptr) = lookup.function else { return Ok(ptr::null_mut()) };
        let px = pg_alloc0(ptr::null_mut(), size_of::<CSiftPendDelIndex>())?.cast::<CSiftPendDelIndex>();

        (*px).lookup = Some(fn_ptr);
        (*px).arg = lookup.argument;
        (*px).tid_max = u64::MAX;
        (*px).blk_bloom = u64::MAX;
        Ok(px.cast())
    }
}
pub(super) unsafe fn stage_dead(rel: &HostRel, snap: &HostSnap) -> Result<(*mut u64, c_int), SiftError> {
    let snap = snap.as_ptr();
    unsafe {
        pg_try(move || {
            let mut count: c_int = 0;
            super::types::sift_store_count_scan(rel.as_ptr());
            let dead = crate::f2::storage::l0::ops::stage::api::sift_stage_dead(rel.as_ptr(), snap, &mut count);
            (dead, count)
        })
    }
}
pub(super) unsafe fn release_indexes(
    list: Option<&sift_abi::PgList>,
    staged: Option<&CSiftPendDelIndex>,
) -> Result<(), SiftError> {
    unsafe {
        let items = super::pg::pg_list_ptrs::<c_void>(list)?;
        if items.is_empty() {
            return Ok(());
        }
        let n = items.len();
        let ptrs = items.as_ptr();
        let staged = staged.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut().cast());
        pg_try(move || {
            for i in 0..n {
                crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_release((*ptrs.add(i)).cast(), staged);
            }
        })
    }
}
pub(super) unsafe fn prefetch_window(part: &mut CSiftStorePart, start: u32) -> Result<(), SiftError> {
    let part = ptr::from_mut(part).cast();
    unsafe { pg_try(move || (crate::host::bindings().agg.sift_store_prefetch_window)(part, start)) }
}
pub(super) unsafe fn prefetch_morsel(part: &mut CSiftStorePart, start: u32, end: u32) -> Result<(), SiftError> {
    let part = ptr::from_mut(part).cast();
    unsafe { pg_try(move || (crate::host::bindings().agg.sift_store_prefetch_morsel)(part, start, end)) }
}
pub(super) unsafe fn prefetch_advance(part: &mut CSiftStorePart, start: u32) -> Result<(), SiftError> {
    let part = ptr::from_mut(part).cast();
    unsafe { pg_try(move || (crate::host::bindings().agg.sift_store_prefetch_advance)(part, start)) }
}
pub(super) unsafe fn prefetch_close(part: &mut CSiftStorePart) -> Result<(), SiftError> {
    let part = ptr::from_mut(part).cast();
    unsafe { pg_try(move || (crate::host::bindings().agg.sift_store_prefetch_close)(part)) }
}
pub(super) unsafe fn prefetch_offered(read: &mut CSiftPartRead, granule: u32) -> Result<(bool, bool), SiftError> {
    let read = ptr::from_mut(read).cast();
    unsafe {
        pg_try(move || {
            let mut hit: bool = false;
            let offered: bool = (crate::host::bindings().agg.sift_store_prefetch_was_offered)(read, granule, &mut hit);
            (offered, hit)
        })
    }
}
pub(super) unsafe fn granule_spans(
    rel: &HostRel,
    part: &CSiftPart,
    format: &CSiftF2Rel,
    keys: &[u8],
    plan: &CSiftKeyPlan,
    spans: &mut CSiftF2Spans,
    context: McxtRef<'_>,
) -> Result<c_int, SiftError> {
    let (part, format, keys, plan, spans, context) = (
        ptr::from_ref(part).cast_mut(),
        ptr::from_ref(format).cast_mut().cast(),
        keys.as_ptr().cast_mut().cast(),
        ptr::from_ref(plan).cast_mut().cast(),
        ptr::from_mut(spans).cast(),
        context.as_ptr(),
    );
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::prune::sift_f2_granule_spans(
                rel.as_ptr(),
                part,
                format,
                keys,
                plan,
                spans,
                context,
            )
        })
    }
}
pub(super) unsafe fn append<T>(
    list: Option<PgRef<'_, sift_abi::PgList>>,
    item: Option<PgRef<'_, T>>,
) -> Result<*mut sift_abi::PgList, SiftError> {
    unsafe {
        pg_try(move || {
            super::types::lappend(
                list.map_or(ptr::null_mut(), PgRef::as_ptr),
                item.map_or(ptr::null_mut(), PgRef::as_ptr).cast(),
            )
        })
    }
}
pub(super) unsafe fn sort(list: &mut sift_abi::PgList) -> Result<(), SiftError> {
    let list = ptr::from_mut(list);
    unsafe { pg_try(move || super::types::sift_store_sort(list)) }
}
