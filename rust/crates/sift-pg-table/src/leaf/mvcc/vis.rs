use crate::leaf::mvcc::*;
use sift_pg_base::zero::FromZeros;
pub unsafe fn vis_failed_inserts(gb: *const c_void, sel: *const u64) -> u16 {
    unsafe {
        let g = &*gb.cast::<CSiftF2GranuleBuf>();
        let ins_failed = |x: u32| -> bool { xid_is_normal(x) && sift_f2_pg_xid_flags(x) == 0 };
        if g.is_single_xact {
            return if ins_failed(g.single_xmin) {
                g.nrows.saturating_sub(cnt_sel(sel))
            } else {
                0
            };
        }
        let (mut last, mut lf, mut n) = (0u32, false, 0u16);
        for r in 0..usize::from(g.nrows) {
            if (*sel.add(r / 64) & (1u64 << (r % 64))) != 0 {
                continue;
            }
            let xm = (*g.vers.add(r)).xmin;
            if xm != last {
                last = xm;
                lf = ins_failed(last);
            }
            n += u16::from(lf);
        }
        n
    }
}
pub unsafe fn vis_deletes_try(
    v: *mut c_void,
    gb: *mut c_void,
    pdel: *const c_void,
    sel: *mut u64,
    out: *mut u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let vr = &mut *v.cast::<CSiftTblVis>();
        let g = &*gb.cast::<CSiftF2GranuleBuf>();
        let stype = snap_type_of(vr.snap);
        let fast = stype == SNAPSHOT_MVCC && !vr.serializable;
        let dirty = stype == SNAPSHOT_DIRTY;
        let ds = if dirty {
            dsave(vr.snap)
        } else {
            DirtySnap::default()
        };
        let res = (|| -> Result<u16, SiftError> {
            let dvg = if g.pin.is_null() {
                ptr::null()
            } else {
                pin_dv_granule_res(vr.rel, g.pin.cast(), g.granule_id)?
            };
            if !dvg.is_null() && fast {
                let mut del = [0u64; SIFT_DV_MASK_WORDS];
                if sift_dv_mask64(dvg, vr.snap, del.as_mut_ptr()) > 0 {
                    for w in 0..SIFT_DV_MASK_WORDS {
                        *sel.add(w) &= !del[w];
                    }
                }
            } else if !dvg.is_null() {
                for r in 0..usize::from(g.nrows) {
                    if (*sel.add(r / 64) & (1u64 << (r % 64))) != 0
                        && dv_dead_res(vr, dvg, r as u16)?
                    {
                        *sel.add(r / 64) &= !(1u64 << (r % 64));
                    }
                }
            }
            let px = pdel.cast::<CSiftPendDelIndex>();
            if !px.is_null() && !g.pin.is_null() {
                let tidx = pin_tidx_res(vr.rel, g.pin.cast())?;
                let ti = &*tidx.add(g.granule_id as usize);
                if pdel_idx_may_hit_granule(&*px, ti) {
                    let tids = gbuf_tids_res(gb.cast())?;
                    for r in 0..usize::from(g.nrows) {
                        if (*sel.add(r / 64) & (1u64 << (r % 64))) != 0
                            && pdel_idx_has(px, *tids.add(r))
                        {
                            *sel.add(r / 64) &= !(1u64 << (r % 64));
                        }
                    }
                }
            }
            Ok(cnt_sel(sel))
        })();
        if dirty {
            drest(vr.snap, ds);
        }
        *out = res?;
        Ok(())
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
pub unsafe fn vis_dirty_point_try(
    v: *mut c_void,
    gb: *mut c_void,
    row: u16,
    entry: *const c_void,
    mut mver: u64,
    retry_out: &mut bool,
    vis_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let vr = &mut *v.cast::<CSiftTblVis>();
        let tids = gbuf_tids_res(gb.cast())?;
        let tid = *tids.add(usize::from(row));
        *retry_out = false;
        *vis_out = false;
        if !dirty_ins_res(vr, gb.cast(), row, entry.cast(), tid)? {
            return Ok(());
        }
        if !entry_current_inner(vr.rel, entry.cast(), mver, &mut mver)? {
            *retry_out = true;
            return Ok(());
        }
        let mut guarded = false;
        (sift_rs_r3_horizon_read_guard(vr.rel, &mut guarded))?;
        let dead = {
            let _hg = HorizonGuard {
                rel: vr.rel,
                guarded,
            };
            if guarded {
                if !entry_current_inner(vr.rel, entry.cast(), mver, &mut mver)? {
                    *retry_out = true;
                    false
                } else {
                    dirty_dead_res(vr, gb.cast(), row, entry.cast(), 0, tid)?
                }
            } else {
                dirty_dead_res(vr, gb.cast(), row, entry.cast(), 0, tid)?
            }
        };
        if !*retry_out && !dead {
            if !entry_current_inner(vr.rel, entry.cast(), mver, &mut mver)? {
                *retry_out = true;
            } else {
                *vis_out = true;
            }
        }
        Ok(())
    }
}
pub unsafe fn gbuf_tid_at(gb: *mut c_void, row: u16) -> u64 {
    unsafe {
        gbuf_tids_res(gb.cast())
            .map(|p| *p.add(usize::from(row)))
            .unwrap_or(0)
    }
}
pub unsafe fn predicate_scan_try(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_f2_pg_ser_op_try(rel, snap.cast(), 0, 2, ptr::null_mut(), err) }
}
pub unsafe fn pdel_build_in_try(
    vis: *mut c_void,
    part_id: u64,
    pd_head: u32,
    cx: *mut sift_abi::HostMemCtx,
    idx_out: &mut *mut c_void,
    bytes_out: &mut usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let vr = &*vis.cast::<CSiftTblVis>();
        let old = sift_r3_mcxt_switch(cx);
        let res = pending_index_head_res(vr.rel, part_id, pd_head, vr.snap);
        sift_r3_mcxt_switch(old);
        let ix = res?;
        let bytes = if ix.is_null() {
            64
        } else {
            let mask = ((*ix.cast::<CSiftPendDelIndex>()).mask) as usize;
            64 + size_of::<CSiftPendDelIndex>() + (mask + 1) * size_of::<u64>()
        };
        *idx_out = ix;
        *bytes_out = bytes;
        Ok(())
    }
}
struct PageFiltCtx {
    vb: u32,
    want: *const u64,
    seen: *mut u64,
    vis: *mut CSiftTblVis,
    pdel: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
    err: Option<SiftError>,
}
unsafe extern "C" fn filt_gran_cb(
    gb: *mut CSiftF2GranuleBuf,
    e: *const CSiftPartitionEntry,
    t: *const CSiftPartTailView,
    arg: *mut c_void,
) -> bool {
    unsafe {
        let f = &mut *arg.cast::<PageFiltCtx>();
        let res = (|| -> Result<(), SiftError> {
            let mut ix = ptr::null();
            sift_rs_mv_page_pdel_get(
                f.pdel,
                (*e).part_id,
                (*t).pd_head,
                f.vis.cast(),
                f.cx,
                &mut ix,
            )?;
            let (vr, g) = (&*f.vis, &*gb);
            if snap_type_of(vr.snap) == SNAPSHOT_MVCC
                && !g.pin.is_null()
                && ins_all_vis(vr, &*g)
                && pin_dv_granule_res(vr.rel, g.pin.cast(), g.granule_id)?.is_null()
            {
                let tidx = pin_tidx_res(vr.rel, g.pin.cast())?;
                let ti = &*tidx.add(g.granule_id as usize);
                let px = ix.cast::<CSiftPendDelIndex>();
                if (px.is_null() || !pdel_idx_may_hit_granule(&*px, ti))
                    && sift_rs_f2_dense_vblock_mark(ti.tid_min, ti.tid_max, g.nrows, f.vb, f.seen)
                {
                    return Ok(());
                }
            }
            let tids = gbuf_tids_res(gb)?;
            for (r, &tid) in sift_pg_base::guard::opt_slice(tids, usize::from(g.nrows))
                .iter()
                .enumerate()
            {
                let off = (tid & 0xFFFF) as u32;
                if (tid >> 16) != u64::from(f.vb) || off == 0 || off > SIFT_TBL_ROWS_PER_VBLOCK {
                    continue;
                }
                let bit = (off - 1) as usize;
                if ((*f.want.add(bit / 64)) & (1u64 << (bit % 64))) == 0 {
                    continue;
                }
                if row_vis_res(f.vis, gb, r as u16, ix.cast(), ptr::null(), 0)? {
                    *f.seen.add(bit / 64) |= 1u64 << (bit % 64);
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
    vis: *mut c_void,
    vb: u32,
    offmask: *mut u64,
    pdel: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<(), SiftError> {
    let vr = unsafe { &mut *vis.cast::<CSiftTblVis>() };
    let mut visible = [0u64; SIFT_TBL_OFFMASK_WORDS];
    let mut f = PageFiltCtx {
        vb,
        want: offmask,
        seen: visible.as_mut_ptr(),
        vis: vr,
        pdel,
        cx,
        err: None,
    };
    let lo = u64::from(vb) << 16;
    unsafe { crate::leaf::serializable_check(vr.rel, vr.snap.cast(), lo, 3) }?;
    let store = store_open_impl(vr.rel)?;
    unsafe {
        visit_granules_res(
            vr.rel,
            store,
            lo,
            lo | 0xFFFF,
            filt_gran_cb as *const c_void,
            (&raw mut f).cast(),
        )?;
    }
    if let Some(e) = f.err {
        return Err(e);
    }
    for (w, &vis_w) in visible.iter().enumerate() {
        unsafe { *offmask.add(w) &= vis_w };
    }
    Ok(())
}
struct PtVisCtx {
    vis: *mut CSiftTblVis,
    vis_ok: bool,
    err: Option<SiftError>,
}
unsafe extern "C" fn chk_vis_cb(
    _rel: *mut c_void,
    tid: u64,
    loc: *const CSiftF2Loc,
    arg: *mut c_void,
) {
    unsafe {
        let p = &mut *arg.cast::<PtVisCtx>();
        let v = p.vis;
        sift_f2_pg_point(c"sift-fetch-located".as_ptr());
        let l = &*loc;
        let res = if snap_type_of((*v).snap) == SNAPSHOT_DIRTY {
            match dirty_ins_res(v, l.gb.cast(), l.row, &l.entry, tid) {
                Ok(true) => {
                    dirty_dead_res(v, l.gb.cast(), l.row, &l.entry, l.captured_version, tid)
                        .map(|d| !d)
                }
                Ok(false) => Ok(false),
                Err(e) => Err(e),
            }
        } else {
            row_vis_res(
                v,
                l.gb.cast(),
                l.row,
                ptr::null(),
                &l.entry,
                l.captured_version,
            )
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
#[derive(Debug)]
pub struct LocateVisibleResArgs<'a0, 'a1> {
    pub rel: *mut sift_abi::HostRel,
    pub store_slot: &'a0 mut *mut c_void,
    pub tid: u64,
    pub vis: *mut c_void,
    pub hold_gb: bool,
    pub loc_p: *mut c_void,
    pub mver: *mut u64,
    pub waiting: &'a1 mut bool,
    pub packed_p: *mut c_void,
}
pub unsafe fn locate_visible_res(
    LocateVisibleResArgs {
        rel,
        store_slot,
        tid,
        vis,
        hold_gb,
        loc_p,
        mver,
        waiting,
        packed_p,
    }: LocateVisibleResArgs<'_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let vr = &mut *vis.cast::<CSiftTblVis>();
        let loc = loc_p.cast::<CSiftF2Loc>();
        let mut p = PtVisCtx {
            vis: vr,
            vis_ok: false,
            err: None,
        };
        *waiting = false;
        let stype = snap_type_of(vr.snap);
        if stype != SNAPSHOT_ANY {
            let (mut xm, mut cm, mut hs, mut sc) = (0u32, 0u32, false, 0u64);
            if sift_stage_find_delete(rel, tid, &mut xm, &mut cm, &mut hs, &mut sc)
                && chg_vis(vr, xm, cm, false)?
            {
                if stype == SNAPSHOT_DIRTY {
                    sift_f2_pg_snap_set_dirty(vr.snap.cast(), 0, 0, 0);
                }
                return Ok(false);
            }
        }
        let store = store_open_impl(rel)?.cast::<c_void>();
        *store_slot = store;
        let mut found = locate_checked_packed_res(
            rel,
            store.cast(),
            tid,
            chk_vis_cb as *const c_void,
            (&raw mut p).cast(),
            packed_p,
            loc,
            mver,
        )?;
        if let Some(e) = p.err.take() {
            return Err(e);
        }
        if !found {
            if snap_type_of(vr.snap) == SNAPSHOT_DIRTY {
                if sift_tbl_f2_wait_staged(rel, tid, vr.snap) {
                    *waiting = true;
                    return Ok(true);
                }
                found = locate_checked_packed_res(
                    rel,
                    store.cast(),
                    tid,
                    chk_vis_cb as *const c_void,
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
#[derive(Debug)]
pub struct LocateVisibleTryArgs<'a0, 'a1, 'a2> {
    pub rel: *mut sift_abi::HostRel,
    pub store: &'a0 mut *mut c_void,
    pub tid: u64,
    pub vis: *mut c_void,
    pub hold_gb: bool,
    pub loc: *mut c_void,
    pub mver: *mut u64,
    pub waiting: &'a1 mut bool,
    pub packed: *mut c_void,
    pub ok_out: &'a2 mut bool,
}
pub unsafe fn locate_visible_try(
    LocateVisibleTryArgs {
        rel,
        store,
        tid,
        vis,
        hold_gb,
        loc,
        mver,
        waiting,
        packed,
        ok_out,
    }: LocateVisibleTryArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    let ok = unsafe {
        locate_visible_res(LocateVisibleResArgs {
            rel,
            store_slot: store,
            tid,
            vis,
            hold_gb,
            loc_p: loc,
            mver,
            waiting,
            packed_p: packed,
        })?
    };
    *ok_out = ok;
    Ok(())
}
pub unsafe fn tuple_satisfies_try(
    rel: *mut sift_abi::HostRel,
    slot: *mut sift_abi::HostSlot,
    snap: *mut sift_abi::HostSnap,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut store = store_open_impl(rel)?.cast::<c_void>();
    let tid = unsafe { sift_f2_pg_slot_tid(slot) };
    let mut v: CSiftTblVis = FromZeros::new_zeroed();
    let mut loc: CSiftF2Loc = FromZeros::new_zeroed();
    let mut wait = false;
    unsafe { sift_r3_stage_flush(rel) }?;
    unsafe { crate::leaf::serializable_check(rel, snap.cast(), tid, 3) }?;
    unsafe { sift_rs_tbl_f2_vis_begin((&raw mut v).cast(), rel, snap) };
    let ok = unsafe {
        locate_visible_res(LocateVisibleResArgs {
            rel,
            store_slot: &mut store,
            tid,
            vis: (&raw mut v).cast(),
            hold_gb: false,
            loc_p: (&raw mut loc).cast(),
            mver: ptr::null_mut(),
            waiting: &mut wait,
            packed_p: ptr::null_mut(),
        })?
    };
    if ok && !wait {
        unsafe { sift_f2_gbuf_unref(loc.gb) };
    }
    unsafe { *ok_out = ok };
    Ok(())
}
