use super::op_dispatch::{
    CSiftF2PinSlot, CSiftPendDelIndex, pin_slot_attach, pin_slot_detach, sift_f2st_phase_visit,
};
use super::types::{
    PG_INVALID_BLOCK, SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_TAIL_BACKED, pg_alloc0,
};
use super::types_scan::{CSiftStoreScan, CSiftStoreScanOpts};
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::compact::runner::pg_try::{part_has_col_delta, pg_try};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{
    SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT,
    SIFT_COL_CMP_ICONTAINS, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
    SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL, SIFT_COL_CMP_PREFIX,
    SIFT_COL_CMP_SUFFIX,
};
use sift_host::SiftError;
use sift_pg_base::abi::agg_types::CSiftScanRowMask;
use sift_pg_base::zero::FromZeros;
/// Full mirror of `SiftParPartRef` (`src/core/f2/ffi.h`, 456 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
struct CParPartRefFull {
    _hdr: [u8; 16],
    _desc: [u8; 312],
    part_id: u64,
    manifest_gen: u64,
    manifest_ver: u64,
    col_delta: [u64; 4],
    l0_slab_blk: u32,
    pend_del_blk: u32,
    g_base: u32,
    entry_flags: u32,
    manifest_blk: u32,
    l0_head: u32,
    pd_head: u32,
    key_lo: [u8; 40],
    cd_view_off: u32,
}
const _: () = assert!(size_of::<CParPartRefFull>() == 456);
use crate::f2::storage::root::stor::gbuf::sift_f2_gbuf_open_sliced;
use crate::host::{
    sift_f2_scan_sink, sift_f2_scan_sink_maybe, sift_store_prefetch_advance,
    sift_store_prefetch_close, sift_store_prefetch_morsel, sift_store_prefetch_window,
};
#[inline]
unsafe fn sift_col_delta_view_tail(view: *const c_void, entry: *const c_void) -> *const c_void {
    unsafe { crate::host::sift_col_delta_view_tail(view.cast(), entry.cast()).cast() }
}
#[inline]
unsafe fn sift_col_delta_patch_widened(
    gb: *const c_void,
    attnum: i16,
    scale: u8,
    isnull: *mut bool,
    s: *mut *const c_char,
    slen: *mut u32,
) {
    unsafe {
        crate::host::sift_col_delta_patch_widened(gb.cast(), attnum, scale, isnull, s, slen);
    }
}
#[inline]
pub unsafe fn list_free(list: *mut sift_abi::PgList) {
    unsafe { crate::f2::storage::compact::runner::f2cv_vac_op::list_free(list) };
}
#[inline]
pub(crate) fn colop_prior(op: c_int, unit: f64, null_pass: f64) -> (f64, f64) {
    let op_u = op as u32;
    if op_u == SIFT_COL_CMP_ISNULL {
        return (null_pass, 0.1);
    }
    if op_u == SIFT_COL_CMP_NOTNULL {
        return (1.0 - null_pass, 0.1);
    }
    if op_u == SIFT_COL_CMP_CONTAINS
        || op_u == SIFT_COL_CMP_ICONTAINS
        || op_u == SIFT_COL_CMP_SUFFIX
    {
        return (0.2, 15.0);
    }
    let pass = match op_u {
        x if x == SIFT_COL_CMP_EQ => 0.1,
        x if x == SIFT_COL_CMP_IN || x == SIFT_COL_CMP_PREFIX => 0.2,
        x if x == SIFT_COL_CMP_LT
            || x == SIFT_COL_CMP_LE
            || x == SIFT_COL_CMP_GT
            || x == SIFT_COL_CMP_GE =>
        {
            0.5
        }
        x if x == SIFT_COL_CMP_NE || x == SIFT_COL_CMP_NOTIN => 0.9,
        _ => 0.5,
    };
    (pass, unit)
}
#[inline]
pub(crate) fn skip_kind_is_bloom(sk: c_int) -> bool {
    sk == 4 || sk == 5
}
/// Mirror of `SiftPartReadPage` (`src/col/f2/meta.h`, 8208 bytes).
#[repr(C)]
struct CSiftPartReadPage {
    part: *const sift_pg_col::host::types::CSiftPart,
    block: u32,
    data: [u8; 8192],
}
const _: () = assert!(size_of::<CSiftPartReadPage>() == 8208);
pub(super) fn visible_row(
    vis: *mut c_void,
    buffer: *mut c_void,
    pending: *mut sift_abi::HostPendingIndex,
    row: u64,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || crate::host::sift_tbl_f2_vis_row(vis, buffer, row as u16, pending.cast()))
    }
}
pub(super) fn visible_granule(
    vis: *mut c_void,
    buffer: *mut c_void,
    dst: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let _ = crate::host::sift_tbl_f2_vis_granule(vis, buffer, ptr::null(), dst.cast());
        })
    }
}
pub(super) fn pending_index(
    rel: *mut sift_abi::HostRel,
    snapshot: *mut sift_abi::HostSnap,
    staged: *mut sift_abi::HostPendingIndex,
    part_id: u64,
    head: u64,
    table: bool,
) -> Result<*mut sift_abi::HostPendingIndex, SiftError> {
    unsafe {
        pg_try(move || {
            if table {
                crate::host::sift_tbl_f2_pending_index_head(rel, part_id, head as u32, snapshot)
                    .cast()
            } else {
                crate::f2::storage::root::entry::sift_f2_pending_index_head(
                    rel,
                    part_id,
                    head as u32,
                    snapshot,
                    staged,
                )
                .cast()
            }
        })
    }
}
pub(super) fn release_pending(
    index: *mut sift_abi::HostPendingIndex,
    parent: *mut sift_abi::HostPendingIndex,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_release(
                index.cast(),
                parent.cast(),
            );
        })
    }
}
pub(super) fn staged_index(
    tids: *mut c_void,
    count: c_int,
) -> Result<*mut sift_abi::HostPendingIndex, SiftError> {
    unsafe {
        pg_try(move || crate::f2::storage::root::entry::sift_f2_staged_index(tids.cast(), count))
    }
}
pub(super) fn begin_visibility(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    vis: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::host::sift_tbl_f2_predicate_scan(rel, snap);
            crate::host::sift_tbl_f2_vis_begin(vis, rel, snap);
        })
    }
}
pub(super) fn probe_tid(bridge: *mut c_void, tid: u64) -> Result<(c_int, f64), SiftError> {
    unsafe {
        pg_try(move || {
            let mut sc: f32 = 0.0;
            let status: c_int = sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_probe_tid(
                bridge.cast(),
                tid,
                &mut sc,
            ) as i32;
            let score: f64 = f64::from(sc);
            (status, score)
        })
    }
}
pub(super) fn bridge_matches(
    bridge: *mut c_void,
    lo: u64,
    hi: u64,
    bloom: u64,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_granule_may_match(
                bridge.cast(),
                lo,
                hi,
                bloom,
            )
        })
    }
}
pub(super) fn router_wants(
    router: *mut c_void,
    generation: u64,
    granule: u64,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::cube::scope::sift_scope_router_wants(
                router.cast(),
                generation,
                granule as u32,
            )
        })
    }
}
pub(super) struct TakePinArgs {
    pub(super) window: *mut c_void,
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) schema: *mut c_void,
    pub(super) entry: *mut c_void,
    pub(super) pin: *mut c_void,
    pub(super) replay: *mut c_void,
    pub(super) granule: u64,
    pub(super) eligible: bool,
    pub(super) scan_arg: *mut c_void,
}
pub(super) fn take_pin(
    TakePinArgs {
        window,
        rel,
        schema,
        entry,
        pin,
        replay,
        granule,
        eligible,
        scan_arg,
    }: TakePinArgs,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::scan::pin_win::sift_pin_win_take_table(
                window.cast(),
                rel,
                schema,
                entry,
                pin.cast(),
                granule as u32,
                eligible,
                replay,
                scan_arg,
            )
        })
    }
}
pub(super) fn pin_predicates(
    window: *mut c_void,
    schema: *mut c_void,
    preds: *mut c_void,
    count: c_int,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::scan::pin_win::sift_pin_win_table_preds(
                window.cast(),
                schema,
                preds,
                count,
            );
        })
    }
}
pub(super) fn open_buffer(
    rel: *mut sift_abi::HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    pin: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
    granule: u64,
) -> Result<*mut c_void, SiftError> {
    unsafe { pg_try(move || sift_f2_gbuf_open_sliced(rel, store, pin, granule as u32, cx)) }
}
pub(super) fn unref_buffer(buffer: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref(buffer);
        })
    }
}
pub(super) fn decode_buffer(
    buffer: *mut c_void,
    phys: c_int,
    kind: c_int,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_decode(buffer, phys, kind);
        })
    }
}
pub(super) fn begin_delta(
    rel: *mut sift_abi::HostRel,
    vis: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || crate::host::sift_col_delta_scan_begin(rel.cast(), vis, cx, false).cast())
    }
}
pub(super) fn delta_granule(
    delta: *mut c_void,
    entry: *mut c_void,
    pin: *mut c_void,
    granule: u64,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            crate::host::sift_col_delta_scan_granule(delta.cast(), entry, pin, granule as u32)
                .cast_mut()
        })
    }
}
pub(super) fn attach_delta(
    delta: *mut c_void,
    entry: *mut c_void,
    buffer: *mut c_void,
) -> Result<(), SiftError> {
    unsafe { pg_try(move || crate::host::sift_col_delta_scan_attach(delta.cast(), entry, buffer)) }
}
pub(super) fn delta_tail(view: *mut c_void, entry: *mut c_void) -> Result<*mut c_void, SiftError> {
    unsafe { pg_try(move || sift_col_delta_view_tail(view, entry).cast_mut()) }
}
pub(super) fn patch_widened(
    buffer: *mut c_void,
    nulls: *mut c_void,
    strings: *mut c_void,
    lengths: *mut c_void,
    attno: c_int,
    scale: c_int,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            sift_col_delta_patch_widened(
                buffer,
                attno as i16,
                scale as u8,
                nulls.cast(),
                strings.cast(),
                lengths.cast(),
            );
        })
    }
}
pub(super) struct PatchGranuleArgs {
    pub(super) patch: *mut c_void,
    pub(super) parents: *mut c_void,
    pub(super) attrs: *mut c_void,
    pub(super) views: *mut c_void,
    pub(super) cx: *mut sift_abi::HostMemCtx,
    pub(super) load: *mut c_void,
    pub(super) ncols: c_int,
    pub(super) nrows: c_int,
    pub(super) callback_arg: *mut c_void,
}
pub(super) fn patch_granule(
    PatchGranuleArgs {
        patch,
        parents,
        attrs,
        views,
        cx,
        load,
        ncols,
        nrows,
        callback_arg,
    }: PatchGranuleArgs,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::manifest::fm_entry::sift_cdi_patch_granule_att(
                crate::f2::manifest::fm_entry::SiftCdiPatchGranuleAttArgs {
                    gm: patch.cast(),
                    ncols,
                    parent: parents.cast(),
                    leaf_attno: attrs.cast(),
                    views: views.cast(),
                    tids: ptr::null_mut(),
                    n: nrows,
                    cx,
                    load_leaves: load,
                    load_ctx: callback_arg,
                },
            );
        })
    }
}
pub(super) fn has_delta(
    rel: *mut sift_abi::HostRel,
    entry: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe { pg_try(move || part_has_col_delta(rel, entry.cast())) }
}
pub(super) fn matching_view(
    rel: *mut sift_abi::HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    callback: *mut c_void,
    arg: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::scan::slab_view::sift_f2_view_matching(
                rel, store, callback, arg, cx,
            )
            .cast_mut()
            .cast()
        })
    }
}
pub(super) fn init_scan(scan: *mut c_void) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let s = &mut *scan.cast::<CSiftStoreScan>();
            let o = &*s.o;
            s.f = crate::f2::storage::part::marks::sift_f2_store_rel(o.store.cast());
            s.psets = crate::host::sift_f2_pred_sets_new(s.cx, o.npreds).cast();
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
            let cols = (*(*o.store).schema).cols;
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
pub(super) fn run_scan(
    options: *mut c_void,
    sink: *mut c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let o = &*options.cast::<CSiftStoreScanOpts>();
            if !o.bridge.is_null() {
                crate::host::sift_f2_scan_set_bridge(
                    o.scan,
                    o.bridge.cast(),
                    o.bridge_seen,
                    o.bridge_skipped,
                );
            }
            if o.nskip_gens > 0 {
                crate::host::sift_f2_scan_skip_parts(o.scan, o.skip_gens, o.nskip_gens);
            }
            if o.emit_maybe {
                sift_f2_scan_sink_maybe(o.scan.cast(), sink, arg, o.leaves, o.nleaves);
            } else {
                sift_f2_scan_sink(o.scan.cast(), sink, arg, o.leaves, o.nleaves);
            }
        })
    }
}
pub(super) fn parallel_entry(
    reference: *mut c_void,
    tail: *mut c_void,
    delta: *mut c_void,
    entry: *mut c_void,
    offset: u64,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let r = &*reference.cast::<CParPartRefFull>();
            let tail_backed = (r.entry_flags & SIFT_PARTENTRY_TAIL_BACKED) != 0;
            let tv = tail.cast::<crate::f2::storage::abi::structs::CSiftPartTailView>();
            *tv = FromZeros::new_zeroed();
            (*tv).tail_blk = if tail_backed {
                r.pend_del_blk
            } else {
                PG_INVALID_BLOCK
            };
            (*tv).l0_head = r.l0_head;
            (*tv).pd_head = r.pd_head;
            (*tv).col_delta = ptr::read((&raw const r.col_delta).cast());
            (*tv).tail_backed = tail_backed;
            (*tv).has_col_delta = (r.entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
            if !delta.is_null() {
                crate::host::sift_par_cdview_attach(delta, offset as u32, tv.cast());
            }
            let e = entry.cast::<CSiftPartitionEntry>();
            *e = FromZeros::new_zeroed();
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
pub(super) fn invoke_sink(
    sink: *mut c_void,
    arg: *mut c_void,
    batch: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let f: unsafe extern "C" fn(*mut c_void, *const c_void) = *(&raw const sink).cast();
            f(arg, batch);
        })
    }
}
pub(super) fn offer_granule(
    sink: *mut c_void,
    arg: *mut c_void,
    offer: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let f: unsafe extern "C" fn(*mut c_void, *const c_void) -> bool =
                *(&raw const sink).cast();
            let accepted: bool = f(arg, offer);
            accepted
        })
    }
}
pub(super) fn finish_sink(sink: *mut c_void, arg: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let f: unsafe extern "C" fn(*mut c_void) = *(&raw const sink).cast();
            f(arg);
        })
    }
}
pub(super) fn row_mask(
    mask: *mut c_void,
    generation: u64,
    granule: u64,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            let rm = &*mask.cast::<CSiftScanRowMask>();
            let rows: *mut c_void = (rm.rows)(rm.arg, generation, granule as u32)
                .cast_mut()
                .cast();
            rows
        })
    }
}
pub(super) fn offer_dicts(
    sink: *mut c_void,
    arg: *mut c_void,
    desc: *mut c_void,
    dicts: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let f: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void) -> bool =
                *(&raw const sink).cast();
            let accepted: bool = f(arg, desc, dicts);
            accepted
        })
    }
}
pub(super) fn read_delta(
    read: *mut c_void,
    arg: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
    offset: u64,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            let f: unsafe extern "C" fn(*mut c_void, u32, *mut c_void) -> *mut c_void =
                *(&raw const read).cast();
            let view: *mut c_void = f(arg, offset as u32, cx.cast());
            view
        })
    }
}
pub(super) fn lookup_index(
    lookup: *mut c_void,
    arg: *mut c_void,
) -> Result<*mut sift_abi::HostPendingIndex, SiftError> {
    unsafe {
        sift_f2st_phase_visit(1);
        if lookup.is_null() {
            return Ok(ptr::null_mut());
        }
        let px =
            pg_alloc0(ptr::null_mut(), size_of::<CSiftPendDelIndex>())?.cast::<CSiftPendDelIndex>();
        {
            let fn_ptr: unsafe extern "C" fn(*mut c_void, u64) -> bool =
                *(&raw const lookup).cast();
            (*px).lookup = Some(fn_ptr);
            (*px).arg = arg;
            (*px).tid_max = u64::MAX;
            (*px).blk_bloom = u64::MAX;
        }
        let index: *mut sift_abi::HostRel = px.cast();
        Ok(index.cast())
    }
}
pub(super) fn stage_dead(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
) -> Result<(*mut c_void, c_int), SiftError> {
    unsafe {
        pg_try(move || {
            let mut count: c_int = 0;
            super::types::sift_store_count_scan(rel);
            let dead: *mut c_void =
                crate::f2::storage::l0::ops::stage::api::sift_stage_dead(rel, snap, &mut count)
                    .cast();
            (dead, count)
        })
    }
}
pub(super) fn attach_slot(pin: *mut c_void, slot: *mut CSiftF2PinSlot, dst: *mut c_void) {
    unsafe { pin_slot_attach(pin.cast(), slot, dst.cast()) };
}
pub(super) fn detach_slot(slot: *mut CSiftF2PinSlot) {
    unsafe { pin_slot_detach(slot) };
}
pub(super) fn init_read_page(
    part_ptr: *mut sift_pg_col::host::types::CSiftPart,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<(), SiftError> {
    let rp = pg_alloc0(cx, size_of::<CSiftPartReadPage>())?;
    unsafe {
        let part = &mut *part_ptr;
        part.read_page = rp;
        part.read_page_mask = 0;
    }
    Ok(())
}
pub(super) fn release_indexes(
    list: *mut sift_abi::PgList,
    staged: *mut sift_abi::HostPendingIndex,
) -> Result<(), SiftError> {
    let items = super::op_spec::pg_list_ptrs(list)?;
    if items.is_empty() {
        return Ok(());
    }
    let n = items.len();
    let parent = staged;
    let ptrs = items.as_ptr();
    unsafe {
        pg_try(move || {
            for i in 0..n {
                crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_release(
                    (*ptrs.add(i)).cast(),
                    parent.cast(),
                );
            }
        })
    }
}
pub(super) fn prefetch_window(
    part: *mut sift_pg_col::host::types::CSiftPart,
    start: u32,
) -> Result<(), SiftError> {
    unsafe { pg_try(move || sift_store_prefetch_window(part.cast(), start)) }
}
pub(super) fn prefetch_morsel(
    part: *mut sift_pg_col::host::types::CSiftPart,
    start: u32,
    end: u32,
) -> Result<(), SiftError> {
    unsafe { pg_try(move || sift_store_prefetch_morsel(part.cast(), start, end)) }
}
pub(super) fn prefetch_advance(
    part: *mut sift_pg_col::host::types::CSiftPart,
    start: u32,
) -> Result<(), SiftError> {
    unsafe { pg_try(move || sift_store_prefetch_advance(part.cast(), start)) }
}
pub(super) fn prefetch_close(
    part: *mut sift_pg_col::host::types::CSiftPart,
) -> Result<(), SiftError> {
    unsafe { pg_try(move || sift_store_prefetch_close(part.cast())) }
}
pub(super) fn prefetch_offered(
    part: *mut sift_pg_col::host::types::CSiftPart,
    granule: u32,
) -> Result<(bool, bool), SiftError> {
    unsafe {
        pg_try(move || {
            let mut hit: bool = false;
            let offered: bool =
                crate::host::sift_store_prefetch_was_offered(part.cast(), granule, &mut hit);
            (offered, hit)
        })
    }
}
pub(super) fn granule_spans(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    format: *mut c_void,
    keys: *mut c_void,
    plan: *mut c_void,
    spans: *mut c_void,
    context: *mut c_void,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::prune::sift_f2_granule_spans(
                rel,
                part,
                format,
                keys.cast(),
                plan,
                spans.cast(),
                context.cast(),
            )
        })
    }
}
pub(super) fn append(
    list: *mut sift_abi::PgList,
    item: *mut sift_abi::HostPendingIndex,
) -> Result<*mut sift_abi::PgList, SiftError> {
    unsafe { pg_try(move || super::types::sift_store_append(list, item)) }
}
pub(super) fn sort(list: *mut sift_abi::PgList) -> Result<(), SiftError> {
    unsafe { pg_try(move || super::types::sift_store_sort(list)) }
}
