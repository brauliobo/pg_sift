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
    SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1, SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PRED_SET_BYTES, cd_att_bit,
    pg_alloc, pg_alloc0, pg_check_interrupts, pg_free, pin_gdir, run_store,
};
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
    pg_errctx_pop, pg_errctx_push, pg_exc_blocks_pred, pg_invoke_sink, pg_list_ptrs, pg_pin_ensure_read_page,
    pg_pin_exc, pg_pin_open_and_attach, pg_pin_zones,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgMemCtx};
use sift_pg_base::zero::FromZeros;
unsafe fn scan_view(s: &mut CSiftStoreScan) -> Result<*const CPlanSnapshot, SiftError> {
    unsafe {
        let (o, cx, mut view) = (&*s.o, s.cx, s.view);
        if view.is_null() {
            view = if !o.plan.is_null() {
                o.plan
            } else {
                super::op_dispatch_scan::matching_view(&*o.rel, &*s.store, &s.ks, &*cx)?.cast()
            };
        }
        view = super::op_dispatch::hydrate_plan(&*o.rel, &*view, cx.as_ref())?.cast();
        s.view = view;
        sift_col_delta_scan_set_view(s.delta.cast(), view.cast());
        Ok(view)
    }
}
unsafe fn run_add_partition(s: &mut CSiftStoreScan, idx: c_int, whole: bool) -> Result<(), SiftError> {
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
            (*s).pxs = super::op_dispatch_scan::append(PgRef::from_raw((*s).pxs), PgRef::from_raw(px))?;
            (*s).pending = px;
            if !whole && v.cached_parts(i).is_none() {
                sift_source_begin(&mut (*s).source, entry);
            }
        }
        let px = (*s).pending;
        let add = move |d: &CSiftPartDesc| {
            if store_part_wanted_impl(&*s, tv.has_col_delta, d, &dirty)? {
                let scan = PgRef::from_raw(s).ok_or_else(|| SiftError::invariant("missing partition scan"))?;
                let p = part_new(scan, e, d, PgRef::from_raw(px))?;
                (*s).run = super::op_dispatch_scan::append(PgRef::from_raw((*s).run), Some(p))?;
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
            || !sift_f2_part_overlaps(core::ptr::from_ref(d).cast(), s.ks.as_ptr().cast())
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
unsafe fn store_scan_open_impl(oref: &CSiftStoreScanOpts) -> Result<*mut CSiftStoreScan, SiftError> {
    unsafe {
        let o = ptr::from_ref(oref);
        let (store, ncols, table) = {
            let st = &*oref.store;
            (oref.store, st.ncols.max(0) as usize, (*st.host).host_kind == SIFT_F2_HOST_TABLE)
        };
        let cx_guard = PgMemCtx::growing(McxtRef::from_raw(ptr::null_mut()), c"sift f2 store scan")?;
        let cx = cx_guard.mcxt().as_ptr();
        let s = pg_alloc0(cx, size_of::<CSiftStoreScan>())?.cast::<CSiftStoreScan>();
        {
            (*s).o = o;
            (*s).store = store;
            (*s).cx = cx;
            (*s).cb = CMemCtxCallback { func: Some(scan_pins_gone_cb), arg: s.cast(), next: ptr::null_mut() };
            super::op_dispatch::register_reset(&*cx, &mut (*s).cb)?;
            (*s).vis = if table { &raw const TABLE_VIS } else { &raw const INDEX_VIS };
            (*s).want = pg_alloc0(cx, ncols.max(1))?.cast();
            (*s).out_want = pg_alloc0(cx, ncols.max(1))?.cast();
            (*s).pred_want = pg_alloc0(cx, ncols.max(1))?.cast();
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
        (*s).check_cols = pg_alloc(cx, size_of::<c_int>() * ncols.max(1))?.cast();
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
        (*s).offer_decided = pg_alloc0(cx, np)?.cast();
        (*s).offer_zones = pg_alloc0(cx, size_of::<usize>() * np)?.cast();
        (*s).offer_exceptions = pg_alloc0(cx, np)?.cast();
        let init_valid = cx_guard.mcxt().switch(|| super::op_dispatch_scan::init_scan(&mut *s))?;
        let possible = init_valid && (*s).plan.state != SIFT_KEY_PLAN_EMPTY;
        (*s).possible = possible;
        if !possible {
            cx_guard.into_raw();
            return Ok(s);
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
            (*s).delta = cd_delta;
            sift_col_delta_scan_set_attnums(cd_delta.cast(), bloom);
            if let Some(pinwin) = oref.pinwin.cast::<sift_abi::handles::SiftPinWin>().as_ref() {
                let preds = crate::guard::opt_slice(oref.preds, oref.npreds.max(0) as usize);
                super::op_dispatch_scan::pin_predicates(pinwin, &*(*store).schema, preds)?;
            }
        } else {
            let (sd_dead, sd_count) = super::op_dispatch_scan::stage_dead(&*oref.rel, &*oref.snap)?;
            let tids = crate::guard::opt_slice(sd_dead, sd_count.max(0) as usize);
            let si_index = super::op_dispatch_scan::staged_index(tids)?;
            (*s).staged_px = si_index.cast_const();
        }
        cx_guard.into_raw();
        Ok(s)
    }
}
unsafe fn morsel_part(s: &mut CSiftStoreScan, refp: &CSiftParPartRef) -> Result<*mut CSiftStorePart, SiftError> {
    unsafe {
        let s_ptr = ptr::from_mut(s);
        let m = &mut *(*s_ptr).morsel;
        if !m.part.is_null()
            && !(*m.part).r.is_null()
            && (*(*m.part).d).part_gen == refp.desc.part_gen
            && m.e.part_id == refp.part_id
        {
            return Ok(m.part);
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
                } else if !m.cdview_read.is_null() {
                    if !m.cdview_buf.is_null() {
                        pg_free(m.cdview_buf);
                        m.cdview_buf = ptr::null_mut();
                    }
                    let rd_view = super::op_dispatch_scan::read_delta(
                        m.cdview_read,
                        m.cdview_arg,
                        &*(*s_ptr).cx,
                        u64::from(refp.cd_view_off),
                    )?;
                    m.cdview_buf = rd_view;
                    (m.cdview_buf, 0)
                } else {
                    (ptr::null_mut(), 0)
                }
            } else {
                (ptr::null_mut(), 0)
            };
            super::op_dispatch_scan::parallel_entry(
                &*core::ptr::from_ref(refp).cast(),
                &mut tv,
                cd_buf,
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
            m.px = pending_index(&*s_ptr, refp.part_id, refp.pd_head)?;
            m.have_px = true;
        }
        let desc = &*(&raw const refp.desc).cast::<CSiftPartDesc>();
        if m.part.is_null() {
            let scan = PgRef::from_raw(s_ptr).ok_or_else(|| SiftError::invariant("missing morsel scan"))?;
            m.part = part_new(scan, &m.e, desc, PgRef::from_raw(m.px))?.as_ptr();
        } else {
            (*m.part).d.cast_mut().write(*desc);
        }
        (*m.part).px = m.px;
        (*m.part).has_col_delta = (m.e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
        part_read_begin(&mut *m.part)?;
        let (rel, store, has_gsink) = ((*(*s_ptr).o).rel, (*s_ptr).store, !(*(*s_ptr).o).gran_sink.is_null());
        let pin = pg_pin_open_and_attach(&mut *m.part, &*rel, &*store, &*(*m.part).d, m.e.part_id as u32)?;
        if has_gsink {
            pg_pin_ensure_read_page(&mut *pin)?;
        }
        store_scan_init_phys(&*m.part)?;
        if !store_filter_part_init(&*m.part)? {
            (*(*m.part).r).nspans = 0;
            (*(*m.part).r).part_pruned = true;
        }
        Ok(m.part)
    }
}
fn morsel_end(s: &mut CSiftStoreScan) {
    unsafe {
        let m = &mut *s.morsel;
        if let Some(part) = PgRef::from_raw(m.part) {
            part_close(part);
        }
        let _ = super::op_dispatch_scan::release_pending(PgRef::from_raw(m.px), PgRef::from_raw(s.staged_px));
        *(m as *mut CMorselPart) = sift_pg_base::zero::FromZeros::new_zeroed();
    }
}
unsafe fn release_indexes(s: &mut CSiftStoreScan) {
    unsafe {
        if !s.pxs.is_null() {
            let pxs = s.pxs;
            let _ = super::op_dispatch_scan::release_indexes(
                pxs.as_ref(),
                s.staged_px.cast::<super::op_dispatch::CSiftPendDelIndex>().as_ref(),
            );
            let _ =
                crate::f2::storage::compact::runner::pg_try::pg_try(move || super::op_dispatch_scan::list_free(pxs));
            s.pxs = ptr::null_mut();
        }
    }
}
unsafe fn drain_run(s: &mut CSiftStoreScan) {
    unsafe {
        dlist_foreach_parts(s, |p| part_close(p));
        if !s.run.is_null() {
            let run = s.run;
            let _ =
                crate::f2::storage::compact::runner::pg_try::pg_try(move || super::op_dispatch_scan::list_free(run));
            s.run = ptr::null_mut();
        }
    }
}
pub fn sift_store_part_wanted(s: &CSiftStoreScan, has_cd: bool, d: &CSiftPartDesc, dirty: &[bool; 2]) -> bool {
    run_store(ptr::null_mut(), false, || store_part_wanted_impl(s, has_cd, d, dirty))
}
pub unsafe extern "C" fn sift_f2_store_part_phys(
    store: *const CSiftF2Store,
    map: *const CSiftF2ColMap,
    cx: *mut sift_abi::HostMemCtx,
) -> *const i16 {
    run_store(ptr::null_mut(), ptr::null(), || unsafe { store_part_phys_impl(&*store, map.as_ref(), cx.as_ref()) })
}
pub unsafe extern "C" fn sift_store_granule_answered(p: *mut CSiftStorePart, g: u32) -> bool {
    run_store(ptr::null_mut(), false, || unsafe { store_granule_answered_impl(&*p, g) })
}
pub unsafe fn sift_f2_store_zones_exclude(
    rel: &sift_abi::HostRel,
    store: &CSiftF2Store,
    pin: &mut CSiftF2PartPin,
    pslice: &[CColPred],
    g: u32,
    psets: Option<&mut [u8]>,
) -> bool {
    let mut psets = psets;
    unsafe {
        run_store(rel.as_ptr(), false, || {
            let map = pin.col_map.cast::<CSiftF2ColMap>().as_ref();
            let (exc, nexc) = pg_pin_exc(rel, pin)?;
            let exc_slice = crate::guard::opt_slice(exc, nexc.max(0) as usize);
            let nrows = pin_gdir(pin, g).nrows;
            for (k, pr) in pslice.iter().enumerate() {
                let col = pr.col;
                let leaf = sift_cmap_direct_col(map, col);
                if leaf < 0 {
                    continue;
                }
                let zbase = pg_pin_zones(rel, pin, leaf)?;
                if zbase.is_null() {
                    continue;
                }
                let Some(cdef) =
                    crate::f2::storage::abi::ColSchemaRef::from_ptr(store.schema).and_then(|sv| sv.col(col as usize))
                else {
                    continue;
                };
                let part = &*pin.part_ptr();
                let exc_blk = pg_exc_blocks_pred(rel, pin, part, Some(cdef), pr, exc_slice, g, leaf)?;
                let pset = psets
                    .as_deref_mut()
                    .map_or(ptr::null_mut(), |buf| buf[k * SIFT_PRED_SET_BYTES..].as_mut_ptr().cast());
                let z = zbase.add(g as usize);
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
pub unsafe fn sift_f2_store_part_next(p: Option<PgRef<'_, CSiftStorePart>>, b: &mut CScanBatchView) -> bool {
    run_store(ptr::null_mut(), false, || unsafe {
        store_part_next_impl(p.ok_or_else(|| SiftError::invariant("missing scan part"))?, b)
    })
}
pub unsafe fn sift_f2_store_scan_next_run(scan: &mut CSiftStoreScan, ordered: bool) -> *mut sift_abi::PgList {
    unsafe {
        let s = ptr::from_mut(scan);
        run_store(ptr::null_mut(), ptr::null_mut(), || {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*s).cx);
            let res = (|| -> Result<*mut sift_abi::PgList, SiftError> {
                drain_run(&mut *s);
                let whole = ordered || !(*(*s).o).bound.is_null();
                while (*s).run.is_null() && (*s).possible {
                    if (*s).source.ordinal == 0 {
                        release_indexes(&mut *s);
                        let view = scan_view(&mut *s)?;
                        if (*s).next >= (*view).npartitions() as c_int {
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
                Ok((*s).run)
            })();
            drop(_mcxt);
            res
        })
    }
}
pub unsafe fn sift_f2_store_scan_open(o: &CSiftStoreScanOpts) -> *mut CSiftStoreScan {
    run_store(ptr::null_mut(), ptr::null_mut(), || unsafe { store_scan_open_impl(o) })
}
pub unsafe extern "C" fn sift_f2_store_scan_close(s: *mut CSiftStoreScan) {
    unsafe {
        run_store(ptr::null_mut(), (), || {
            if !((*s).morsel.is_null()) {
                morsel_end(&mut *(s));
            }
            drain_run(&mut *s);
            release_indexes(&mut *s);
            let cx = (*s).cx;
            super::op_dispatch::delete_context(cx)
        });
    }
}
pub unsafe fn sift_f2_store_scan_sink(o: *const CSiftStoreScanOpts, sink: *mut c_void, sink_arg: *mut c_void) {
    unsafe {
        run_store(ptr::null_mut(), (), || {
            let (oref, is_table) = (&*o, (*(*(*o).store).host).host_kind == SIFT_F2_HOST_TABLE);
            if !is_table {
                return super::op_dispatch_scan::run_scan(oref, sink, sink_arg);
            }
            let s = store_scan_open_impl(oref)?;
            let mut errctx = [0u8; SIFT_ERRCTX_BYTES];
            pg_errctx_push(&mut errctx, &*oref.rel)?;
            let res = (|| -> Result<(), SiftError> {
                (*s).sink = sink;
                (*s).sink_arg = sink_arg;
                loop {
                    let run = sift_f2_store_scan_next_run(&mut *s, false);
                    if run.is_null() {
                        break;
                    }
                    if !oref.bound.is_null() {
                        let parts_buf = pg_list_ptrs::<CSiftStorePart>(run.as_ref())?;
                        for &p in &parts_buf {
                            part_open_pin(&mut *p)?;
                        }
                        super::op_dispatch_scan::sort(&mut *run)?;
                    }
                    let parts_buf = pg_list_ptrs::<CSiftStorePart>(run.as_ref())?;
                    let mut b = CScanBatchView::default();
                    for p in parts_buf {
                        let part = PgRef::from_raw(p).ok_or_else(|| SiftError::invariant("missing scan part"))?;
                        while store_part_next_impl(part, &mut b)? {
                            pg_invoke_sink(sink, sink_arg, &b)?;
                        }
                    }
                }
                if !oref.pinwin.is_null() {
                    super::op_dispatch_scan::finish_sink(oref.pinwin_done, sink_arg)?;
                }
                Ok(())
            })();
            sift_f2_store_scan_close(s);
            pg_errctx_pop(&mut errctx);
            res
        });
    }
}
pub unsafe fn sift_f2_store_morsel_set_cdview(s_ptr: *mut CSiftStoreScan, read_fn: *mut c_void, arg: *mut c_void) {
    unsafe {
        if let Some(m) = (*s_ptr).morsel.as_mut() {
            m.cdview_read = read_fn;
            m.cdview_arg = arg;
        }
    }
}
pub unsafe extern "C" fn sift_f2_store_morsel_stream(s: *mut CSiftStoreScan, lookup: *mut c_void, arg: *mut c_void) {
    unsafe {
        run_store(ptr::null_mut(), (), || {
            super::op_dispatch::sift_f2st_phase_visit(3);
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*s).cx);
            let res = (|| -> Result<(), SiftError> {
                let lk_index = super::op_dispatch_scan::lookup_index(lookup, arg)?;
                let m = pg_alloc0(ptr::null_mut(), size_of::<CMorselPart>())?.cast::<CMorselPart>();
                (*s).staged_px = lk_index.cast_const();
                (*s).morsel = m;
                Ok(())
            })();
            drop(_mcxt);
            res
        });
    }
}
pub unsafe fn sift_f2_store_scan_morsel_begin(s: *mut CSiftStoreScan, view: *const u64) {
    unsafe {
        run_store(ptr::null_mut(), (), || {
            let (cnt, tids) = (*view as i32, view.add(1));
            let tids_s = crate::guard::opt_slice(tids, cnt.max(0) as usize);
            let si_index = super::op_dispatch_scan::staged_index(tids_s)?;
            let m = pg_alloc0((*s).cx, size_of::<CMorselPart>())?.cast::<CMorselPart>();
            (*m).view = view;
            (*s).staged_px = si_index.cast_const();
            (*s).morsel = m;
            Ok(())
        });
    }
}
pub unsafe fn sift_f2_store_scan_morsel(
    s: *mut CSiftStoreScan,
    refp: *const CSiftParPartRef,
    first: u32,
    n: u32,
    sink: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        run_store(ptr::null_mut(), (), || {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*s).cx);
            let res = (|| -> Result<(), SiftError> {
                let rref = &*refp;
                let p = morsel_part(&mut *s, rref)?;
                if (*(*p).r).part_pruned {
                    return Ok(());
                }
                let g0 = rref.g_base + first;
                let g1 = g0 + n;
                super::op_dispatch_scan::prefetch_morsel(&mut *p, g0, g1)?;
                let mut b = CScanBatchView::default();
                for g in g0..g1 {
                    pg_check_interrupts()?;
                    if !((*p).remote_pf.is_null()) {
                        super::op_dispatch_scan::prefetch_advance(&mut *p, g)?;
                    }
                    if granule_load(&*p, g)? && granule_batch(&*p, &mut b)? {
                        pg_invoke_sink(sink, arg, &b)?;
                    }
                    part_release_granule(&*p);
                }
                Ok(())
            })();
            drop(_mcxt);
            res
        });
    }
}
