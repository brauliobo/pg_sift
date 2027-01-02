use super::op_dispatch::{cmap_direct_col as sift_cmap_direct_col, pred_nleaves as sift_f2_pred_nleaves};
use super::scan_filter::{
    store_filter_compile, store_filter_part_init, store_partition_dirty_impl, store_partition_in_window_impl,
};
pub(crate) use super::scan_part::store_part_phys_impl;
use super::scan_part::{
    INDEX_VIS, TABLE_VIS, dlist_foreach_parts, granule_load, part_close, part_new, part_open_pin, part_read_begin,
    part_release_granule, part_release_pin, pending_index, scan_pins_gone_cb, store_granule_answered_impl,
    store_part_next_impl, tid_excludes,
};
use super::scan_rows::granule_batch;
use super::scan_views::store_scan_init_phys;
use super::types::{
    CMemCtxCallback, CMorselPart, CPlanSnapshot, CSiftF2ColMap, CSiftParPartRef, CSiftStorePart, CSiftStoreScan,
    CSiftStoreScanOpts, SIFT_COLK_GROUP, SIFT_ERRCTX_BYTES, SIFT_F2_HOST_TABLE, SIFT_KEY_PLAN_EMPTY,
    SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1, SIFT_PARTENTRY_HAS_COL_DELTA, cd_att_bit, pg_check_interrupts,
    pg_free, pin_gdir, run_store,
};
use super::types_scan::PendingLookup;
use crate::f2::manifest::mf::io::CSiftSourcePage;
use crate::f2::manifest::mf::rt_parts::{sift_source_begin, source_next_inner};
use crate::f2::storage::abi::base::CColPred;
use crate::f2::storage::abi::structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::types::CScanBatchView;
use crate::f2::storage::l0::zone_verdict::{ZoneVerdict, sift_f2_zone_verdict};
use crate::f2::storage::part::prune::sift_f2_part_overlaps;
use crate::host::CSiftStoreTimeWindow;
use crate::host::{sift_col_delta_scan_set_attnums, sift_col_delta_scan_set_tail, sift_col_delta_scan_set_view};
use crate::storage::store::pg::{
    pg_errctx_pop, pg_errctx_push, pg_exc_blocks_pred, pg_list_ptrs, pg_pin_ensure_read_page, pg_pin_exc,
    pg_pin_open_and_attach, pg_pin_zones,
};
use core::ffi::c_int;

