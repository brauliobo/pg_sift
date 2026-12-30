use crate::leaf::mvcc::*;
pub unsafe fn vis_failed_inserts(gb: *const CSiftF2GranuleBuf, sel: *const u64) -> u16 {
    let g = unsafe { &*gb.cast::<CSiftF2GranuleBuf>() };
    let sel = unsafe { sift_pg_base::guard::opt_slice(sel, SIFT_DV_MASK_WORDS) };
    let ins_failed =
        |x: u32| -> bool { xid_is_normal(x) && unsafe { sift_f2_pg_xid_flags(x) } == 0 };
    if g.is_single_xact {
        return if ins_failed(g.single_xmin) {
            g.nrows.saturating_sub(cnt_sel(sel))
        } else {
            0
        };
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
    v: *mut CSiftTblVis,
    gb: *mut CSiftF2GranuleBuf,
    pdel: *const CSiftPendDelIndex,
    sel: *mut u64,
    out: *mut u16,
) -> Result<(), sift_host::SiftError> {
    let vr = unsafe { &mut *v.cast::<CSiftTblVis>() };
    let g = unsafe { &*gb };
    let (pin, granule, nrows) = (g.pin, g.granule_id, usize::from(g.nrows));
    let stype = unsafe { snap_type_of(vr.snap) };
    let fast = stype == SNAPSHOT_MVCC && !vr.serializable;
    let dirty = stype == SNAPSHOT_DIRTY;
    let ds = if dirty {
        unsafe { dsave(vr.snap) }
    } else {
        DirtySnap::default()
    };
    let res = (|| -> Result<u16, SiftError> {
        let dvg = if pin.is_null() {
            ptr::null()
        } else {
            unsafe { pin_dv_granule_res(vr.rel, pin.cast(), granule)? }
        };
        let sel = unsafe { sift_pg_base::guard::opt_slice_mut(sel, SIFT_DV_MASK_WORDS) };
        if !dvg.is_null() && fast {
            let mut del = [0u64; SIFT_DV_MASK_WORDS];
            if unsafe { sift_dv_mask64(dvg, vr.snap, del.as_mut_ptr()) } > 0 {
                for (word, deleted) in sel.iter_mut().zip(del) {
                    *word &= !deleted;
                }
            }
        } else if !dvg.is_null() {
            for r in 0..nrows {
                if (sel[r / 64] & (1u64 << (r % 64))) != 0
                    && unsafe { dv_dead_res(vr, dvg, r as u16)? }
                {
                    sel[r / 64] &= !(1u64 << (r % 64));
                }
            }
        }
        let px = pdel.cast::<CSiftPendDelIndex>();
        if !px.is_null() && !pin.is_null() {
            let tidx = unsafe { pin_tidx_res(vr.rel, pin.cast())? };
            let ti = unsafe { &*tidx.add(granule as usize) };
            if pdel_idx_may_hit_granule(unsafe { &*px }, ti) {
                let tids = unsafe { gbuf_tids_res(gb.cast())? };
                for (r, &tid) in unsafe { sift_pg_base::guard::opt_slice(tids, nrows) }
                    .iter()
                    .enumerate()
                {
                    if (sel[r / 64] & (1u64 << (r % 64))) != 0 && unsafe { pdel_idx_has(px, tid) } {
                        sel[r / 64] &= !(1u64 << (r % 64));
                    }
                }
            }
        }
        Ok(cnt_sel(sel))
    })();
    if dirty {
        unsafe { drest(vr.snap, ds) };
    }
    unsafe { *out = res? };
    Ok(())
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
    v: *mut CSiftTblVis,
    gb: *mut c_void,
    row: u16,
    entry: *const c_void,
    mut mver: u64,
    retry_out: &mut bool,
    vis_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let vr = unsafe { &mut *v.cast::<CSiftTblVis>() };
    let tids = unsafe { gbuf_tids_res(gb.cast())? };
    let tid = unsafe { *tids.add(usize::from(row)) };
    *retry_out = false;
    *vis_out = false;
    if !unsafe { dirty_ins_res(vr, gb.cast(), row, entry.cast(), tid)? } {
        return Ok(());
    }
    if !entry_current_inner(vr.rel, entry.cast(), mver, &mut mver)? {
        *retry_out = true;
        return Ok(());
    }
    let mut guarded = false;
    unsafe { sift_rs_r3_horizon_read_guard(vr.rel, &mut guarded) }?;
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
                unsafe { dirty_dead_res(vr, gb.cast(), row, entry.cast(), 0, tid)? }
            }
        } else {
            unsafe { dirty_dead_res(vr, gb.cast(), row, entry.cast(), 0, tid)? }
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
) -> Result<(), SiftError> {
    ser_op(rel, snap.cast(), 0, 2).map(|_| ())
}
pub unsafe fn pdel_build_in_try(
    vis: *mut CSiftTblVis,
    part_id: u64,
    pd_head: u32,
    cx: *mut sift_abi::HostMemCtx,
    idx_out: &mut *mut c_void,
    bytes_out: &mut usize,
) -> Result<(), sift_host::SiftError> {
    let vr = unsafe { &*vis.cast::<CSiftTblVis>() };
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
    let res = unsafe { pending_index_head_res(vr.rel, part_id, pd_head, vr.snap) };
    drop(_old_mcxt);
    let ix = res?;
    let bytes = if ix.is_null() {
        64
    } else {
        let mask = unsafe { (*ix.cast::<CSiftPendDelIndex>()).mask } as usize;
        64 + size_of::<CSiftPendDelIndex>() + (mask + 1) * size_of::<u64>()
    };
    *idx_out = ix;
    *bytes_out = bytes;
    Ok(())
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
                f.pdel.cast(),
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
    vis: *mut CSiftTblVis,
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
            (filt_gran_cb as *const u8).cast(),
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
pub unsafe fn locate_visible_res(
    rel: *mut sift_abi::HostRel,
    store_slot: &mut *mut c_void,
    tid: u64,
    vis: *mut CSiftTblVis,
    hold_gb: bool,
    loc_p: *mut CSiftF2Loc,
    out: (*mut u64, *mut bool, *mut CSiftF2PackedTry),
) -> Result<bool, SiftError> {
    let (mver, waiting, packed_p) = out;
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
        let store = store_open_impl(rel)?.cast();
        *store_slot = store;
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
            if snap_type_of(vr.snap) == SNAPSHOT_DIRTY {
                if sift_tbl_f2_wait_staged(rel, tid, vr.snap) {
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
    rel: *mut sift_abi::HostRel,
    slot: *mut sift_abi::HostSlot,
    snap: *mut sift_abi::HostSnap,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut store = store_open_impl(rel)?.cast();
    let tid = unsafe { sift_f2_pg_slot_tid(slot) };
    let mut v: CSiftTblVis = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut loc: CSiftF2Loc = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut wait = false;
    unsafe { sift_r3_stage_flush(rel) }?;
    unsafe { crate::leaf::serializable_check(rel, snap.cast(), tid, 3) }?;
    unsafe { sift_rs_tbl_f2_vis_begin((&raw mut v).cast(), rel, snap) };
    let ok = unsafe {
        locate_visible_res(
            rel,
            &mut store,
            tid,
            (&raw mut v).cast(),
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
