use crate::leaf::mvcc::*;
pub fn vis_failed_inserts(g: &CSiftF2GranuleBuf, sel: &[u64; SIFT_DV_MASK_WORDS]) -> u16 {
    let ins_failed = |x: u32| -> bool { xid_is_normal(x) && sift_f2_pg_xid_flags(x) == 0 };
    if g.is_single_xact {
        return if ins_failed(g.single_xmin) { g.nrows.saturating_sub(cnt_sel(sel)) } else { 0 };
    }
    let mut last = 0u32;
    let mut lf = false;
    let mut n = 0u16;
    let vers = unsafe { crate::views::TableScanView::from_ref(g).vers };
    for (r, rv) in vers.iter().enumerate() {
        if (sel[r / 64] & (1u64 << (r % 64))) != 0 {
            continue;
        }
        let xm = rv.xmin;
        if xm != last {
            last = xm;
            lf = ins_failed(last);
        }
        n += u16::from(lf);
    }
    n
}
pub fn vis_deletes_try(
    vr: &mut CSiftTblVis,
    g: &CSiftF2GranuleBuf,
    pdel: Option<&CSiftPendDelIndex>,
    sel: &mut [u64; SIFT_DV_MASK_WORDS],
) -> Result<u16, sift_host::SiftError> {
    unsafe {
        let nrows = usize::from(g.nrows);
        let stype = snap_type_of(&*vr.snap);
        let fast = stype == SNAPSHOT_MVCC && !vr.serializable;
        let dirty = stype == SNAPSHOT_DIRTY;
        let ds = if dirty { dsave(&*vr.snap) } else { (0, 0, 0) };
        let res = (|| -> Result<u16, SiftError> {
            if let Some(dvg) = pin_dv_granule_res(&*vr.rel, g)? {
                if fast {
                    let mut del = [0u64; SIFT_DV_MASK_WORDS];
                    if sift_dv_mask64(dvg, vr.snap, del.as_mut_ptr()) > 0 {
                        for (word, deleted) in sel.iter_mut().zip(del) {
                            *word &= !deleted;
                        }
                    }
                } else {
                    for r in 0..nrows {
                        if (sel[r / 64] & (1u64 << (r % 64))) != 0 && dv_dead_res(vr, dvg, r as u16)? {
                            sel[r / 64] &= !(1u64 << (r % 64));
                        }
                    }
                }
            }
            if let Some(px) = pdel
                && !g.pin.is_null()
            {
                let ti = pin_tidx_res(&*vr.rel, g)?;
                if pdel_idx_may_hit_granule(px, ti) {
                    let tids = sift_r3_gbuf_tids(g)?;
                    for (r, &tid) in tids.iter().enumerate() {
                        if (sel[r / 64] & (1u64 << (r % 64))) != 0 && pdel_idx_has(px, tid) {
                            sel[r / 64] &= !(1u64 << (r % 64));
                        }
                    }
                }
            }
            Ok(cnt_sel(sel))
        })();
        if dirty {
            drest(&*vr.snap, ds);
        }
        res
    }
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
pub(crate) fn dirty_point(
    vr: &mut CSiftTblVis,
    gb: &CSiftF2GranuleBuf,
    row: u16,
    entry: &CSiftPartitionEntry,
    mut mver: u64,
) -> Result<DirtyPoint, SiftError> {
    unsafe {
        let tid = sift_r3_gbuf_tids(gb)?[usize::from(row)];
        if mver == 0 {
            return Ok(DirtyPoint::Retry(tid));
        }
        if !dirty_ins_res(vr, gb, row, entry, tid)? {
            return Ok(DirtyPoint::Hidden);
        }
        let rel = &*vr.rel;
        let current = |ver: &mut u64| entry_current_inner(rel, ptr::from_ref(entry).cast(), *ver, ver);
        if !current(&mut mver)? {
            return Ok(DirtyPoint::Retry(tid));
        }
        let mut guarded = false;
        { sift_rs_r3_horizon_read_guard(rel, &mut guarded) }?;
        let dead = {
            let _hg = HorizonGuard { rel: vr.rel, guarded };
            if guarded && !current(&mut mver)? {
                return Ok(DirtyPoint::Retry(tid));
            }
            dirty_dead_res(vr, gb, row, entry, 0, tid)?
        };
        Ok(if dead {
            DirtyPoint::Hidden
        } else if current(&mut mver)? {
            DirtyPoint::Visible
        } else {
            DirtyPoint::Retry(tid)
        })
    }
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
}
fn filt_gran_cb(
    buffer: &sift_abi::handles::SiftF2GranuleBuf,
    e: &CSiftPartitionEntry,
    pd_head: u32,
    f: &mut PageFiltCtx<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let gb = buffer.as_ptr().cast::<CSiftF2GranuleBuf>();
        let ix = f.pdel.get(e.part_id, pd_head, f.vis, f.cx)?;
        let (vr, g) = (&mut *f.vis, &*gb);
        if snap_type_of(&*vr.snap) == SNAPSHOT_MVCC
            && !g.pin.is_null()
            && ins_all_vis(vr, g)
            && pin_dv_granule_res(&*vr.rel, g)?.is_none()
        {
            let ti = pin_tidx_res(&*vr.rel, g)?;
            if ix.is_none_or(|px| !pdel_idx_may_hit_granule(px, ti))
                && sift_rs_f2_dense_vblock_mark(ti.tid_min, ti.tid_max, g.nrows, f.vb, f.seen)
            {
                return Ok(());
            }
        }
        for (r, &tid) in sift_r3_gbuf_tids(g)?.iter().enumerate() {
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
    }
}
pub fn filter_page_visit_try(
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
    let store = store_open_impl(unsafe { &*rel })?.as_ptr();
    let mut f = PageFiltCtx { vb, want: offmask, seen: &mut visible, vis: vr, pdel, cx };
    unsafe {
        visit_granules_res(&*rel, &*store, lo, lo | 0xFFFF, &mut |gb, entry, pd_head| {
            filt_gran_cb(gb, entry, pd_head, &mut f)
        })?;
    }
    for (word, seen) in offmask.iter_mut().zip(visible) {
        *word &= seen;
    }
    Ok(())
}
fn check_visibility(v: &mut CSiftTblVis, tid: u64, l: &CSiftF2Loc) -> Result<bool, SiftError> {
    unsafe {
        sift_f2_pg_point(c"sift-fetch-located")?;
        let res = if snap_type_of(&*v.snap) == SNAPSHOT_DIRTY {
            match dirty_ins_res(v, &*l.gb.cast(), l.row, &l.entry, tid) {
                Ok(true) => dirty_dead_res(v, &*l.gb.cast(), l.row, &l.entry, l.captured_version, tid).map(|d| !d),
                Ok(false) => Ok(false),
                Err(e) => Err(e),
            }
        } else {
            row_vis_res(v, &*l.gb.cast(), l.row, RowDeletes::Entry(&l.entry, l.captured_version))
        };
        sift_f2_pg_gate(SIFT_F2_GATE_LOCATE_VISIBLE)?;
        res
    }
}
pub fn locate_visible_res<'r>(
    rel: &'r sift_abi::HostRel,
    store_slot: &mut &'r crate::types::CSiftF2Store,
    tid: u64,
    vis: &RefCell<CSiftTblVis>,
    hold_gb: bool,
    loc: &mut CSiftF2Loc,
    out: (&mut u64, &mut bool, Option<&mut dyn PackedHit>),
) -> Result<bool, SiftError> {
    let (mver, waiting, mut packed_p) = out;
    unsafe {
        let mut vis_ok = false;
        *waiting = false;
        let snap = vis.borrow().snap;
        let snap = &*snap;
        let stype = snap_type_of(snap);
        if stype != SNAPSHOT_ANY {
            if let Some(del) = sift_stage_find_delete(rel, tid)
                && chg_vis(&mut vis.borrow_mut(), del.xmax, del.cmax, false)?
            {
                if stype == SNAPSHOT_DIRTY {
                    snap_set_dirty(snap, 0, 0, 0);
                }
                return Ok(false);
            }
        }
        let store = &*store_open_impl(rel)?.as_ptr();
        *store_slot = store;
        let mut found = locate_checked_packed_res(
            rel,
            store,
            tid,
            Some(&mut |l| {
                vis_ok = check_visibility(&mut vis.borrow_mut(), tid, l)?;
                Ok(())
            }),
            packed_p.as_mut().map(|p| &mut **p as &mut dyn PackedHit),
            &mut *loc,
            Some(mver),
        )?;

        if !found {
            if stype == SNAPSHOT_DIRTY {
                if sift_tbl_f2_wait_staged(rel, tid, snap)? {
                    *waiting = true;
                    return Ok(true);
                }
                found = locate_checked_packed_res(
                    rel,
                    store,
                    tid,
                    Some(&mut |l| {
                        vis_ok = check_visibility(&mut vis.borrow_mut(), tid, l)?;
                        Ok(())
                    }),
                    None,
                    &mut *loc,
                    Some(mver),
                )?;

                if !found {
                    return Ok(false);
                }
            } else {
                return Ok(false);
            }
        }
        if packed_p.is_some_and(|p| p.found()) {
            return Ok(true);
        }
        if !vis_ok {
            sift_f2_gbuf_unref(&*(*loc).gb.cast());
            (*loc).gb = ptr::null_mut();
        } else if hold_gb {
            hold_location(&*loc)?;
        }
        Ok(vis_ok)
    }
}
pub fn tuple_satisfies_try(
    rel: &sift_abi::HostRel,
    slot: &sift_abi::HostSlot,
    snap: &sift_abi::HostSnap,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut store = &*store_open_impl(rel)?.as_ptr();
        let tid = sift_f2_pg_slot_tid(slot);
        let mut v: CSiftTblVis = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut loc: CSiftF2Loc = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut wait = false;
        { sift_r3_stage_flush(rel) }?;
        crate::leaf::ser_op(rel, crate::leaf::Serializable::Page(snap, tid))?;
        sift_rs_tbl_f2_vis_begin(&mut v, rel, snap)?;
        let ok =
            locate_visible_res(rel, &mut store, tid, &RefCell::new(v), false, &mut loc, (&mut 0, &mut wait, None))?;
        if ok && !wait {
            sift_f2_gbuf_unref(&*loc.gb.cast());
        }
        Ok(ok)
    }
}
