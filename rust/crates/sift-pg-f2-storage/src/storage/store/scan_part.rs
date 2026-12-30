use super::op_dispatch::{
    cmap_direct_col as sift_cmap_direct_col, pdel_has as sift_pdel_idx_has,
    pdel_may_hit as sift_pdel_idx_may_hit_granule,
};
use super::scan_filter::{store_filter_part_init, store_granule_prune_impl};
use super::scan_rows::{granule_batch, part_order_granules};
use super::scan_views::{store_part_dicts_answer, store_scan_init_phys};
use super::types::{
    CDlistNode, CRowVis, CSiftF2ColMap, CSiftF2GranuleBuf, CSiftPartRead, CSiftStorePart,
    CSiftStoreScan, SIFT_GDESC_ALL_FROZEN, SIFT_GVIS_PER_ROW, SIFT_GVIS_SETTLED,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_TAIL_BACKED, SIFT_TID_INDEX_ENTRY_BYTES,
    StoreMcxtGuard, cd_att_bit, pg_alloc, pg_alloc0, pg_check_interrupts, pg_free, pin_gdir,
    run_store, scan_mask_empty,
};
use crate::abi::consts::SIFT_CD_ATT_TID_REMAP;
use crate::f2::storage::abi::structs::{
    CColView, CSiftF2PartPin, CSiftF2Store, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::sift_f2_bound_excludes;
use crate::f2::storage::build::scan::types::{CScanBatchView, CSiftF2GranOffer};
use crate::f2::storage::l0::delvec::api::sift_dv_mask64;
use crate::f2::storage::part::pin_scan::sift_f2_exc_has;
use crate::f2::storage::part::vis::{
    sift_vis_granule_inserts_settled, sift_vis_part_inserts_settled, sift_vis_snap_xmin,
};
use crate::host::sift_f2_tid_range_excludes;
use crate::storage::store::pg::{
    pg_col_delta_granule, pg_exc_blocks_pred, pg_invoke_sink, pg_pin_dv_granule,
    pg_pin_ensure_read_page, pg_pin_exc, pg_pin_open_and_attach, pg_pin_release, pg_pin_tidx,
    pg_pin_zones, pg_pin_zones_for_phys, pg_snap_is_mvcc,
};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_host::SiftError;
unsafe extern "C" fn table_row_vis(p_ptr: *mut CSiftStorePart, r: u16) -> bool {
    unsafe {
        let p = &*p_ptr;
        let s = &mut *p.s;
        let pr = &*p.r;
        if !matches!(
            super::op_dispatch_scan::visible_row(
                (&raw mut s.tvis).cast(),
                pr.gb.cast(),
                p.px.cast_mut(),
                u64::from(r)
            ),
            Ok(true)
        ) {
            return false;
        }
        !sift_pdel_idx_has(s.staged_px, *pr.tids.add(usize::from(r)))
    }
}
#[inline]
unsafe fn gran_remaps_tids(p: &CSiftStorePart, g: u32) -> Result<bool, SiftError> {
    if !p.has_col_delta {
        return Ok(false);
    }
    let s = unsafe { &*p.s };
    if s.delta.is_null() {
        return Ok(true);
    }
    let gm = pg_col_delta_granule(s.delta, p.e, p.pin, g)?;
    Ok(unsafe { gm.as_ref() }
        .is_some_and(|gmr| (gmr.attnum_bloom & cd_att_bit(SIFT_CD_ATT_TID_REMAP)) != 0))
}
pub(crate) fn store_part_att_bloom(
    p_ptr: *mut CSiftStorePart,
    want_bloom: u64,
) -> Result<u64, SiftError> {
    unsafe {
        let p = &*p_ptr;
        if !p.has_col_delta || want_bloom == 0 {
            return Ok(0);
        }
        let s = &*p.s;
        let o = &*s.o;
        let view_ptr = if !s.view.is_null() {
            s.view
        } else {
            crate::host::sift_col_delta_scan_view(s.delta.cast()).cast()
        };
        let (tv, ver) = if let Some(view) = view_ptr.as_ref() {
            (
                crate::host::sift_col_delta_view_tail(view_ptr.cast(), p.e.cast()).cast(),
                view.manifest_version,
            )
        } else {
            (ptr::null(), 0)
        };
        let mut tvis = s.tvis;
        sift_pg_table::cd::io::sift_rs_col_delta_part_att_bloom(
            o.rel,
            p.e.cast(),
            tv,
            p.d.cast(),
            (&raw mut tvis).cast(),
            ver,
            want_bloom,
        )
    }
}
unsafe extern "C" fn index_granule_vis(p_ptr: *mut CSiftStorePart) {
    unsafe {
        let p = &*p_ptr;
        let s = &*p.s;
        let o = &*s.o;
        let pr = &mut *p.r;
        let gb = &*pr.gb;
        run_store(o.rel, (), || {
            let dead = pg_pin_dv_granule(o.rel, gb.pin, gb.granule_id)?;
            pr.any_dead =
                !dead.is_null() && sift_dv_mask64(dead.cast(), o.snap, pr.dead.as_mut_ptr()) > 0;
            pr.pend_hit = if p.px.is_null() {
                false
            } else if gran_remaps_tids(p, gb.granule_id)? {
                true
            } else {
                let tids = pg_pin_tidx(o.rel, gb.pin)?;
                let entry = tids.add(gb.granule_id as usize * SIFT_TID_INDEX_ENTRY_BYTES);
                sift_pdel_idx_may_hit_granule(p.px, entry)
            };
            Ok(())
        });
    }
}
unsafe extern "C" fn index_row_vis(p_ptr: *mut CSiftStorePart, r: u16) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
        unsafe {
            let p = &*p_ptr;
            let pr = &*p.r;
            let ru = usize::from(r);
            let dead = pr.any_dead && ((pr.dead[ru >> 6] >> (ru & 63)) & 1) != 0;
            let pend = pr.pend_hit && sift_pdel_idx_has(p.px, *pr.tids.add(ru));
            !dead && !pend
        }
    })
}
pub(crate) static TABLE_VIS: CRowVis = CRowVis {
    granule: None,
    row: Some(table_row_vis),
};
pub(crate) static INDEX_VIS: CRowVis = CRowVis {
    granule: Some(index_granule_vis),
    row: Some(index_row_vis),
};
#[inline]
pub(crate) fn is_table_scan(s: &CSiftStoreScan) -> bool {
    ptr::eq(s.vis, &raw const TABLE_VIS)
}
pub(crate) fn dlist_init(h: *mut CDlistNode) {
    unsafe {
        (*h).prev = h;
        (*h).next = h;
    }
}
pub(crate) fn dlist_push_head(h: *mut CDlistNode, n: *mut CDlistNode) {
    unsafe {
        let next = (*h).next;
        (*n).next = next;
        (*n).prev = h;
        (*next).prev = n;
        (*h).next = n;
    }
}
pub(crate) fn dlist_delete(n: *mut CDlistNode) {
    unsafe {
        (*(*n).prev).next = (*n).next;
        (*(*n).next).prev = (*n).prev;
    }
}
pub(crate) fn pending_index(
    s: &CSiftStoreScan,
    part_id: u64,
    pd_head: u32,
) -> Result<*mut sift_abi::HostPendingIndex, SiftError> {
    let o = unsafe { &*s.o };
    super::op_dispatch_scan::pending_index(
        o.rel,
        o.snap,
        s.staged_px.cast_mut(),
        part_id,
        u64::from(pd_head),
        is_table_scan(s),
    )
}
pub(crate) fn tid_excludes(s: &CSiftStoreScan, has_cd: bool, tid_min: u64, tid_max: u64) -> bool {
    let o = unsafe { &*s.o };
    o.tid_range && sift_f2_tid_range_excludes(o.tid_lo, o.tid_hi, has_cd, tid_min, tid_max)
}
pub(crate) fn store_part_phys_impl(
    store: *const CSiftF2Store,
    map: *const CSiftF2ColMap,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*const i16, SiftError> {
    unsafe {
        if map.is_null() {
            return Ok(ptr::null());
        }
        let ncols = (*store).ncols.max(0) as usize;
        let phys = pg_alloc(cx, size_of::<i16>() * ncols.max(1))?.cast::<i16>();
        for leaf in 0..ncols {
            let c = (sift_cmap_direct_col(map, leaf as i32)) as i16;
            phys.add(leaf).write(c);
        }
        Ok(phys.cast_const())
    }
}
pub(crate) fn part_read_begin(p: *mut CSiftStorePart) -> Result<(), SiftError> {
    unsafe {
        let (scx, ncols, ncheck) = {
            let s = &*(*p).s;
            (
                s.cx,
                (*s.store).ncols.max(0) as usize,
                s.ncheck.max(1) as usize,
            )
        };
        let mut g = StoreMcxtGuard::new_allocset(scx, c"sift f2 store scan part")?;
        let pcx = g.cx;
        let r = pg_alloc0(pcx, size_of::<CSiftPartRead>())?.cast::<CSiftPartRead>();
        let mut gg = StoreMcxtGuard::new_allocset(pcx, c"sift f2 store scan granule")?;
        let views = pg_alloc0(pcx, size_of::<CColView>() * ncols.max(1))?.cast::<CColView>();
        let active = pg_alloc(pcx, size_of::<c_int>() * ncheck)?.cast::<c_int>();
        let gcx = gg.disarm();
        let pcx_final = g.disarm();
        (*r).gcx = gcx;
        (*r).views = views;
        (*r).active = active;
        (*p).cx = pcx_final;
        (*p).r = r;
        Ok(())
    }
}
pub(crate) fn part_open_pin(p: *mut CSiftStorePart) -> Result<(), SiftError> {
    unsafe {
        part_read_begin(p)?;
        let (rel, store, d, part_id, table_mode, has_gsink, has_bound, pcx) = {
            let s = &*(*p).s;
            let o = &*s.o;
            (
                o.rel,
                s.store,
                (*p).d,
                (*(*p).e).part_id as u32,
                is_table_scan(s),
                !o.gran_sink.is_null(),
                !o.bound.is_null(),
                (*p).cx,
            )
        };
        let pin = pg_pin_open_and_attach(p, rel, store, d, part_id)?;
        store_scan_init_phys(p)?;
        if table_mode && store_part_dicts_answer(p)? {
            (*p).started = true;
            return Ok(());
        }
        if has_gsink {
            pg_pin_ensure_read_page(pin)?;
        }
        let nspans = {
            let s = &mut *(*p).s;
            let pr = &mut *(*p).r;
            super::op_dispatch_scan::granule_spans(
                rel,
                (*pin).part,
                (&raw const s.f).cast_mut().cast(),
                s.ks.as_mut_ptr().cast(),
                (&raw const s.plan).cast_mut().cast(),
                (&raw mut pr.spans).cast(),
                pcx.cast(),
            )
        }?;
        {
            let pr = &mut *(*p).r;
            pr.nspans = nspans;
            pr.g = if pr.nspans > 0 {
                (*pr.spans.items)[0]
            } else {
                0
            };
        }
        if !store_filter_part_init(p)? {
            (*(*p).r).nspans = 0;
        }
        if has_bound {
            part_order_granules(p)?;
        }
        (*p).started = true;
        Ok(())
    }
}
pub(crate) fn store_granule_answered_impl(
    p_ptr: *mut CSiftStorePart,
    g: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let p = &*p_ptr;
        let s = &*p.s;
        let o = &*s.o;
        let (pin, rel, npreds) = (p.pin, o.rel, o.npreds);
        if o.gran_sink.is_null() || !is_table_scan(s) || !o.bridge.is_null() {
            return Ok(false);
        }
        let patch_p = pg_col_delta_granule(s.delta, p.e, pin, g)?;
        let remapped = p.has_col_delta
            && (s.delta.is_null()
                || patch_p
                    .as_ref()
                    .is_some_and(|pp| (pp.attnum_bloom & cd_att_bit(SIFT_CD_ATT_TID_REMAP)) != 0));
        if !s.staged_px.is_null() {
            if remapped {
                return Ok(false);
            }
            let tidx_p = pg_pin_tidx(rel, pin)?;
            let te = tidx_p.add(g as usize * SIFT_TID_INDEX_ENTRY_BYTES);
            if sift_pdel_idx_may_hit_granule(s.staged_px, te) {
                return Ok(false);
            }
        }
        let (exc, nexc) = pg_pin_exc(rel, pin)?;
        let phys_ptr = (*p.r).phys;
        let store = &*s.store;
        for k in 0..npreds.max(0) as usize {
            let pr = o.preds.add(k);
            let col = (*pr).col;
            let (leaf, zones) = pg_pin_zones_for_phys(rel, pin, phys_ptr, col)?;
            let zptr = if zones.is_null() {
                ptr::null()
            } else {
                zones.add(g as usize)
            };
            let exc_blk = if leaf < 0 {
                true
            } else {
                let cdef = crate::f2::storage::abi::ColSchemaRef::from_ptr(store.schema)
                    .and_then(|sv| sv.col_ptr(col as usize))
                    .unwrap_or(ptr::null());
                pg_exc_blocks_pred(rel, pin, cdef.cast(), pr, exc, nexc, g, leaf)?
            };
            s.offer_zones.add(k).write(zptr.cast());
            s.offer_exceptions.add(k).write(exc_blk);
        }
        let dv_p = pg_pin_dv_granule(rel, pin, g)?;
        let pend_hit = if !p.px.is_null() {
            if remapped {
                true
            } else {
                let tidx_p = pg_pin_tidx(rel, pin)?;
                let te = tidx_p.add(g as usize * SIFT_TID_INDEX_ENTRY_BYTES);
                sift_pdel_idx_may_hit_granule(p.px, te)
            }
        } else {
            false
        };
        let settled = !s.tvis.serializable
            && pg_snap_is_mvcc(o.snap)
            && sift_vis_granule_inserts_settled(
                p.d.cast(),
                pin_gdir(pin, g),
                sift_vis_snap_xmin(o.snap),
            );
        let offer = CSiftF2GranOffer {
            rel,
            part: (*pin).part,
            desc: p.d.cast(),
            schema: store.schema.cast(),
            g,
            gd: pin_gdir(pin, g),
            dead: dv_p,
            snap: o.snap,
            preds: o.preds.cast(),
            psets: s.psets,
            npreds,
            decided: s.offer_decided.cast_const(),
            zones: s.offer_zones.cast(),
            exceptions: s.offer_exceptions.cast_const(),
            pend_hit,
            patch: patch_p.cast(),
            patch_attno: store.leaf_attno.cast_const(),
            px: p.px,
            vis: if settled {
                SIFT_GVIS_SETTLED
            } else {
                SIFT_GVIS_PER_ROW as u32
            },
            phys: phys_ptr,
            rows_pass: false,
        };
        super::op_dispatch_scan::offer_granule(
            o.gran_sink,
            o.gran_arg,
            (&raw const offer).cast_mut().cast(),
        )
    }
}
pub(crate) fn part_give_back_pin(p: *mut CSiftStorePart) {
    unsafe {
        let _ = super::op_dispatch_scan::prefetch_close(p.cast());
        let pin = (*p).pin;
        if !pin.is_null() {
            let _ = super::op_dispatch_scan::detach_slot((&raw mut (*p).pin_slot).cast());
            (*pin).ext_holds -= 1;
            pg_pin_release(pin);
        }
    }
}
pub(crate) fn part_release_pin(p: *mut CSiftStorePart) {
    unsafe {
        if (*p).r.is_null() {
            return;
        }
        part_give_back_pin(p);
        let cx = (*p).cx;
        let _ = super::op_dispatch::delete_context(cx);
        (*p).cx = ptr::null_mut();
        (*p).r = ptr::null_mut();
    }
}
pub(crate) fn part_release_granule(p_ptr: *mut CSiftStorePart) {
    unsafe {
        let p = &*p_ptr;
        let Some(r) = p.r.as_mut() else {
            return;
        };
        let gb = r.gb;
        if !gb.is_null() {
            (*gb).ext_holds -= 1;
            let _ = super::op_dispatch_scan::unref_buffer(gb.cast());
        }
        r.gb = ptr::null_mut();
        let ncols = (*(*p.s).store).ncols.max(0) as usize;
        sift_pg_base::guard::opt_slice_mut(r.views, ncols)
            .fill(sift_pg_base::zero::FromZeros::new_zeroed());
        let _ = super::op_dispatch::reset_context(r.gcx);
    }
}
fn part_next_granule_id(p: &mut CSiftStorePart) -> Result<Option<u32>, SiftError> {
    unsafe {
        let r = &mut *p.r;
        if !r.order.is_null() {
            if r.next == r.norder {
                return Ok(None);
            }
            let g = *r.order.add(r.next as usize);
            r.next += 1;
            return Ok(Some(g));
        }
        while r.span < r.nspans {
            let hi = (*r.spans.items.add(r.span as usize))[1];
            if r.has_cands {
                let cn_next = crate::storage::store::filter::next_candidate(
                    (&raw mut r.cands).cast(),
                    u64::from(r.g),
                )?;
                let cand_g = cn_next as u32;
                if cand_g < hi {
                    r.g = cand_g + 1;
                    return Ok(Some(cand_g));
                }
                r.g = hi;
            } else if r.g < hi {
                let g = r.g;
                r.g += 1;
                return Ok(Some(g));
            }
            r.span += 1;
            if r.span < r.nspans {
                r.g = (*r.spans.items.add(r.span as usize))[0];
            }
        }
        Ok(None)
    }
}
fn granule_wanted(p: &CSiftStorePart, g: u32) -> Result<bool, SiftError> {
    unsafe {
        let (s, o, pin) = {
            let s = &*p.s;
            (s, &*s.o, p.pin)
        };
        let gd = &*pin_gdir(pin, g);
        let remapped = gran_remaps_tids(p, g)?;
        let wanted = if o.bridge.is_null() || remapped {
            true
        } else {
            let tidx_p = pg_pin_tidx(o.rel, pin)?;
            let (tmin, tmax, bloom) = {
                let te = tidx_p.cast::<u64>().add(g as usize * 3);
                (*te, *te.add(1), *te.add(2))
            };
            let br_matches = super::op_dispatch_scan::bridge_matches(
                o.bridge.cast_mut().cast(),
                tmin,
                tmax,
                bloom,
            )?;
            br_matches
        };
        if !o.bridge_seen.is_null() {
            *o.bridge_seen += 1;
        }
        if !wanted && !o.bridge_skipped.is_null() {
            *o.bridge_skipped += 1;
        }
        if !o.router.is_null() {
            let ro_wanted = super::op_dispatch_scan::router_wants(
                o.router.cast_mut(),
                (*pin).desc.part_gen,
                u64::from(g),
            )?;
            if !ro_wanted {
                return Ok(false);
            }
        }
        Ok(wanted && !tid_excludes(s, remapped, gd.tid_min, gd.tid_max))
    }
}
unsafe extern "C" fn part_replay_cb(
    arg: *mut c_void,
    host: *const c_void,
    pin: *mut CSiftF2PartPin,
    g: u32,
) {
    unsafe {
        let s = arg.cast::<CSiftStoreScan>();
        let _ = run_store(ptr::null_mut(), (), || {
            let desc = (&raw const (*pin).desc).cast::<CSiftPartDesc>();
            let p = part_new(s, host.cast(), desc, ptr::null())?;
            part_read_begin(p)?;
            let (rel, store, part_id) = ((*(*s).o).rel, (*s).store, (*pin).part_id);
            let _ = pg_pin_open_and_attach(p, rel, store, desc, part_id)?;
            store_scan_init_phys(p)?;
            let _ = store_filter_part_init(p)?;
            {
                let pr = &mut *(*p).r;
                pr.nspans = 1;
                pr.spans.items = pr.spans.local.as_mut_ptr();
                (*pr.spans.items)[0] = g;
                (*pr.spans.items)[1] = g + 1;
                pr.g = g;
                (*p).started = true;
                (*s).replaying = true;
            }
            let mut b = CScanBatchView::default();
            while store_part_next_impl(p, &raw mut b)? {
                pg_invoke_sink((*s).sink, (*s).sink_arg, &raw const b)?;
            }
            (*s).replaying = false;
            part_close(p);
            Ok(())
        });
    }
}
fn part_handed_over(p: &mut CSiftStorePart, g: u32) -> Result<bool, SiftError> {
    unsafe {
        let (s, o, pin, rel, px, has_cd) = {
            let s = &*p.s;
            (s, &*s.o, p.pin, (*s.o).rel, p.px, p.has_col_delta)
        };
        if o.pinwin.is_null() || s.replaying {
            return Ok(false);
        }
        let mut eligible =
            o.bridge.is_null() && !s.tvis.serializable && pg_snap_is_mvcc(s.tvis.snap);
        if eligible && has_cd {
            eligible = !s.delta.is_null() && pg_col_delta_granule(s.delta, p.e, pin, g)?.is_null();
        }
        if eligible && (!px.is_null() || !s.staged_px.is_null()) {
            let tidx_p = pg_pin_tidx(rel, pin)?;
            let te = tidx_p.add(g as usize * SIFT_TID_INDEX_ENTRY_BYTES);
            if (!px.is_null() && sift_pdel_idx_may_hit_granule(px, te))
                || (!s.staged_px.is_null() && sift_pdel_idx_may_hit_granule(s.staged_px, te))
            {
                eligible = false;
            }
        }
        if eligible {
            let frozen = ((*pin_gdir(pin, g)).flags & SIFT_GDESC_ALL_FROZEN) != 0;
            let settled = s.tvis.snap_xmin != 0
                && sift_vis_part_inserts_settled((&raw const (*pin).desc), s.tvis.snap_xmin);
            eligible = frozen || settled;
        }
        super::op_dispatch_scan::take_pin(
            o.pinwin,
            rel,
            (*s.store).schema.cast(),
            p.e.cast_mut().cast(),
            pin.cast(),
            (part_replay_cb as *const ()).cast_mut().cast(),
            u64::from(g),
            eligible,
            p.s.cast(),
        )
    }
}
fn bound_excludes(p: &CSiftStorePart, g: u32) -> Result<bool, SiftError> {
    unsafe {
        let (s, o, pr, pin) = (&*p.s, &*(*p.s).o, &*p.r, p.pin);
        if o.bound.is_null() || !((*o.bound).active) {
            return Ok(false);
        }
        let leaf = if !pr.phys.is_null() {
            c_int::from(*pr.phys.add(o.bound_leaf as usize))
        } else {
            o.bound_leaf
        };
        if leaf < 0 {
            return Ok(false);
        }
        let zbase = pg_pin_zones(o.rel, pin, leaf)?;
        if zbase.is_null() {
            return Ok(false);
        }
        let (exc_p, nexc_v) = pg_pin_exc(o.rel, pin)?;
        let has_exc = sift_f2_exc_has(exc_p.cast(), nexc_v, g, leaf);
        let z = zbase.add(g as usize);
        if !sift_f2_bound_excludes(o.bound.cast(), z, has_exc) {
            return Ok(false);
        }
        if s.delta.is_null() && p.has_col_delta {
            return Ok(false);
        }
        if s.delta.is_null() {
            return Ok(true);
        }
        let patch_p = pg_col_delta_granule(s.delta, p.e, pin, g)?;
        if patch_p.is_null() {
            return Ok(true);
        }
        let bloom = (*patch_p).attnum_bloom;
        let attno = *(*s.store).leaf_attno.add(o.bound_leaf as usize);
        Ok((bloom & cd_att_bit(attno)) == 0)
    }
}
pub(crate) fn granule_load(p: *mut CSiftStorePart, g: u32) -> Result<bool, SiftError> {
    unsafe {
        let (s, o, pr, pin) = (&*(*p).s, &*(*(*p).s).o, &mut *(*p).r, (*p).pin);
        let mask = if o.row_mask.is_null() {
            ptr::null::<u64>()
        } else {
            let rm_rows = super::op_dispatch_scan::row_mask(
                o.row_mask.cast_mut().cast(),
                (*(*p).d).part_gen,
                u64::from(g),
            )?;
            rm_rows.cast()
        };
        let (offered, answered) =
            super::op_dispatch_scan::prefetch_offered(core::ptr::from_mut(pr).cast(), g)?;
        if offered && answered {
            return Ok(false);
        }
        pr.row_mask = mask;
        let nrows = (*pin_gdir(pin, g)).nrows as usize;
        if (!mask.is_null()
            && scan_mask_empty(crate::guard::opt_slice(mask, nrows.div_ceil(64)), nrows))
            || bound_excludes(&*(p), g)?
        {
            return Ok(false);
        }
        let res = store_granule_prune_impl(p, g, true, pr.decided, pr.exceptions)?;
        if res != 0 {
            return Ok(false);
        }
        if o.npreds > 0 {
            sift_pg_base::guard::copy_opt(pr.decided, s.offer_decided, o.npreds.max(0) as usize);
        }
        if mask.is_null() && !offered && store_granule_answered_impl(p, g)? {
            return Ok(false);
        }
        if !o.grans.is_null() && !s.replaying {
            (*o.grans).scanned += 1;
        }
        if mask.is_null() && part_handed_over(&mut *(p), g)? {
            return Ok(false);
        }
        let gbo_buffer =
            super::op_dispatch_scan::open_buffer(o.rel, s.store, pin.cast(), pr.gcx, u64::from(g))?;
        let gb = gbo_buffer.cast::<CSiftF2GranuleBuf>();
        pr.gb = gb;
        (*gb).ext_holds += 1;
        if !s.delta.is_null() {
            super::op_dispatch_scan::attach_delta(s.delta, (*p).e.cast_mut().cast(), gb.cast())?;
        }
        Ok(true)
    }
}
fn part_load_granule(p: *mut CSiftStorePart) -> Result<bool, SiftError> {
    unsafe {
        if !((*p).started) {
            part_open_pin(p)?;
        }
        let mut loaded = false;
        while !((*p).r.is_null()) {
            let Some(g) = part_next_granule_id(&mut *(p))? else {
                break;
            };
            pg_check_interrupts()?;
            let need_pf = {
                let pr = &*(*p).r;
                pr.order.is_null()
                    && (pr.pf_span < pr.span || (pr.pf_span == pr.span && g >= pr.pf_g))
            };
            if need_pf {
                super::op_dispatch_scan::prefetch_window(p.cast(), g)?;
            }
            if !((*p).remote_pf.is_null()) {
                super::op_dispatch_scan::prefetch_advance(p.cast(), g)?;
            }
            if granule_wanted(&*(p), g)? && granule_load(p, g)? {
                loaded = true;
                break;
            }
        }
        let (gf, ga) = ((*(*(*p).s).o).gran_flush, (*(*(*p).s).o).gran_arg);
        if !gf.is_null() {
            super::op_dispatch_scan::finish_sink(gf, ga)?;
        }
        if !loaded {
            part_release_pin(p);
        }
        Ok(loaded)
    }
}
pub(crate) fn store_part_next_impl(
    p: *mut CSiftStorePart,
    b: *mut CScanBatchView,
) -> Result<bool, SiftError> {
    part_release_granule(p);
    while part_load_granule(p)? {
        if granule_batch(p, b)? {
            return Ok(true);
        }
        part_release_granule(p);
    }
    Ok(false)
}
pub(crate) fn part_close(p: *mut CSiftStorePart) {
    unsafe { dlist_delete(&raw mut (*p).node) };
    part_release_granule(p);
    part_release_pin(p);
    pg_free(p.cast());
}
pub(crate) unsafe fn dlist_foreach_parts(
    s: *mut CSiftStoreScan,
    mut f: impl FnMut(*mut CSiftStorePart),
) {
    unsafe {
        let head = &raw mut (*s).live;
        let mut cur = (*head).next;
        while !ptr::eq(cur, head) {
            let next = (*cur).next;
            let p = cur
                .byte_sub(offset_of!(CSiftStorePart, node))
                .cast::<CSiftStorePart>();
            f(p);
            cur = next;
        }
    }
}
pub(crate) unsafe extern "C" fn scan_pins_gone_cb(arg: *mut c_void) {
    unsafe { dlist_foreach_parts(arg.cast::<CSiftStoreScan>(), part_give_back_pin) };
}
pub(crate) fn part_new(
    s: *mut CSiftStoreScan,
    e: *const CSiftPartitionEntry,
    d: *const CSiftPartDesc,
    px: *const sift_abi::HostPendingIndex,
) -> Result<*mut CSiftStorePart, SiftError> {
    unsafe {
        let (scx, view, rel) = ((*s).cx, (*s).view, (*(*s).o).rel);
        let p = pg_alloc0(scx, size_of::<CSiftStorePart>())?.cast::<CSiftStorePart>();
        let tv_op_tail =
            super::op_dispatch_scan::delta_tail(view.cast_mut().cast(), e.cast_mut().cast())?;
        let has_cd = if !tv_op_tail.is_null() {
            (*tv_op_tail.cast::<CSiftPartTailView>()).has_col_delta
        } else if view.is_null() && ((*e).flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
            ((*e).flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0
        } else {
            let hcd_present = super::op_dispatch_scan::has_delta(rel, e.cast_mut().cast())?;
            hcd_present
        };
        (*p).s = s;
        (*p).e = e;
        (*p).d = d;
        (*p).px = px;
        (*p).has_col_delta = has_cd;
        dlist_push_head(&raw mut (*s).live, &raw mut (*p).node);
        Ok(p)
    }
}
