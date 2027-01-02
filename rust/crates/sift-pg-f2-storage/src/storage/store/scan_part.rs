use super::op_dispatch::{
    cmap_direct_col as sift_cmap_direct_col, pdel_has as sift_pdel_idx_has,
    pdel_may_hit as sift_pdel_idx_may_hit_granule,
};
use super::scan_filter::{store_filter_part_init, store_granule_prune_impl};
use super::scan_rows::{granule_batch, part_order_granules};
use super::scan_views::{store_part_dicts_answer, store_scan_init_phys};
use super::types::{
    CRowVis, CSiftF2ColMap, CSiftPartRead, CSiftStorePart, CSiftStoreScan, SIFT_GDESC_ALL_FROZEN, SIFT_GVIS_PER_ROW,
    SIFT_GVIS_SETTLED, SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_TAIL_BACKED, cd_att_bit, pg_check_interrupts,
    pin_gdir, run_store, scan_mask_empty,
};
use crate::abi::consts::SIFT_CD_ATT_TID_REMAP;
use crate::f2::storage::abi::structs::{CColView, CSiftF2PartPin, CSiftF2Store, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::build::scan::sift_f2_bound_excludes;
use crate::f2::storage::build::scan::types::{CScanBatchView, CSiftF2GranOffer};
use crate::f2::storage::l0::delvec::api::sift_dv_mask64;
use crate::f2::storage::part::pin_scan::sift_f2_exc_has;
use crate::f2::storage::part::vis::{
    sift_vis_granule_inserts_settled, sift_vis_part_inserts_settled, sift_vis_snap_xmin,
};
use crate::storage::store::pg::{
    pg_col_delta_granule, pg_exc_blocks_pred, pg_pin_dv_granule, pg_pin_ensure_read_page, pg_pin_exc,
    pg_pin_open_and_attach, pg_pin_release, pg_pin_tidx, pg_pin_zones, pg_pin_zones_for_phys, sift_store_mvcc,
};
use core::ffi::{c_int, c_void};
use core::mem::offset_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::dlist;
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgMemCtx};
fn table_row_vis(p: &CSiftStorePart, r: u16) -> Result<bool, SiftError> {
    unsafe {
        let pv = p.view();
        let gb = pv.read.buffer()?;
        if !super::op_dispatch_scan::visible_row(&mut p.scan_mut().tvis, gb, pv.px, u64::from(r))? {
            return Ok(false);
        }
        let tids = pv.read.view(0, 0, usize::from(gb.nrows)).tids;
        Ok(!sift_pdel_idx_has(pv.sv.staged_px, tids[usize::from(r)]))
    }
}
#[inline]
fn gran_remaps_tids(p: &CSiftStorePart, g: u32) -> Result<bool, SiftError> {
    if !p.has_col_delta {
        return Ok(false);
    }
    unsafe {
        let pv = p.view();
        if pv.sv.delta.is_none() {
            return Ok(true);
        }
        let pin = p.pin.as_mut().ok_or_else(|| SiftError::invariant(super::types_scan::ERR_MISSING_PART_PIN))?;
        let gm = pg_col_delta_granule(pv.sv.delta, pv.entry, pin, g)?;
        Ok(gm.as_ref().is_some_and(|gmr| (gmr.attnum_bloom & cd_att_bit(SIFT_CD_ATT_TID_REMAP)) != 0))
    }
}
pub(crate) fn store_part_att_bloom(p: &CSiftStorePart, want_bloom: u64) -> Result<u64, SiftError> {
    unsafe {
        if !p.has_col_delta || want_bloom == 0 {
            return Ok(0);
        }
        let pv = p.view();
        let view_ptr = if !pv.scan.view.is_null() {
            pv.scan.view
        } else {
            crate::host::sift_col_delta_scan_view(pv.scan.delta.cast()).cast()
        };
        let (tv, ver) = if let Some(view) = view_ptr.as_ref() {
            (crate::host::sift_col_delta_view_tail(&*view_ptr.cast(), pv.entry), view.manifest_version)
        } else {
            (None, 0)
        };
        let mut tvis = pv.scan.tvis;
        sift_pg_table::leaf::cd_exec::cdi_part_att_bloom_try(
            pv.sv.rel,
            pv.entry,
            tv,
            pv.desc,
            &mut *(&raw mut tvis).cast(),
            ver,
            want_bloom,
        )
    }
}
fn index_granule_vis(p: &CSiftStorePart) {
    unsafe {
        let pv = p.view();
        run_store(Some(pv.sv.rel), (), || {
            let gb = pv.read.buffer()?;
            let dead = pg_pin_dv_granule(pv.sv.rel, &mut *gb.pin, gb.granule_id)?;
            {
                let pr = p.read_mut();
                pr.any_dead = dead.is_some_and(|dv| {
                    sift_dv_mask64(ptr::from_ref(dv).cast(), pv.sv.snap.as_ptr(), pr.dead.as_mut_ptr()) > 0
                });
            }
            let pend_hit = if pv.px.is_none() {
                false
            } else if gran_remaps_tids(p, gb.granule_id)? {
                true
            } else {
                let tids = pg_pin_tidx(pv.sv.rel, &*gb.pin)?;
                let entry = &tids[gb.granule_id as usize];
                pv.px.is_some_and(|px| sift_pdel_idx_may_hit_granule(px, entry))
            };
            p.read_mut().pend_hit = pend_hit;
            Ok(())
        });
    }
}
fn index_row_vis(p: &CSiftStorePart, r: u16) -> Result<bool, SiftError> {
    unsafe {
        let pv = p.view();
        let ru = usize::from(r);
        let dead = pv.read.any_dead && ((pv.read.dead[ru >> 6] >> (ru & 63)) & 1) != 0;
        let pend = pv.read.pend_hit && sift_pdel_idx_has(pv.px, pv.read.view(0, 0, ru + 1).tids[ru]);
        Ok(!dead && !pend)
    }
}
pub(crate) static TABLE_VIS: CRowVis = CRowVis { granule: None, row: table_row_vis };
pub(crate) static INDEX_VIS: CRowVis = CRowVis { granule: Some(index_granule_vis), row: index_row_vis };
#[inline]
pub(crate) fn is_table_scan(s: &CSiftStoreScan) -> bool {
    ptr::eq(s.vis, &raw const TABLE_VIS)
}
pub(crate) fn pending_index(
    s: &CSiftStoreScan,
    part_id: u64,
    pd_head: u32,
) -> Result<Option<PgRef<'_, sift_abi::HostPendingIndex>>, SiftError> {
    let sv = unsafe { s.view() };
    {
        super::op_dispatch_scan::pending_index(
            sv.rel,
            sv.snap,
            sv.staged_px.map(|x| x),
            part_id,
            u64::from(pd_head),
            is_table_scan(s),
        )
    }
}
pub(crate) fn tid_excludes(s: &CSiftStoreScan, has_cd: bool, tid_min: u64, tid_max: u64) -> bool {
    let o = unsafe { s.view().opts };
    o.tid_range
        && (crate::host::bindings().agg.sift_f2_tid_range_excludes)(o.tid_lo, o.tid_hi, has_cd, tid_min, tid_max)
}
pub(crate) fn store_part_phys_impl<'a>(
    store: &CSiftF2Store,
    map: Option<&CSiftF2ColMap>,
    cx: Option<McxtRef<'a>>,
) -> Result<Option<sift_pg_base::pg::PgSlice<'a, i16>>, SiftError> {
    let (store, map) = (store, map);
    unsafe {
        let Some(map) = map else {
            return Ok(None);
        };
        let ncols = store.ncols.max(0) as usize;
        let phys =
            sift_pg_base::pg::mem::alloc_typed_in::<i16>(sift_pg_base::pg::mem::context_ptr(cx), ncols.max(1), false)?;
        for leaf in 0..ncols {
            let c = sift_cmap_direct_col(Some(map), leaf as i32) as i16;
            phys.add(leaf).write(c);
        }
        Ok(sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(phys, ncols)))
    }
}
pub(crate) fn part_read_begin(p: &mut CSiftStorePart) -> Result<(), SiftError> {
    unsafe {
        let s = &*p.s;
        let (scx, ncols, ncheck) = (s.cx, s.view().store.ncols.max(0) as usize, s.ncheck.max(1) as usize);
        let g = PgMemCtx::growing(McxtRef::from_raw(scx), c"sift f2 store scan part")?;
        let pcx = g.mcxt().as_ptr();
        let r = sift_pg_base::pg::mem::alloc_typed_in::<CSiftPartRead>(pcx, 1, true)?;
        let gg = PgMemCtx::growing(g.mcxt(), c"sift f2 store scan granule")?;
        let views = sift_pg_base::pg::mem::alloc_typed_in::<CColView>(pcx, ncols.max(1), true)?;
        let active = sift_pg_base::pg::mem::alloc_typed_in::<c_int>(pcx, ncheck, false)?;
        (*r).gcx = gg.into_raw();
        (*r).views = views;
        (*r).active = active;
        p.cx = g.into_raw();
        p.r = r;
        Ok(())
    }
}
pub(super) fn part_open_pin(p: &mut CSiftStorePart, replay: Option<ReplayRef<'_>>) -> Result<(), SiftError> {
    unsafe {
        part_read_begin(p)?;
        let (rel, store, d, part_id, table_mode, has_gsink, has_bound, pcx) = {
            let s = &*p.s;
            let sv = s.view();
            (
                sv.rel,
                sv.store,
                &*p.d,
                (*p.e).part_id as u32,
                is_table_scan(s),
                !sv.opts.gran_sink.is_null(),
                !sv.opts.bound.is_null(),
                &*p.cx,
            )
        };
        let pin = pg_pin_open_and_attach(p, rel, store, d, part_id)?.as_ptr();
        store_scan_init_phys(p)?;
        if table_mode
            && let Some(offer) = replay.and_then(|r| (*r.as_ptr()).offer)
            && store_part_dicts_answer(p, offer)?
        {
            p.started = true;
            return Ok(());
        }
        if has_gsink {
            pg_pin_ensure_read_page(&mut *pin)?;
        }
        let nspans = {
            let s = p.scan_mut();
            let pr = p.read_mut();
            super::op_dispatch_scan::granule_spans(rel, &*(*pin).part_ptr(), &s.f, &s.ks, &s.plan, &mut pr.spans, pcx)
        }?;
        {
            let pr = p.read_mut();
            pr.nspans = nspans;
            pr.g = if pr.nspans > 0 { (*pr.spans.items)[0] } else { 0 };
        }
        if !store_filter_part_init(p)? {
            p.read_mut().nspans = 0;
        }
        if has_bound {
            part_order_granules(p)?;
        }
        p.started = true;
        Ok(())
    }
}
pub(crate) fn store_granule_answered_impl(p: &mut CSiftStorePart, g: u32) -> Result<bool, SiftError> {
    unsafe {
        let pv = p.view();
        let s = pv.scan;
        let o = pv.sv.opts;
        let (rel, npreds) = (pv.sv.rel, o.npreds);
        if o.gran_sink.is_null() || !is_table_scan(s) || !o.bridge.is_null() {
            return Ok(false);
        }
        let patch_p = pg_col_delta_granule(pv.sv.delta, pv.entry, p.pin_mut()?, g)?;
        let remapped = p.has_col_delta
            && (pv.sv.delta.is_none()
                || patch_p.is_some_and(|pp| (pp.attnum_bloom & cd_att_bit(SIFT_CD_ATT_TID_REMAP)) != 0));
        if let Some(staged) = pv.sv.staged_px {
            if remapped {
                return Ok(false);
            }
            let tidx_p = pg_pin_tidx(rel, p.pin_mut()?)?;
            let te = &tidx_p[g as usize];
            if sift_pdel_idx_may_hit_granule(staged, te) {
                return Ok(false);
            }
        }
        let exc_slice = pg_pin_exc(rel, p.pin_mut()?)?;
        let store = pv.sv.store;
        let phys_s = pv.read.view(0, store.ncols.max(0) as usize, 0).phys;
        for (k, pr) in pv.sv.preds.iter().enumerate() {
            let col = pr.col;
            let (leaf, zones) = pg_pin_zones_for_phys(rel, p.pin_mut()?, phys_s, col)?;
            let zptr = if zones.is_empty() { ptr::null() } else { zones.as_ptr().add(g as usize) };
            let exc_blk = if leaf < 0 {
                true
            } else {
                let cdef = pv.sv.schema.and_then(|sv| sv.col(col as usize));
                pg_exc_blocks_pred(rel, p.pin_mut()?, pv.part()?, cdef.map(|d| d), pr, exc_slice, g, leaf)?
            };
            s.offer_zones.add(k).write(zptr.cast());
            s.offer_exceptions.add(k).write(exc_blk);
        }
        let dv_p = pg_pin_dv_granule(rel, p.pin_mut()?, g)?;
        let pend_hit = if let Some(px) = pv.px {
            if remapped {
                true
            } else {
                let tidx_p = pg_pin_tidx(rel, p.pin_mut()?)?;
                let te = &tidx_p[g as usize];
                sift_pdel_idx_may_hit_granule(px, te)
            }
        } else {
            false
        };
        let gd = pin_gdir(pv.pin()?, g);
        let settled = !s.tvis.serializable
            && sift_store_mvcc(&*o.snap)
            && sift_vis_granule_inserts_settled(&*p.d.cast(), gd, sift_vis_snap_xmin(o.snap));
        let offer = CSiftF2GranOffer {
            rel: rel.as_ptr(),
            part: pv.pin()?.part_ptr(),
            desc: p.d.cast(),
            schema: store.schema.cast(),
            g,
            gd,
            dead: dv_p.map_or(ptr::null(), |dv| ptr::from_ref(dv).cast()),
            snap: o.snap,
            preds: o.preds.cast(),
            psets: s.psets.cast(),
            npreds,
            decided: s.offer_decided.cast_const(),
            zones: s.offer_zones.cast(),
            exceptions: s.offer_exceptions.cast_const(),
            pend_hit,
            patch: patch_p.map_or(ptr::null(), |p| ptr::from_ref(p).cast()),
            patch_attno: store.leaf_attno.cast_const(),
            px: p.px,
            vis: if settled { SIFT_GVIS_SETTLED } else { SIFT_GVIS_PER_ROW as u32 },
            phys: pv.read.phys,
            rows_pass: false,
        };
        super::op_dispatch_scan::offer_granule(o, &offer)
    }
}
pub(crate) fn part_give_back_pin(p: &mut CSiftStorePart) {
    unsafe {
        run_store(None, (), || super::op_dispatch_scan::prefetch_close(p));
        let pin = p.pin;
        if !pin.is_null() {
            crate::storage::root::stor::gbuf::pin_slot_detach(&mut *(&raw mut (*p).pin_slot).cast());
            (*pin).ext_holds -= 1;
            pg_pin_release(PgRef::from_raw(pin));
        }
    }
}
pub(crate) fn part_release_pin(p: &mut CSiftStorePart) {
    unsafe {
        if p.r.is_null() {
            return;
        }
        part_give_back_pin(p);
        let cx = p.cx;
        let _ = super::op_dispatch::delete_context(cx);
        p.cx = ptr::null_mut();
        p.r = ptr::null_mut();
    }
}
pub(crate) fn part_release_granule(p: &mut CSiftStorePart) {
    unsafe {
        if p.r.is_null() {
            return;
        }
        let gb = core::mem::replace(&mut p.read_mut().gb, ptr::null_mut());
        if let Some(buffer) = PgRef::from_raw(gb) {
            (*gb).ext_holds -= 1;
            run_store(None, (), || super::op_dispatch_scan::unref_buffer(buffer));
        }
        let ncols = (*p.s).view().store.ncols.max(0) as usize;
        let r = p.read_mut();
        r.view_mut(0, ncols).views.fill(sift_pg_base::zero::FromZeros::new_zeroed());
        let _ = super::op_dispatch::reset_context(r.gcx);
    }
}
fn part_next_granule_id(p: &CSiftStorePart) -> Result<Option<u32>, SiftError> {
    unsafe {
        let r = p.read_mut();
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
                let cn_next = crate::storage::store::filter::next_candidate(&r.cands, r.g)?;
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
fn granule_wanted(p: &mut CSiftStorePart, g: u32) -> Result<bool, SiftError> {
    unsafe {
        let p_mut = p as *mut CSiftStorePart;
        let p = &*p_mut;
        let pv = p.view();
        let o = pv.sv.opts;
        let gd = *pin_gdir(pv.pin()?, g);
        let remapped = gran_remaps_tids(p, g)?;
        let wanted = if o.bridge.is_null() || remapped {
            true
        } else {
            let tidx_p = pg_pin_tidx(pv.sv.rel, p.pin_mut()?)?;
            let (tmin, tmax, bloom) = {
                let te = &tidx_p[g as usize];
                (te.tid_min, te.tid_max, te.blk_bloom)
            };
            super::op_dispatch_scan::bridge_matches(&mut *o.bridge.cast_mut(), tmin, tmax, bloom)?
        };
        if !o.bridge_seen.is_null() {
            *o.bridge_seen += 1;
        }
        if !wanted && !o.bridge_skipped.is_null() {
            *o.bridge_skipped += 1;
        }
        if !o.router.is_null() {
            let ro_wanted = super::op_dispatch_scan::router_wants(
                &mut *o.router.cast_mut().cast(),
                pv.pin()?.desc.get().part_gen,
                u64::from(g),
            )?;
            if !ro_wanted {
                return Ok(false);
            }
        }
        Ok(wanted && !tid_excludes(pv.scan, remapped, gd.tid_min, gd.tid_max))
    }
}
pub(super) struct Replay<'a> {
    pub offer: Option<&'a super::scan::DictOffer<'a>>,
    pub scan: PgRef<'a, CSiftStoreScan>,
    pub emit: &'a mut dyn FnMut(&crate::host::CF2Batch) -> Result<(), SiftError>,
}
type ReplayRef<'a> = PgRef<'a, Replay<'a>>;
impl CScanBatchView {
    pub(super) fn batch(&self) -> &crate::host::CF2Batch {
        unsafe { &*ptr::from_ref(self).cast() }
    }
}
pub(super) unsafe extern "C" fn part_replay_cb(
    arg: *mut c_void,
    host: *const c_void,
    pin: *mut CSiftF2PartPin,
    g: u32,
) {
    unsafe {
        let replay = &mut *arg.cast::<Replay<'_>>();
        let scan = replay.scan;
        let s = scan.as_ptr();
        run_store(None, (), || {
            let current = (*pin).desc.get();
            let desc = core::ptr::from_ref(&current).cast::<CSiftPartDesc>();
            let handle = part_new(&scan, &*host.cast(), &*desc, None)?;
            let p = handle.as_ptr();
            part_read_begin(&mut *p)?;
            let (rel, store, part_id) = ((*(*s).o).rel, (*s).store, (*pin).part_id);
            let _ = pg_pin_open_and_attach(&mut *p, &*rel, &*store, &*desc, part_id)?;
            store_scan_init_phys(&mut *p)?;
            let _ = store_filter_part_init(&mut *p)?;
            {
                let pr = &mut *(*p).r;
                pr.nspans = 1;
                pr.spans.items = pr.spans.local.as_mut_ptr();
                (*pr.spans.items)[0] = g;
                (*pr.spans.items)[1] = g + 1;
                pr.g = g;
                (*p).started = true;
            }
            (*s).replaying = true;
            let mut b = CScanBatchView::default();
            while store_part_next_impl(&handle, &mut b, None)? {
                (replay.emit)(b.batch())?;
            }
            (*s).replaying = false;
            part_close(&handle);
            Ok(())
        });
    }
}
fn part_handed_over(p: &mut CSiftStorePart, g: u32, replay: ReplayRef<'_>) -> Result<bool, SiftError> {
    unsafe {
        let p_mut = p as *mut CSiftStorePart;
        let p = &*p_mut;
        let pv = p.view();
        let o = pv.sv.opts;
        if o.pinwin.is_null() {
            return Ok(false);
        }
        let mut eligible = o.bridge.is_null() && !pv.scan.tvis.serializable && sift_store_mvcc(&*pv.scan.tvis.snap);
        if eligible && p.has_col_delta {
            eligible = pv.sv.delta.is_some() && pg_col_delta_granule(pv.sv.delta, pv.entry, p.pin_mut()?, g)?.is_none();
        }
        if eligible && (pv.px.is_some() || pv.sv.staged_px.is_some()) {
            let tidx_p = pg_pin_tidx(pv.sv.rel, p.pin_mut()?)?;
            let te = &tidx_p[g as usize];
            if pv.px.is_some_and(|px| sift_pdel_idx_may_hit_granule(px, te))
                || pv.sv.staged_px.is_some_and(|px| sift_pdel_idx_may_hit_granule(px, te))
            {
                eligible = false;
            }
        }
        if eligible {
            let frozen = (pin_gdir(pv.pin()?, g).flags & SIFT_GDESC_ALL_FROZEN) != 0;
            let settled = pv.scan.tvis.snap_xmin != 0
                && sift_vis_part_inserts_settled(&pv.pin()?.desc.get(), pv.scan.tvis.snap_xmin);
            eligible = frozen || settled;
        }
        super::op_dispatch_scan::take_pin(
            PgRef::from_raw(o.pinwin.cast()).ok_or_else(|| SiftError::invariant("missing pin window"))?,
            pv.sv.rel,
            &*pv.sv.store.schema,
            pv.entry,
            p.pin_mut()?,
            u64::from(g),
            eligible,
            replay,
        )
    }
}
fn bound_excludes(p: &CSiftStorePart, g: u32) -> Result<bool, SiftError> {
    unsafe {
        let pv = p.view();
        let o = pv.sv.opts;
        if o.bound.is_null() || !((*o.bound).active) {
            return Ok(false);
        }
        let nc = pv.sv.store.ncols.max(0) as usize;
        let leaf = pv.read.view(0, nc, 0).phys.map_or(o.bound_leaf, |ps| c_int::from(ps[o.bound_leaf as usize]));
        if leaf < 0 {
            return Ok(false);
        }
        let zbase = pg_pin_zones(pv.sv.rel, p.pin_mut()?, leaf)?;
        if zbase.is_empty() {
            return Ok(false);
        }
        let exc_p = pg_pin_exc(pv.sv.rel, p.pin_mut()?)?;
        let has_exc = sift_f2_exc_has(exc_p.as_ptr().cast(), exc_p.len() as c_int, g, leaf);
        let z = zbase.as_ptr().add(g as usize);
        if !sift_f2_bound_excludes(o.bound.cast(), z, has_exc) {
            return Ok(false);
        }
        if pv.sv.delta.is_none() && p.has_col_delta {
            return Ok(false);
        }
        if pv.sv.delta.is_none() {
            return Ok(true);
        }
        let patch_p = pg_col_delta_granule(pv.sv.delta, pv.entry, p.pin_mut()?, g)?;
        let Some(patch_p) = patch_p else {
            return Ok(true);
        };
        let bloom = (*patch_p).attnum_bloom;
        let attno = pv.sv.leaf_attno[o.bound_leaf as usize];
        Ok((bloom & cd_att_bit(attno)) == 0)
    }
}
pub(super) fn granule_load(p: &mut CSiftStorePart, g: u32, replay: Option<ReplayRef<'_>>) -> Result<bool, SiftError> {
    unsafe {
        let p_mut = p as *mut CSiftStorePart;
        let p = &*p_mut;
        let pv = p.view();
        let o = pv.sv.opts;
        let mask = if o.row_mask.is_null() {
            ptr::null::<u64>()
        } else {
            let rm_rows = super::op_dispatch_scan::row_mask(&*o.row_mask.cast(), pv.desc.part_gen, u64::from(g))?;
            sift_pg_base::pg::borrow::PgRefOpt::as_ptr(rm_rows).cast_const()
        };
        let (offered, answered) = super::op_dispatch_scan::prefetch_offered(p.read_mut(), g)?;
        if offered && answered {
            return Ok(false);
        }
        p.read_mut().row_mask = mask;
        let nrows = pin_gdir(pv.pin()?, g).nrows as usize;
        if (!mask.is_null() && scan_mask_empty(crate::guard::opt_slice(mask, nrows.div_ceil(64)), nrows))
            || bound_excludes(p, g)?
        {
            return Ok(false);
        }
        let np = pv.sv.preds.len();
        let pr = &*p.r;
        let dec = (!pr.decided.is_null()).then(|| crate::guard::opt_slice_mut(pr.decided, np));
        let exc = (!pr.exceptions.is_null()).then(|| crate::guard::opt_slice_mut(pr.exceptions, np));
        let res = store_granule_prune_impl(&mut *p_mut, g, true, dec, exc)?;
        if res != 0 {
            return Ok(false);
        }
        if np > 0 {
            sift_pg_base::guard::copy_opt((*p.r).decided, pv.scan.offer_decided, np);
        }
        if mask.is_null() && !offered && store_granule_answered_impl(&mut *p_mut, g)? {
            return Ok(false);
        }
        if !o.grans.is_null() && !pv.scan.replaying {
            (*o.grans).scanned += 1;
        }
        if mask.is_null()
            && let Some(replay) = replay
            && part_handed_over(&mut *p_mut, g, replay)?
        {
            return Ok(false);
        }
        let gb =
            super::op_dispatch_scan::open_buffer(pv.sv.rel, pv.sv.store, p.pin_mut()?, &*(*p.r).gcx, u64::from(g))?;
        let gb = gb.as_ptr();
        p.read_mut().gb = gb;
        (*gb).ext_holds += 1;
        if let Some(delta) = pv.sv.delta {
            super::op_dispatch_scan::attach_delta(delta, pv.entry, &mut *gb)?;
        }
        Ok(true)
    }
}
fn part_load_granule(part: &PgRef<'_, CSiftStorePart>, replay: Option<ReplayRef<'_>>) -> Result<bool, SiftError> {
    let part = *part;
    unsafe {
        let p = part.as_ptr();
        if !(*p).started {
            part_open_pin(&mut *p, replay)?;
        }
        let mut loaded = false;
        while !(*p).r.is_null() {
            let Some(g) = part_next_granule_id(&*p)? else {
                break;
            };
            pg_check_interrupts()?;
            let need_pf = {
                let pr = (*p).view().read;
                pr.order.is_null() && (pr.pf_span < pr.span || (pr.pf_span == pr.span && g >= pr.pf_g))
            };
            if need_pf {
                super::op_dispatch_scan::prefetch_window(&mut *p, g)?;
            }
            if !(*p).remote_pf.is_null() {
                super::op_dispatch_scan::prefetch_advance(&mut *p, g)?;
            }
            if granule_wanted(&mut *p, g)? && granule_load(&mut *p, g, replay)? {
                loaded = true;
                break;
            }
        }
        let o = (*(*p).s).view().opts;
        if !o.gran_flush.is_null() {
            let sink = super::types_scan::Flush::from_raw(o.gran_flush, o.gran_arg);
            super::op_dispatch_scan::finish_sink(&sink)?;
        }
        if !loaded {
            part_release_pin(&mut *p);
        }
        Ok(loaded)
    }
}
pub(super) fn store_part_next_impl(
    part: &PgRef<'_, CSiftStorePart>,
    b: &mut CScanBatchView,
    replay: Option<ReplayRef<'_>>,
) -> Result<bool, SiftError> {
    let part = *part;
    unsafe {
        part_release_granule(&mut *part.as_ptr());
        while part_load_granule(&part, replay)? {
            if granule_batch(&mut *part.as_ptr(), b)? {
                return Ok(true);
            }
            part_release_granule(&mut *part.as_ptr());
        }
    }
    Ok(false)
}
pub(crate) fn part_close(part: &PgRef<'_, CSiftStorePart>) {
    let part = *part;
    unsafe {
        let p = part.as_ptr();
        dlist::unlink(&raw mut (*p).node);
        part_release_granule(&mut *p);
        part_release_pin(&mut *p);
        drop(sift_pg_base::pg::PgBox::from_raw(p.cast::<OwnedStorePart>()));
    }
}
pub(crate) fn dlist_foreach_parts(s: &CSiftStoreScan, mut f: impl FnMut(PgRef<'_, CSiftStorePart>)) {
    unsafe {
        dlist::for_each(&raw const s.live, |node| {
            if let Some(part) = PgRef::from_raw(node.byte_sub(offset_of!(CSiftStorePart, node)).cast()) {
                f(part);
            }
        });
    }
}
pub(crate) unsafe extern "C" fn scan_pins_gone_cb(arg: *mut c_void) {
    unsafe { dlist_foreach_parts(&*arg.cast::<CSiftStoreScan>(), |p| part_give_back_pin(&mut *p.as_ptr())) };
}
#[repr(C)]
struct OwnedStorePart {
    part: CSiftStorePart,
    desc: CSiftPartDesc,
}
pub(crate) fn part_new<'a>(
    scan: &PgRef<'a, CSiftStoreScan>,
    e: &'a CSiftPartitionEntry,
    d: &CSiftPartDesc,
    px: Option<PgRef<'a, sift_abi::HostPendingIndex>>,
) -> Result<PgRef<'a, CSiftStorePart>, SiftError> {
    let scan = *scan;
    unsafe {
        let s = scan.as_ptr();
        let (scx, view, rel) = ((*s).cx, (*s).view, (*(*s).o).rel);
        let owned = sift_pg_base::pg::mem::alloc_typed_in::<OwnedStorePart>(scx, 1, true)?;
        (*owned).desc = *d;
        let p = &raw mut (*owned).part;
        let tail = view
            .cast::<sift_pg_table::types::CSiftPlanSnapshot>()
            .as_ref()
            .and_then(|v| crate::host::sift_col_delta_view_tail(v, e));
        let has_cd = if let Some(tail) = tail {
            tail.has_col_delta
        } else if view.is_null() && (e.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
            (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0
        } else {
            super::op_dispatch_scan::has_delta(&*rel, e)?
        };
        (*p).s = s;
        (*p).e = e;
        (*p).d = &raw mut (*owned).desc;
        (*p).px = px.map_or(ptr::null(), |index| index.as_ptr());
        (*p).has_col_delta = has_cd;
        dlist::push_first(&raw mut (*s).live, &raw mut (*p).node);
        PgRef::from_raw(p).ok_or_else(|| SiftError::invariant("missing scan part"))
    }
}
