use crate::leaf::mvcc::*;
pub unsafe fn vis_failed_inserts(g: &CSiftF2GranuleBuf, sel: &[u64; SIFT_DV_MASK_WORDS]) -> u16 {
    let ins_failed = |x: u32| -> bool { xid_is_normal(x) && unsafe { sift_f2_pg_xid_flags(x) } == 0 };
    if g.is_single_xact {
        return if ins_failed(g.single_xmin) { g.nrows.saturating_sub(cnt_sel(sel)) } else { 0 };
    }
    let mut last = 0u32;
    let mut lf = false;
    let mut n = 0u16;
    for r in 0..usize::from(g.nrows) {
        if (sel[r / 64] & (1u64 << (r % 64))) != 0 {
            continue;
        }
        let xm = unsafe { (*g.vers.add(r)).xmin };
        if xm != last {
            last = xm;
            lf = ins_failed(last);
        }
        n += u16::from(lf);
    }
    n
}
pub unsafe fn vis_deletes_try(
    vr: &mut CSiftTblVis,
    g: &CSiftF2GranuleBuf,
    pdel: Option<&CSiftPendDelIndex>,
    sel: &mut [u64; SIFT_DV_MASK_WORDS],
) -> Result<u16, sift_host::SiftError> {
    let (pin, granule, nrows) = (g.pin, g.granule_id, usize::from(g.nrows));
    let stype = unsafe { snap_type_of(&*vr.snap) };
    let fast = stype == SNAPSHOT_MVCC && !vr.serializable;
    let dirty = stype == SNAPSHOT_DIRTY;
    let ds = if dirty { unsafe { dsave(&*vr.snap) } } else { DirtySnap::default() };
    let res = (|| -> Result<u16, SiftError> {
        let dvg =
            if pin.is_null() { ptr::null() } else { unsafe { pin_dv_granule_res(&*vr.rel, pin.cast(), granule)? } };
        if let Some(dvg) = unsafe { dvg.as_ref() } {
            if fast {
                let mut del = [0u64; SIFT_DV_MASK_WORDS];
                if unsafe { sift_dv_mask64(dvg, vr.snap, del.as_mut_ptr()) } > 0 {
                    for (word, deleted) in sel.iter_mut().zip(del) {
                        *word &= !deleted;
                    }
                }
            } else {
                for r in 0..nrows {
                    if (sel[r / 64] & (1u64 << (r % 64))) != 0 && unsafe { dv_dead_res(vr, dvg, r as u16)? } {
                        sel[r / 64] &= !(1u64 << (r % 64));
                    }
                }
            }
        }
        if let Some(px) = pdel
            && !pin.is_null()
        {
            let tidx = unsafe { pin_tidx_res(&*vr.rel, pin.cast())? };
            let ti = unsafe { &*tidx.add(granule as usize) };
            if pdel_idx_may_hit_granule(px, ti) {
                let tids = unsafe { gbuf_tids_res(g)? };
                for (r, &tid) in tids.iter().enumerate() {
                    if (sel[r / 64] & (1u64 << (r % 64))) != 0 && unsafe { pdel_idx_has(px, tid) } {
                        sel[r / 64] &= !(1u64 << (r % 64));
                    }
                }
            }
        }
        Ok(cnt_sel(sel))
    })();
    if dirty {
        unsafe { drest(&*vr.snap, ds) };
    }
    res
}
struct HorizonGuard {
    rel: *mut sift_abi::HostRel,
    guarded: bool,
}
impl Drop for HorizonGuard {
    fn drop(&mut self) {
        if self.guarded {
            unsafe { sift_horizon_read_unguard(self.rel, true) };
        }
    }
}
pub(crate) enum DirtyPoint {
    Visible,
    Hidden,
    Retry(u64),
}
pub(crate) unsafe fn dirty_point(
    vr: &mut CSiftTblVis,
    gb: &CSiftF2GranuleBuf,
    row: u16,
    entry: &CSiftPartitionEntry,
    mut mver: u64,
) -> Result<DirtyPoint, SiftError> {
    let tid = unsafe { gbuf_tids_res(gb)?[usize::from(row)] };
    if mver == 0 {
        return Ok(DirtyPoint::Retry(tid));
    }
    if !unsafe { dirty_ins_res(vr, gb, row, entry, tid)? } {
        return Ok(DirtyPoint::Hidden);
    }
    let rel = unsafe { &*vr.rel };
    let current = |ver: &mut u64| entry_current_inner(rel, ptr::from_ref(entry).cast(), *ver, ver);
    if !current(&mut mver)? {
        return Ok(DirtyPoint::Retry(tid));
    }
    let mut guarded = false;
    unsafe { sift_rs_r3_horizon_read_guard(vr.rel, &mut guarded) }?;
    let dead = {
        let _hg = HorizonGuard { rel: vr.rel, guarded };
        if guarded && !current(&mut mver)? {
            return Ok(DirtyPoint::Retry(tid));
        }
        unsafe { dirty_dead_res(vr, gb, row, entry, 0, tid)? }
    };
    Ok(if dead {
        DirtyPoint::Hidden
    } else if current(&mut mver)? {
        DirtyPoint::Visible
    } else {
        DirtyPoint::Retry(tid)
    })
}
pub fn predicate_scan_try(rel: &sift_abi::HostRel, snap: &sift_abi::HostSnap) -> Result<(), SiftError> {
    ser_op(rel, crate::leaf::Serializable::Relation(snap)).map(|_| ())
}
struct PageFiltCtx<'a> {
    vb: u32,
    want: &'a [u64; SIFT_TBL_OFFMASK_WORDS],
    seen: &'a mut [u64; SIFT_TBL_OFFMASK_WORDS],
    vis: &'a mut CSiftTblVis,
    pdel: &'a mut crate::f2::mvcc::SiftTblPagePdelRs,
    cx: sift_pg_base::pg::McxtRef<'a>,
    err: Option<SiftError>,
}
unsafe extern "C" fn filt_gran_cb(
    gb: *mut CSiftF2GranuleBuf,
    e: *const CSiftPartitionEntry,
    t: *const CSiftPartTailView,
    arg: *mut c_void,
) -> bool {
    unsafe {
        let f = &mut *arg.cast::<PageFiltCtx<'_>>();
        let res = (|| -> Result<(), SiftError> {
            let ix = f.pdel.get((*e).part_id, (*t).pd_head, f.vis, f.cx)?;
            let (vr, g) = (&mut *f.vis, &*gb);
            if snap_type_of(&*vr.snap) == SNAPSHOT_MVCC
                && !g.pin.is_null()
                && ins_all_vis(vr, g)
                && pin_dv_granule_res(&*vr.rel, g.pin.cast(), g.granule_id)?.is_null()
            {
                let tidx = pin_tidx_res(&*vr.rel, g.pin.cast())?;
                let ti = &*tidx.add(g.granule_id as usize);
                if ix.is_none_or(|px| !pdel_idx_may_hit_granule(px, ti))
                    && sift_rs_f2_dense_vblock_mark(ti.tid_min, ti.tid_max, g.nrows, f.vb, f.seen)
                {
                    return Ok(());
                }
            }
            for (r, &tid) in gbuf_tids_res(g)?.iter().enumerate() {
                let off = (tid & 0xFFFF) as u32;
                if (tid >> 16) != u64::from(f.vb) || off == 0 || off > SIFT_TBL_ROWS_PER_VBLOCK {
                    continue;
                }
                let bit = (off - 1) as usize;
                if (f.want[bit / 64] & (1u64 << (bit % 64))) == 0 {
                    continue;
                }
                if row_vis_res(vr, g, r as u16, RowDeletes::Pending(ix))? {
                    f.seen[bit / 64] |= 1u64 << (bit % 64);
                }
            }
            Ok(())
        })();
        if let Err(e) = res {
            f.err = Some(e);
            return true;
        }
        false
    }
}
pub unsafe fn filter_page_visit_try(
    vr: &mut CSiftTblVis,
    vb: u32,
    offmask: &mut [u64; SIFT_TBL_OFFMASK_WORDS],
    pdel: &mut crate::f2::mvcc::SiftTblPagePdelRs,
    cx: sift_pg_base::pg::McxtRef<'_>,
) -> Result<(), SiftError> {
    let mut visible = [0u64; SIFT_TBL_OFFMASK_WORDS];
    let lo = u64::from(vb) << 16;
    unsafe { crate::leaf::ser_op(&*vr.rel, crate::leaf::Serializable::Page(&*vr.snap, lo)) }?;
    let rel = vr.rel;
    let store = store_open_impl(rel)?;
    let mut f = PageFiltCtx { vb, want: offmask, seen: &mut visible, vis: vr, pdel, cx, err: None };
    unsafe {
        visit_granules_res(&*rel, store, lo, lo | 0xFFFF, (filt_gran_cb as *const u8).cast(), (&raw mut f).cast())?;
    }
    if let Some(e) = f.err {
        return Err(e);
    }
    for (word, seen) in offmask.iter_mut().zip(visible) {
        *word &= seen;
    }
    Ok(())
}
struct PtVisCtx<'a> {
    vis: &'a RefCell<CSiftTblVis>,
    vis_ok: bool,
    err: Option<SiftError>,
}
unsafe extern "C" fn chk_vis_cb(_rel: *mut c_void, tid: u64, loc: *const CSiftF2Loc, arg: *mut c_void) {
    unsafe {
        let p = &mut *arg.cast::<PtVisCtx<'_>>();
        let v = &mut *p.vis.borrow_mut();
        sift_f2_pg_point(c"sift-fetch-located".as_ptr());
        let l = &*loc;
        let res = if snap_type_of(&*v.snap) == SNAPSHOT_DIRTY {
            match dirty_ins_res(v, &*l.gb.cast(), l.row, &l.entry, tid) {
                Ok(true) => dirty_dead_res(v, &*l.gb.cast(), l.row, &l.entry, l.captured_version, tid).map(|d| !d),
                Ok(false) => Ok(false),
                Err(e) => Err(e),
            }
        } else {
            row_vis_res(v, &*l.gb.cast(), l.row, RowDeletes::Entry(&l.entry, l.captured_version))
        };
        match res {
            Ok(ok) => p.vis_ok = ok,
            Err(e) => {
                p.vis_ok = false;
                p.err = Some(e);
            }
        }
        sift_f2_pg_gate(SIFT_F2_GATE_LOCATE_VISIBLE);
    }
}
pub unsafe fn locate_visible_res(
    rel: &sift_abi::HostRel,
    store_slot: &mut *mut c_void,
    tid: u64,
    vis: &RefCell<CSiftTblVis>,
    hold_gb: bool,
    loc: *mut CSiftF2Loc,
    out: (*mut u64, *mut bool, *mut CSiftF2PackedTry),
) -> Result<bool, SiftError> {
    let (mver, waiting, packed_p) = out;
    unsafe {
        *waiting = false;
        let snap = vis.borrow().snap;
        let snap = &*snap;
        let stype = snap_type_of(snap);
        if stype != SNAPSHOT_ANY {
            let (mut xm, mut cm, mut hs, mut sc) = (0u32, 0u32, false, 0u64);
            if sift_stage_find_delete(rel.as_ptr(), tid, &mut xm, &mut cm, &mut hs, &mut sc)
                && chg_vis(&mut vis.borrow_mut(), xm, cm, false)?
            {
                if stype == SNAPSHOT_DIRTY {
                    sift_f2_pg_snap_set_dirty(snap.as_ptr().cast(), 0, 0, 0);
                }
                return Ok(false);
            }
        }
        let store = store_open_impl(rel.as_ptr())?.cast();
        *store_slot = store;
        let mut p = PtVisCtx { vis, vis_ok: false, err: None };
        let mut found = locate_checked_packed_res(
            rel,
            store.cast(),
            tid,
            (chk_vis_cb as *const u8).cast(),
            (&raw mut p).cast(),
            packed_p.cast(),
            loc,
            mver,
        )?;
        if let Some(e) = p.err.take() {
            return Err(e);
        }
        if !found {
            if stype == SNAPSHOT_DIRTY {
                if sift_tbl_f2_wait_staged(rel, tid, snap) {
                    *waiting = true;
                    return Ok(true);
                }
                found = locate_checked_packed_res(
                    rel,
                    store.cast(),
                    tid,
                    (chk_vis_cb as *const u8).cast(),
                    (&raw mut p).cast(),
                    ptr::null_mut(),
                    loc,
                    mver,
                )?;
                if let Some(e) = p.err.take() {
                    return Err(e);
                }
                if !found {
                    return Ok(false);
                }
            } else {
                return Ok(false);
            }
        }
        if !packed_p.is_null() && (*packed_p.cast::<CSiftF2PackedTry>()).found {
            return Ok(true);
        }
        if !p.vis_ok {
            sift_f2_gbuf_unref((*loc).gb);
            (*loc).gb = ptr::null_mut();
        } else if hold_gb {
            let held = hold_gbuf_try((*loc).gb)?;
            (*loc).gb = held;
        }
        Ok(p.vis_ok)
    }
}
pub unsafe fn tuple_satisfies_try(
    rel: &sift_abi::HostRel,
    slot: &sift_abi::HostSlot,
    snap: &sift_abi::HostSnap,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut store = store_open_impl(rel.as_ptr())?.cast();
    let tid = sift_f2_pg_slot_tid(slot);
    let mut v: CSiftTblVis = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut loc: CSiftF2Loc = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut wait = false;
    unsafe { sift_r3_stage_flush(rel.as_ptr()) }?;
    crate::leaf::ser_op(rel, crate::leaf::Serializable::Page(snap, tid))?;
    sift_rs_tbl_f2_vis_begin(&mut v, rel, snap);
    let ok = unsafe {
        locate_visible_res(
            rel,
            &mut store,
            tid,
            &RefCell::new(v),
            false,
            (&raw mut loc).cast(),
            (ptr::null_mut(), &mut wait, ptr::null_mut()),
        )?
    };
    if ok && !wait {
        unsafe { sift_f2_gbuf_unref(loc.gb) };
    }
    unsafe { *ok_out = ok };
    Ok(())
}
