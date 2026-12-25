use super::*;

pub(crate) unsafe fn vis_failed_inserts(gb: *const c_void, sel: *const u64) -> u16 {
    let g = unsafe { &*gb.cast::<CSiftF2GranuleBuf>() };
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
        if (unsafe { *sel.add(r / 64) } & (1u64 << (r % 64))) != 0 {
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

pub(crate) unsafe fn vis_deletes_try(
    v: *mut c_void,
    gb: *mut c_void,
    pdel: *const c_void,
    sel: *mut u64,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let vr = unsafe { &mut *v.cast::<CSiftTblVis>() };
        let g = unsafe { &*gb.cast::<CSiftF2GranuleBuf>() };
        let stype = unsafe { snap_type_of(vr.snap) };
        let fast = stype == SNAPSHOT_MVCC && !vr.serializable;
        let dirty = stype == SNAPSHOT_DIRTY;
        let ds = if dirty {
            unsafe { dsave(vr.snap) }
        } else {
            DirtySnap::default()
        };
        let res = (|| -> Result<u16, SiftError> {
            let dvg = if g.pin.is_null() {
                ptr::null()
            } else {
                unsafe { pin_dv_granule_res(vr.rel, g.pin.cast(), g.granule_id)? }
            };
            if !dvg.is_null() && fast {
                let mut del = [0u64; SIFT_DV_MASK_WORDS];
                if unsafe { sift_dv_mask64(dvg, vr.snap, del.as_mut_ptr()) } > 0 {
                    for w in 0..SIFT_DV_MASK_WORDS {
                        unsafe { *sel.add(w) &= !del[w] };
                    }
                }
            } else if !dvg.is_null() {
                for r in 0..usize::from(g.nrows) {
                    if (unsafe { *sel.add(r / 64) } & (1u64 << (r % 64))) != 0
                        && unsafe { dv_dead_res(vr, dvg, r as u16)? }
                    {
                        unsafe { *sel.add(r / 64) &= !(1u64 << (r % 64)) };
                    }
                }
            }
            let px = pdel.cast::<CSiftPendDelIndex>();
            if !px.is_null() && !g.pin.is_null() {
                let tidx = unsafe { pin_tidx_res(vr.rel, g.pin.cast())? };
                let ti = unsafe { &*tidx.add(g.granule_id as usize) };
                if pdel_idx_may_hit_granule(unsafe { &*px }, ti) {
                    let tids = unsafe { gbuf_tids_res(gb.cast())? };
                    for r in 0..usize::from(g.nrows) {
                        if (unsafe { *sel.add(r / 64) } & (1u64 << (r % 64))) != 0
                            && unsafe { pdel_idx_has(px, *tids.add(r)) }
                        {
                            unsafe { *sel.add(r / 64) &= !(1u64 << (r % 64)) };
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
    })
}

struct HorizonGuard {
    rel: *mut c_void,
    guarded: bool,
}

impl Drop for HorizonGuard {
    fn drop(&mut self) {
        if self.guarded {
            unsafe { sift_horizon_read_unguard(self.rel, true) };
        }
    }
}

pub(crate) unsafe fn vis_dirty_point_try(
    v: *mut c_void,
    gb: *mut c_void,
    row: u16,
    entry: *const c_void,
    mut mver: u64,
    retry_out: *mut bool,
    vis_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let vr = unsafe { &mut *v.cast::<CSiftTblVis>() };
        let tids = unsafe { gbuf_tids_res(gb.cast())? };
        let tid = unsafe { *tids.add(usize::from(row)) };
        unsafe {
            *retry_out = false;
            *vis_out = false;
        }
        if !unsafe { dirty_ins_res(vr, gb.cast(), row, entry.cast(), tid)? } {
            return Ok(());
        }
        if !entry_current_inner(vr.rel, entry.cast(), mver, &mut mver)? {
            unsafe { *retry_out = true };
            return Ok(());
        }
        let mut guarded = false;
        host_try(|eb| unsafe { sift_rs_r3_horizon_read_guard(vr.rel, &mut guarded, eb) })?;
        let dead = {
            let _hg = HorizonGuard {
                rel: vr.rel,
                guarded,
            };
            if guarded {
                if !entry_current_inner(vr.rel, entry.cast(), mver, &mut mver)? {
                    unsafe { *retry_out = true };
                    false
                } else {
                    unsafe { dirty_dead_res(vr, gb.cast(), row, entry.cast(), 0, tid)? }
                }
            } else {
                unsafe { dirty_dead_res(vr, gb.cast(), row, entry.cast(), 0, tid)? }
            }
        };
        if !unsafe { *retry_out } && !dead {
            if !entry_current_inner(vr.rel, entry.cast(), mver, &mut mver)? {
                unsafe { *retry_out = true };
            } else {
                unsafe { *vis_out = true };
            }
        }
        Ok(())
    })
}

pub(crate) unsafe fn gbuf_tid_at(gb: *mut c_void, row: u16) -> u64 {
    unsafe {
        gbuf_tids_res(gb.cast())
            .map(|p| *p.add(usize::from(row)))
            .unwrap_or(0)
    }
}

pub(crate) unsafe fn predicate_scan_try(
    rel: *mut c_void,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_f2_pg_ser_op_try(rel, snap, 0, 2, ptr::null_mut(), err) }
}

pub(crate) unsafe fn predicate_point_try(
    rel: *mut c_void,
    tid: u64,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_f2_pg_ser_op_try(rel, snap, tid, 3, ptr::null_mut(), err) }
}

pub(crate) unsafe fn conflict_in_try(
    rel: *mut c_void,
    tid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_f2_pg_ser_op_try(rel, ptr::null_mut(), tid, 4, ptr::null_mut(), err) }
}

pub(crate) unsafe fn pdel_build_in_try(
    vis: *mut c_void,
    part_id: u64,
    pd_head: u32,
    cx: *mut c_void,
    idx_out: *mut *mut c_void,
    bytes_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let vr = unsafe { &*vis.cast::<CSiftTblVis>() };
        let old = unsafe { sift_r3_mcxt_switch(cx) };
        let res = unsafe { pending_index_head_res(vr.rel, part_id, pd_head, vr.snap) };
        unsafe { sift_r3_mcxt_switch(old) };
        let ix = res?;
        let bytes = if ix.is_null() {
            64
        } else {
            let mask = unsafe { (*ix.cast::<CSiftPendDelIndex>()).mask } as usize;
            64 + size_of::<CSiftPendDelIndex>() + (mask + 1) * size_of::<u64>()
        };
        unsafe {
            *idx_out = ix;
            *bytes_out = bytes;
        }
        Ok(())
    })
}