use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgMemCtx};
use sift_pg_base::zero::FromZeros;
fn scan_view<'a>(s: &'a mut CSiftStoreScan) -> Result<&'a CPlanSnapshot, SiftError> {
    unsafe {
        let (o, cx, mut view) = (&*s.o, s.cx, s.view);
        if view.is_null() {
            view = if !o.plan.is_null() {
                o.plan
            } else {
                super::op_dispatch_scan::matching_view(&*o.rel, &*s.store, &s.ks, &*cx)?.as_ptr()
            };
        }
        view = ptr::from_ref(super::op_dispatch::hydrate_plan(&*o.rel, &*view, cx.as_ref())?);
        s.view = view;
        sift_col_delta_scan_set_view(s.delta.cast(), view.cast());
        Ok(&*view)
    }
}
fn run_add_partition(s: &mut CSiftStoreScan, idx: c_int, whole: bool) -> Result<(), SiftError> {
    unsafe {
        let v = &*s.view;
        let i = idx as usize;
        let e = &v.partitions()[i];
        let tv = &v.tails()[i];
        let mut dirty = [false; 2];
        store_partition_dirty_impl(tv, &mut dirty);
        if s.source.ordinal == 0 && !store_partition_in_window_impl(s, tv, e, &dirty) {
            return Ok(());
        }
        let s = ptr::from_mut(s);
        let rel = &*(*(*s).o).rel;
        let entry: &sift_f2_manifest::SiftPartitionEntry = &*ptr::from_ref(e).cast();
        if (*s).source.ordinal == 0 {
            let px = pending_index(&*s, e.part_id, tv.pd_head)?;
            (*s).pxs = super::op_dispatch_scan::append(PgRef::from_raw((*s).pxs), px)?.as_ptr();
            (*s).pending = px.as_ptr();
            if !whole && v.cached_parts(i).is_none() {
                sift_source_begin(&mut (*s).source, entry);
            }
        }
        let px = (*s).pending;
        let add = move |d: &CSiftPartDesc| {
            if store_part_wanted_impl(&*s, tv.has_col_delta, d, &dirty)? {
                let scan = PgRef::from_raw(s).ok_or_else(|| SiftError::invariant("missing partition scan"))?;
                let p = part_new(&scan, e, d, PgRef::from_raw(px))?;
                (*s).run = super::op_dispatch_scan::append(PgRef::from_raw((*s).run), Some(p))?.as_ptr();
            }
            Ok(core::ops::ControlFlow::Continue::<()>(()))
        };
        if whole {
            let _ = v.try_visit_parts(rel, i, add)?;
        } else if let Some(parts) = v.cached_parts(i) {
            let start = (*s).source.ordinal as usize;
            let end = (start + sift_f2_manifest::batch::SIFT_SOURCE_PAGE_PARTS).min(parts.len());
            for d in &parts[start..end] {
                let _ = add(d)?;
            }
            (*s).source.ordinal = if end == parts.len() { 0 } else { end as u32 };
        } else {
            let mut page = CSiftSourcePage::new_zeroed();
            if source_next_inner(rel, entry, &mut (*s).source, &mut page)? {
                for d in &page.parts[..page.n as usize] {
                    let _ = add(&*ptr::from_ref(d).cast())?;
                }
            } else {
                (*s).source.ordinal = 0;
            }
        }
        Ok(())
    }
}
fn store_part_wanted_impl(
    s: &CSiftStoreScan,
    has_cd: bool,
    d: &CSiftPartDesc,
    dirty: &[bool; 2],
) -> Result<bool, SiftError> {
    unsafe {
        super::op_dispatch::sift_f2st_phase_visit(2);
        let o = s.view().opts;
        if (crate::host::bindings().agg.sift_store_gen_skipped)(o.skip_gens, o.nskip_gens, d.part_gen)
            || !sift_f2_part_overlaps(core::ptr::from_ref(d).cast(), ptr::from_ref(&s.ks).cast())
            || tid_excludes(s, has_cd, d.tid_min, d.tid_max)
        {
            return Ok(false);
        }
        for k in 0..2 {
            let w = CSiftStoreTimeWindow { r#use: s.tw.ruse[k], lo: s.tw.lo[k], hi: s.tw.hi[k] };
            let flag = if k == 0 { SIFT_PART_FLAG_HAS_TIME0 as u16 } else { SIFT_PART_FLAG_HAS_TIME1 as u16 };
            if !(crate::host::bindings().agg.sift_store_time_may_hold)(
                &w,
                (d.flags & flag) != 0,
                d.time_min[k],
                d.time_max[k],
                dirty[k],
            ) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
fn store_scan_open_impl(oref: &CSiftStoreScanOpts) -> Result<PgRef<'_, CSiftStoreScan>, SiftError> {
    unsafe {
        let o = ptr::from_ref(oref);
        let (store, ncols, table) = {
            let st = &*oref.store;
            (oref.store, st.ncols.max(0) as usize, (*st.host).host_kind == SIFT_F2_HOST_TABLE)
        };
        let cx_guard = PgMemCtx::growing(McxtRef::from_raw(ptr::null_mut()), c"sift f2 store scan")?;
        let cx = cx_guard.mcxt().as_ptr();
        let s = sift_pg_base::pg::mem::alloc_typed_in::<CSiftStoreScan>(cx, 1, true)?;
        {
            (*s).o = o;
            (*s).store = store;
            (*s).cx = cx;
            (*s).cb = CMemCtxCallback { func: Some(scan_pins_gone_cb), arg: s.cast(), next: ptr::null_mut() };
            super::op_dispatch::register_reset(&*cx, &mut (*s).cb)?;
            (*s).vis = if table { &raw const TABLE_VIS } else { &raw const INDEX_VIS };
            (*s).want = sift_pg_base::pg::mem::alloc_typed_in::<u8>(cx, ncols.max(1), true)?.cast();
            (*s).out_want = sift_pg_base::pg::mem::alloc_typed_in::<u8>(cx, ncols.max(1), true)?.cast();
            (*s).pred_want = sift_pg_base::pg::mem::alloc_typed_in::<u8>(cx, ncols.max(1), true)?.cast();
            let leaves = crate::guard::opt_slice(oref.leaves, oref.nleaves.max(0) as usize);
            for &l in leaves {
                *(*s).out_want.add(l as usize) = true;
                *(*s).want.add(l as usize) = true;
            }
            let preds = crate::guard::opt_slice(oref.preds, oref.npreds.max(0) as usize);
            let cols = (*(*store).schema).cols();
            for pr in preds {
                let nl = sift_f2_pred_nleaves(cols, pr).max(0) as usize;
                let base = pr.col as usize;
                sift_pg_base::guard::opt_slice_mut((*s).pred_want.add(base), nl).fill(true);
                sift_pg_base::guard::opt_slice_mut((*s).want.add(base), nl).fill(true);
            }
        }
        store_filter_compile(&mut *s)?;
        (*s).check_cols = sift_pg_base::pg::mem::alloc_typed_in::<c_int>(cx, ncols.max(1), false)?.cast();
        if table {
            let cdefs = (*(*store).schema).cols();
            for (leaf, cd) in cdefs.iter().enumerate() {
                let is_nan = !oref.nan_leaves.is_null() && *oref.nan_leaves.add(leaf);
                if *(*s).want.add(leaf) && !is_nan && cd.parent < 0 && cd.kind != SIFT_COLK_GROUP {
                    let idx = (*s).ncheck as usize;
                    (*s).check_cols.add(idx).write(leaf as i32);
                    (*s).ncheck += 1;
                }
            }
        }
        let np = oref.npreds.max(1) as usize;
        (*s).offer_decided = sift_pg_base::pg::mem::alloc_typed_in::<u8>(cx, np, true)?.cast();
        (*s).offer_zones = sift_pg_base::pg::mem::alloc_typed_in::<usize>(cx, np, true)?.cast();
        (*s).offer_exceptions = sift_pg_base::pg::mem::alloc_typed_in::<u8>(cx, np, true)?.cast();
        let init_valid = cx_guard.mcxt().switch(|| super::op_dispatch_scan::init_scan(&mut *s))?;
        let possible = init_valid && (*s).plan.state != SIFT_KEY_PLAN_EMPTY;
        (*s).possible = possible;
        if !possible {
            cx_guard.into_raw();
            return Ok(PgRef::from_raw(s).ok_or_else(|| sift_host::SiftError::invariant("missing store handle"))?);
        }
        if table {
            super::op_dispatch_scan::begin_visibility(&*oref.rel, &*oref.snap, &mut (*s).tvis)?;
            let cd_delta = super::op_dispatch_scan::begin_delta(&*oref.rel, &mut (*s).tvis, &*cx)?;
            let mut bloom = 0u64;
            for leaf in 0..ncols {
                if *(*s).want.add(leaf) {
                    bloom |= cd_att_bit(*(*store).leaf_attno.add(leaf));
                }
            }
            (*s).delta = cd_delta.as_ptr().cast();
            sift_col_delta_scan_set_attnums(&mut *cd_delta.as_ptr().cast(), bloom);
            if let Some(pinwin) = oref.pinwin.cast::<sift_abi::handles::SiftPinWin>().as_ref() {
                let preds = crate::guard::opt_slice(oref.preds, oref.npreds.max(0) as usize);
                super::op_dispatch_scan::pin_predicates(pinwin, &*(*store).schema, preds)?;
            }
        } else {
            let tids = super::op_dispatch_scan::stage_dead(&*oref.rel, &*oref.snap, &*cx)?;
            let si_index = super::op_dispatch_scan::staged_index(&tids)?;
            (*s).staged_px = si_index.as_ptr().cast_const();
        }
        cx_guard.into_raw();
        Ok(PgRef::from_raw(s).ok_or_else(|| sift_host::SiftError::invariant("missing store handle"))?)
    }
}
fn morsel_part<'a>(s: &'a mut CSiftStoreScan, refp: &CSiftParPartRef) -> Result<PgRef<'a, CSiftStorePart>, SiftError> {
    let s = s;
    unsafe {
        let s_ptr = ptr::from_mut(s);
        let m = &mut *(*s_ptr).morsel;
        if !m.part.is_null()
            && !(*m.part).r.is_null()
            && (*(*m.part).d).part_gen == refp.desc.part_gen
            && m.e.part_id == refp.part_id
        {
            return Ok(PgRef::from_raw(m.part).ok_or_else(|| sift_host::SiftError::invariant("missing store handle"))?);
        }
        if !m.part.is_null() {
            part_release_pin(&mut *m.part);
        }
        if !m.have_px || m.e.part_id != refp.part_id {
            let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
            let mut pe: CSiftPartitionEntry = FromZeros::new_zeroed();
            let (cd_buf, cd_off) = if refp.cd_view_off != 0 {
                if !m.view.is_null() {
                    (m.view.cast_mut().cast(), refp.cd_view_off)
                } else if let Some(spool) = m.cdview {
                    if let Some(buf) = m.cdview_buf.take() {
                        pg_free(buf.as_ptr());
                    }
                    let buf =
                        crate::storage::root::scan::par_host::read_cdview(spool, refp.cd_view_off, &*(*s_ptr).cx)?;
                    m.cdview_buf = Some(buf);
                    (buf.as_ptr().cast(), 0)
                } else {
                    (ptr::null_mut(), 0)
                }
            } else {
                (ptr::null_mut(), 0)
            };
            super::op_dispatch_scan::parallel_entry(
                &*core::ptr::from_ref(refp).cast(),
                &mut tv,
                PgRef::from_raw(cd_buf),
                &mut pe,
                u64::from(cd_off),
            )?;
            super::op_dispatch_scan::release_pending(PgRef::from_raw(m.px), PgRef::from_raw((*s_ptr).staged_px))?;
            m.e = pe;
            let tv_val = tv;
            sift_col_delta_scan_set_tail(
                (*s_ptr).delta.cast(),
                (&raw const m.e).cast(),
                (&raw const tv_val).cast(),
                refp.manifest_ver,
            );
            m.px = pending_index(&*s_ptr, refp.part_id, refp.pd_head)?.as_ptr();
            m.have_px = true;
        }
        let desc = &*(&raw const refp.desc).cast::<CSiftPartDesc>();
        if m.part.is_null() {
            let scan = PgRef::from_raw(s_ptr).ok_or_else(|| SiftError::invariant("missing morsel scan"))?;
            m.part = part_new(&scan, &m.e, desc, PgRef::from_raw(m.px))?.as_ptr();
        } else {
            (*m.part).d.cast_mut().write(*desc);
        }
        (*m.part).px = m.px;
        (*m.part).has_col_delta = (m.e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
        part_read_begin(&mut *m.part)?;
        let (rel, store, has_gsink) = ((*(*s_ptr).o).rel, (*s_ptr).store, !(*(*s_ptr).o).gran_sink.is_null());
        let pin = pg_pin_open_and_attach(&mut *m.part, &*rel, &*store, &*(*m.part).d, m.e.part_id as u32)?.as_ptr();
        if has_gsink {
            pg_pin_ensure_read_page(&mut *pin)?;
        }
        store_scan_init_phys(&mut *m.part)?;
        if !store_filter_part_init(&mut *m.part)? {
            (*(*m.part).r).nspans = 0;
            (*(*m.part).r).part_pruned = true;
        }
        Ok(PgRef::from_raw(m.part).ok_or_else(|| sift_host::SiftError::invariant("missing store handle"))?)
    }
}
fn morsel_end(s: &mut CSiftStoreScan) -> Result<(), SiftError> {
    unsafe {
        let m = &mut *s.morsel;
        if let Some(part) = PgRef::from_raw(m.part) {
            part_close(&part);
        }
        let res = super::op_dispatch_scan::release_pending(PgRef::from_raw(m.px), PgRef::from_raw(s.staged_px));
        *(m as *mut CMorselPart) = sift_pg_base::zero::FromZeros::new_zeroed();
        res
    }
}
fn release_indexes(s: &mut CSiftStoreScan) -> Result<(), SiftError> {
    unsafe {
        if !s.pxs.is_null() {
            let pxs = s.pxs;
            s.pxs = ptr::null_mut();
            let r1 = super::op_dispatch_scan::release_indexes(
                pxs.as_ref(),
                s.staged_px.cast::<super::op_dispatch::CSiftPendDelIndex>().as_ref().map(|x| x),
            );
            let r2 =
                crate::f2::storage::compact::runner::pg_try::pg_try(move || super::op_dispatch_scan::list_free(pxs));
            r1.and(r2)?;
        }
        Ok(())
    }
}
fn drain_run(s: &mut CSiftStoreScan) -> Result<(), SiftError> {
    unsafe {
        dlist_foreach_parts(s, |p| part_close(&p));
        if !s.run.is_null() {
            let run = s.run;
            s.run = ptr::null_mut();
            crate::f2::storage::compact::runner::pg_try::pg_try(move || super::op_dispatch_scan::list_free(run))?;
        }
        Ok(())
    }
}
pub fn sift_store_part_wanted(s: &CSiftStoreScan, has_cd: bool, d: &CSiftPartDesc, dirty: &[bool; 2]) -> bool {
    run_store(None, false, || store_part_wanted_impl(s, has_cd, d, dirty))
}
pub extern "C" fn sift_f2_store_part_phys(
    store: &CSiftF2Store,
    map: Option<&CSiftF2ColMap>,
    cx: Option<&sift_abi::HostMemCtx>,
) -> *const i16 {
    run_store(None, ptr::null(), || {
        store_part_phys_impl(store, map, cx).map(|v| v.map_or(ptr::null(), |a| a.into_raw().cast()))
    })
}
pub extern "C" fn sift_store_granule_answered(p: &mut CSiftStorePart, g: u32) -> bool {
    run_store(None, false, || store_granule_answered_impl(p, g))
}
pub fn sift_f2_store_zones_exclude(
    rel: &sift_abi::HostRel,
    store: &CSiftF2Store,
    pin: &mut CSiftF2PartPin,
    pslice: &[CColPred],
    g: u32,
    mut psets: Option<&mut [sift_pg_table::types::CSiftPredSet]>,
) -> bool {
    unsafe {
        run_store(Some(rel), false, || {
            let map = pin.col_map.cast::<CSiftF2ColMap>().as_ref();
            let handle = ptr::from_mut(pin);
            let exc_slice = pg_pin_exc(rel, &mut *handle)?;
            let nrows = pin_gdir(pin, g).nrows;
            for (k, pr) in pslice.iter().enumerate() {
                let col = pr.col;
                let leaf = sift_cmap_direct_col(map.map(|m| m), col);
                if leaf < 0 {
                    continue;
                }
                let zbase = pg_pin_zones(rel, &mut *handle, leaf)?;
                if zbase.is_empty() {
                    continue;
                }
                let Some(cdef) = store
                    .schema
                    .as_ref()
                    .map(crate::f2::storage::abi::ColSchemaRef::from_ref)
                    .and_then(|sv| sv.col(col as usize))
                else {
                    continue;
                };
                let part = &*pin.part_ptr();
                let exc_blk = pg_exc_blocks_pred(rel, pin, part, Some(cdef), pr, exc_slice, g, leaf)?;
                let pset = psets.as_deref_mut().map_or(ptr::null_mut(), |sets| ptr::from_mut(&mut sets[k]).cast());
                let z = zbase.as_ptr().add(g as usize);
                let zv = sift_f2_zone_verdict(
                    ptr::from_ref(cdef).cast(),
                    (pr as *const CColPred).cast(),
                    z,
                    u32::from(nrows),
                    exc_blk,
                    pset,
                );
                if zv == ZoneVerdict::ZNone {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }
}
pub fn sift_f2_store_part_next(p: Option<PgRef<'_, CSiftStorePart>>, b: &mut CScanBatchView) -> bool {
    run_store(None, false, || {
        let p = p.ok_or_else(|| SiftError::invariant("missing scan part"))?;
        store_part_next_impl(&p, b, None)
    })
}
pub fn sift_f2_store_scan_next_run(scan: &mut CSiftStoreScan, ordered: bool) -> Option<PgRef<'_, sift_abi::PgList>> {
    unsafe {
        let s = ptr::from_mut(scan);
        run_store(None, None, || {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*s).cx);
            let res = (|| -> Result<Option<PgRef<'_, sift_abi::PgList>>, SiftError> {
                drain_run(&mut *s)?;
                let whole = ordered || !(*(*s).o).bound.is_null();
                while (*s).run.is_null() && (*s).possible {
                    if (*s).source.ordinal == 0 {
                        release_indexes(&mut *s)?;
                        let nparts = scan_view(&mut *s)?.npartitions() as c_int;
                        if (*s).next >= nparts {
                            break;
                        }
                    }
                    let first = (*s).next;
                    run_add_partition(&mut *s, first, whole)?;
                    if (*s).source.ordinal == 0 {
                        (*s).next += 1;
                    }
                    while ordered && (*s).next < (*(*s).view).npartitions() as c_int {
                        let nxt = (*s).next;
                        let same = {
                            let view = &*(*s).view;
                            let pts = view.partitions();
                            pts[first as usize].key_lo == pts[nxt as usize].key_lo
                        };
                        if !same {
                            break;
                        }
                        (*s).next += 1;
                        run_add_partition(&mut *s, nxt, true)?;
                    }
                    pg_check_interrupts()?;
                }
                Ok(PgRef::from_raw((*s).run))
            })();
            drop(_mcxt);
            res
        })
    }
}
pub fn sift_f2_store_scan_open(o: &CSiftStoreScanOpts) -> PgRef<'_, CSiftStoreScan> {
    crate::manifest::pg_io::pg_call_res(None, || store_scan_open_impl(o))
}
pub unsafe extern "C" fn sift_f2_store_scan_close(s: *mut CSiftStoreScan) {
    unsafe {
        run_store(None, (), || {
            let r1 = if !((*s).morsel.is_null()) { morsel_end(&mut *(s)) } else { Ok(()) };
            let r2 = drain_run(&mut *s);
            let r3 = release_indexes(&mut *s);
            let cx = (*s).cx;
            let r4 = super::op_dispatch::delete_context(cx);
            r1.and(r2).and(r3).and(r4)
        });
    }
}
pub type DictOffer<'a> = dyn Fn(&CSiftPartDesc, &[super::types::CSiftGranuleDict]) -> bool + 'a;
pub fn scan_table(
    oref: &CSiftStoreScanOpts,
    mut emit: impl FnMut(&crate::host::CF2Batch) -> Result<(), SiftError>,
    offer: Option<&DictOffer<'_>>,
    finish: impl FnOnce(),
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let scan = store_scan_open_impl(oref)?;
            let s = scan.as_ptr();
            let mut errctx = [0u8; SIFT_ERRCTX_BYTES];
            pg_errctx_push(&mut errctx, &*oref.rel)?;
            let res = (|| -> Result<(), SiftError> {
                let mut replay = super::scan_part::Replay { scan, emit: &mut emit, offer };
                let handle = PgRef::from_raw(ptr::from_mut(&mut replay));

                loop {
                    let Some(run) = sift_f2_store_scan_next_run(&mut *s, false) else { break };
                    let run = run.as_ptr();
                    if !oref.bound.is_null() {
                        let parts_buf = pg_list_ptrs::<CSiftStorePart>(run.as_ref());
                        for &p in &parts_buf {
                            part_open_pin(
                                &mut *p.ok_or_else(|| SiftError::invariant("missing pinned part"))?.as_ptr(),
                                handle,
                            )?;
                        }
                        super::op_dispatch_scan::sort(&mut *run)?;
                    }
                    let parts_buf = pg_list_ptrs::<CSiftStorePart>(run.as_ref());
                    let mut b = CScanBatchView::default();
                    for p in parts_buf {
                        let part = p.ok_or_else(|| SiftError::invariant("missing scan part"))?;
                        while store_part_next_impl(&part, &mut b, handle)? {
                            sift_pg_base::pg::pg_try_call(|| (replay.emit)(b.batch()))??;
                        }
                    }
                }
                if !oref.pinwin.is_null() {
                    sift_pg_base::pg::pg_try_call(finish)?;
                }
                Ok(())
            })();
            sift_f2_store_scan_close(s);
            pg_errctx_pop(&mut errctx);
            res
        })?
    }
}
pub fn sift_f2_store_morsel_set_cdview(
    scan: &mut CSiftStoreScan,
    spool: ptr::NonNull<sift_abi::handles::SiftSpool>,
) -> Result<(), SiftError> {
    let m = scan.morsel_mut().ok_or_else(|| SiftError::invariant("missing table morsel"))?;
    m.cdview = Some(spool);
    Ok(())
}
pub fn sift_f2_store_morsel_stream(s: &mut CSiftStoreScan, lookup: PendingLookup) {
    unsafe {
        run_store(None, (), || {
            super::op_dispatch::sift_f2st_phase_visit(3);
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*s).cx);
            let res = (|| -> Result<(), SiftError> {
                let lk_index = super::op_dispatch_scan::lookup_index(&lookup)?;
                let m = sift_pg_base::pg::mem::alloc_typed_in::<CMorselPart>(ptr::null_mut(), 1, true)?;
                (*s).staged_px = lk_index.as_ptr().cast_const();
                (*s).morsel = m;
                Ok(())
            })();
            drop(_mcxt);
            res
        });
    }
}
pub fn sift_f2_store_scan_morsel_begin(s: &mut CSiftStoreScan, view: &[u64]) {
    unsafe {
        run_store(None, (), || {
            let Some((&count, data)) = view.split_first() else {
                return Err(SiftError::invariant("missing staged row count"));
            };
            let tids_s = data.get(..count as usize).ok_or_else(|| SiftError::invariant("invalid staged row count"))?;
            let si_index = super::op_dispatch_scan::staged_index(tids_s)?;
            let m = sift_pg_base::pg::mem::alloc_typed_in::<CMorselPart>((*s).cx, 1, true)?;
            (*m).view = view.as_ptr();
            (*s).staged_px = si_index.as_ptr().cast_const();
            (*s).morsel = m;
            Ok(())
        });
    }
}
pub fn sift_f2_store_scan_morsel(
    s: &mut CSiftStoreScan,
    refp: &CSiftParPartRef,
    first: u32,
    n: u32,
    mut emit: impl FnMut(&crate::host::CF2Batch) -> Result<(), SiftError>,
) {
    unsafe {
        run_store(None, (), || {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*s).cx);
            let res = (|| -> Result<(), SiftError> {
                let p = morsel_part(s, refp)?.as_ptr();
                if (*(*p).r).part_pruned {
                    return Ok(());
                }
                let g0 = refp.g_base + first;
                let g1 = g0 + n;
                super::op_dispatch_scan::prefetch_morsel(&mut *p, g0, g1)?;
                let mut b = CScanBatchView::default();
                for g in g0..g1 {
                    pg_check_interrupts()?;
                    if !((*p).remote_pf.is_null()) {
                        super::op_dispatch_scan::prefetch_advance(&mut *p, g)?;
                    }
                    if granule_load(&mut *p, g, None)? && granule_batch(&mut *p, &mut b)? {
                        sift_pg_base::pg::pg_try_call(|| emit(b.batch()))??;
                    }
                    part_release_granule(&mut *p);
                }
                Ok(())
            })();
            drop(_mcxt);
            res
        });
    }
}