struct PageFiltCtx {
    vb: u32,
    want: *const u64,
    seen: *mut u64,
    vis: *mut CSiftTblVis,
    pdel: *mut c_void,
    cx: *mut c_void,
    err: Option<SiftError>,
}

unsafe extern "C" fn filt_gran_cb(
    gb: *mut CSiftF2GranuleBuf,
    e: *const CSiftPartitionEntry,
    t: *const CSiftPartTailView,
    arg: *mut c_void,
) -> bool {
    let f = unsafe { &mut *arg.cast::<PageFiltCtx>() };
    let res = (|| -> Result<(), SiftError> {
        let mut ix: *const c_void = ptr::null();
        host_try(|eb| unsafe {
            sift_rs_mv_page_pdel_get(
                f.pdel,
                (*e).part_id,
                (*t).pd_head,
                f.vis.cast(),
                f.cx,
                &mut ix,
                eb,
            )
        })?;
        let vr = unsafe { &*f.vis };
        let g = unsafe { &*gb };
        if unsafe { snap_type_of(vr.snap) } == SNAPSHOT_MVCC
            && !g.pin.is_null()
            && unsafe { ins_all_vis(vr, g) }
            && unsafe { pin_dv_granule_res(vr.rel, g.pin.cast(), g.granule_id)? }.is_null()
        {
            let tidx = unsafe { pin_tidx_res(vr.rel, g.pin.cast())? };
            let ti = unsafe { &*tidx.add(g.granule_id as usize) };
            let px = ix.cast::<CSiftPendDelIndex>();
            if (px.is_null() || !pdel_idx_may_hit_granule(unsafe { &*px }, ti))
                && unsafe {
                    sift_rs_f2_dense_vblock_mark(ti.tid_min, ti.tid_max, g.nrows, f.vb, f.seen)
                }
            {
                return Ok(());
            }
        }
        let tids = unsafe { gbuf_tids_res(gb)? };
        for r in 0..usize::from(g.nrows) {
            let tid = unsafe { *tids.add(r) };
            let off = (tid & 0xFFFF) as u32;
            if (tid >> 16) != u64::from(f.vb) || off == 0 || off > SIFT_TBL_ROWS_PER_VBLOCK {
                continue;
            }
            let bit = (off - 1) as usize;
            if (unsafe { *f.want.add(bit / 64) } & (1u64 << (bit % 64))) == 0 {
                continue;
            }
            if unsafe { row_vis_res(f.vis, gb, r as u16, ix.cast(), ptr::null(), 0)? } {
                unsafe { *f.seen.add(bit / 64) |= 1u64 << (bit % 64) };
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

pub(crate) unsafe fn filter_page_visit_try(
    vis: *mut c_void,
    vb: u32,
    offmask: *mut u64,
    pdel: *mut c_void,
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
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
        host_try(|eb| unsafe {
            sift_f2_pg_ser_op_try(vr.rel, vr.snap, lo, 3, ptr::null_mut(), eb)
        })?;
        let store = store_open_impl(vr.rel)?;
        unsafe {
            visit_granules_res(
                vr.rel,
                store.cast(),
                lo,
                lo | 0xFFFF,
                filt_gran_cb as *const c_void,
                (&mut f as *mut PageFiltCtx).cast(),
            )?;
        }
        if let Some(e) = f.err {
            return Err(e);
        }
        for (w, &vis_w) in visible.iter().enumerate() {
            unsafe { *offmask.add(w) &= vis_w };
        }
        Ok(())
    })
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
    let p = unsafe { &mut *arg.cast::<PtVisCtx>() };
    let v = p.vis;
    unsafe { sift_f2_pg_point(c"sift-fetch-located".as_ptr()) };
    let l = unsafe { &*loc };
    let res = if unsafe { snap_type_of((*v).snap) } == SNAPSHOT_DIRTY {
        match unsafe { dirty_ins_res(v, l.gb.cast(), l.row, &l.entry, tid) } {
            Ok(true) => unsafe {
                dirty_dead_res(v, l.gb.cast(), l.row, &l.entry, l.captured_version, tid).map(|d| !d)
            },
            Ok(false) => Ok(false),
            Err(e) => Err(e),
        }
    } else {
        unsafe {
            row_vis_res(
                v,
                l.gb.cast(),
                l.row,
                ptr::null(),
                &l.entry,
                l.captured_version,
            )
        }
    };
    match res {
        Ok(ok) => p.vis_ok = ok,
        Err(e) => {
            p.vis_ok = false;
            p.err = Some(e);
        }
    }
    unsafe { sift_f2_pg_gate(SIFT_F2_GATE_LOCATE_VISIBLE) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn locate_visible_res(
    rel: *mut c_void,
    store_slot: *mut *mut c_void,
    tid: u64,
    vis: *mut c_void,
    hold_gb: bool,
    loc_p: *mut c_void,
    mver: *mut u64,
    waiting: *mut bool,
    packed_p: *mut c_void,
) -> Result<bool, SiftError> {
    let vr = unsafe { &mut *vis.cast::<CSiftTblVis>() };
    let loc = loc_p.cast::<CSiftF2Loc>();
    let mut p = PtVisCtx {
        vis: vr,
        vis_ok: false,
        err: None,
    };
    unsafe { *waiting = false };
    let store = store_open_impl(rel)?.cast::<c_void>();
    unsafe { *store_slot = store };
    let mut found = unsafe {
        locate_checked_packed_res(
            rel,
            store,
            tid,
            chk_vis_cb as *const c_void,
            (&mut p as *mut PtVisCtx).cast(),
            packed_p,
            loc,
            mver,
        )?
    };
    if let Some(e) = p.err.take() {
        return Err(e);
    }
    if !found {
        if unsafe { snap_type_of(vr.snap) } == SNAPSHOT_DIRTY {
            if unsafe { sift_tbl_f2_wait_staged(rel, tid, vr.snap) } {
                unsafe { *waiting = true };
                return Ok(true);
            }
            found = unsafe {
                locate_checked_packed_res(
                    rel,
                    store,
                    tid,
                    chk_vis_cb as *const c_void,
                    (&mut p as *mut PtVisCtx).cast(),
                    ptr::null_mut(),
                    loc,
                    mver,
                )?
            };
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
    if !packed_p.is_null() && unsafe { (*packed_p.cast::<CSiftF2PackedTry>()).found } {
        return Ok(true);
    }
    if !p.vis_ok {
        unsafe {
            sift_f2_gbuf_unref((*loc).gb);
            (*loc).gb = ptr::null_mut();
        }
    } else if hold_gb {
        let held = hold_gbuf_try(unsafe { (*loc).gb })?;
        unsafe { (*loc).gb = held };
    }
    Ok(p.vis_ok)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn locate_visible_try(
    rel: *mut c_void,
    store: *mut *mut c_void,
    tid: u64,
    vis: *mut c_void,
    hold_gb: bool,
    loc: *mut c_void,
    mver: *mut u64,
    waiting: *mut bool,
    packed: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ok = unsafe {
            locate_visible_res(rel, store, tid, vis, hold_gb, loc, mver, waiting, packed)?
        };
        unsafe { *ok_out = ok };
        Ok(())
    })
}

pub(crate) unsafe fn tuple_satisfies_try(
    rel: *mut c_void,
    slot: *mut c_void,
    snap: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut store = store_open_impl(rel)?.cast::<c_void>();
        let tid = unsafe { sift_f2_pg_slot_tid(slot) };
        let mut v: CSiftTblVis = unsafe { zeroed() };
        let mut loc: CSiftF2Loc = unsafe { zeroed() };
        let mut wait = false;
        host_try(|eb| unsafe { sift_r3_stage_flush(rel, eb) })?;
        host_try(|eb| unsafe { sift_f2_pg_ser_op_try(rel, snap, tid, 3, ptr::null_mut(), eb) })?;
        unsafe { sift_rs_tbl_f2_vis_begin((&mut v as *mut CSiftTblVis).cast(), rel, snap) };
        let ok = unsafe {
            locate_visible_res(
                rel,
                &mut store,
                tid,
                (&mut v as *mut CSiftTblVis).cast(),
                false,
                (&mut loc as *mut CSiftF2Loc).cast(),
                ptr::null_mut(),
                &mut wait,
                ptr::null_mut(),
            )?
        };
        if ok && !wait {
            unsafe { sift_f2_gbuf_unref(loc.gb) };
        }
        unsafe { *ok_out = ok };
        Ok(())
    })
}
