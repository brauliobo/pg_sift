use super::*;
use core::ffi::c_void;
use std::rc::Rc;
/* ---- Index & Transaction Fetch ---- */
pub(crate) struct FetchStateRs {
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) store: *mut CSiftF2Store,
    pub(super) cx: *mut sift_abi::HostMemCtx,
    pub(super) rowcx: *mut sift_abi::HostMemCtx,
    pub(super) gb: *mut CSiftF2GranuleBuf,
    pub(super) gb_version: u64,
    pub(super) held: bool,
    pub(super) gb_ext_held: bool,
    pub(super) reset: bool,
    pub(super) entry: CSiftPartitionEntry,
    vis: Rc<RefCell<CSiftTblVis>>,
    snap_key: Option<F2SnapKey>,
    page_pdel: SiftTblPagePdelRs,
    pub(super) page_cx: *mut sift_abi::HostMemCtx,
    pub(super) delta: *mut c_void,
    pub(super) frames: Vec<*mut c_void>,
}
impl FetchStateRs {
    fn drop_gb(&mut self) {
        if self.gb.is_null() {
            return;
        }
        if self.held {
            unsafe { sift_f2_gbuf_unhold(self.gb.cast()) };
        } else {
            if self.gb_ext_held {
                unsafe { (*self.gb).ext_holds -= 1 };
                self.gb_ext_held = false;
            }
            unsafe { sift_f2_gbuf_unref(self.gb.cast()) };
        }
        self.gb = ptr::null_mut();
        self.gb_version = 0;
    }
    fn drop_pd(&mut self) {
        if !self.page_cx.is_null() {
            unsafe { pg_mcxt_reset(self.page_cx) };
        }
        self.page_pdel = SiftTblPagePdelRs::default();
    }
}
unsafe extern "C" fn ft_drop_cb(arg: *mut c_void) {
    unsafe {
        if let Some(mut f) = sift_pg_base::guard::take_raw_box(arg.cast::<FetchStateRs>()) {
            if !f.held {
                f.drop_gb();
            }
            for fr in f.frames.drain(..) {
                if !fr.is_null() {
                    sift_f2_gcache_frame_free(fr.cast());
                }
            }
        }
    }
}
#[repr(C)]
pub(crate) struct F2FetchShell {
    rel: *mut sift_abi::HostRel,
    header_room: [usize; 2],
    rs: *mut FetchStateRs,
}
impl F2FetchShell {
    pub(crate) fn state(&mut self) -> &mut FetchStateRs {
        unsafe { &mut *self.rs }
    }
}
use sift_pg_base::pg::McxtOps;
fn ft_new(rel: &sift_abi::HostRel, par: sift_pg_base::pg::McxtRef<'_>, held: bool) -> Result<*mut c_void, SiftError> {
    let (rel_p, par_p) = (rel.as_ptr(), ptr::from_ref(par).cast_mut());
    let store = store_open_impl(rel_p)?;
    let natts = crate::leaf::aux::rel_natts(rel)?.max(1) as usize;
    let rowcx = crate::leaf::alloc_mcxt(par, c"sift f2 fetch row")?;
    let rs = Box::into_raw(Box::new(FetchStateRs {
        rel: rel_p,
        store,
        cx: par_p,
        rowcx: rowcx.cast(),
        gb: ptr::null_mut(),
        gb_version: 0,
        held,
        gb_ext_held: false,
        reset: false,
        entry: FromZeros::new_zeroed(),
        vis: Rc::new(RefCell::new(FromZeros::new_zeroed())),
        snap_key: None,
        page_pdel: SiftTblPagePdelRs::default(),
        page_cx: ptr::null_mut(),
        delta: ptr::null_mut(),
        frames: vec![ptr::null_mut(); natts],
    }));
    let mut ceb = SiftErrBuf::default();
    let st = unsafe {
        crate::leaf::sift_f2_pg_point(c"sift-fetch-shell-new".as_ptr());
        sift_host_mcxt_register_cb(par_p, ft_drop_cb, rs.cast(), &mut ceb)
    };
    if st != SiftStatus::Ok {
        unsafe { sift_pg_base::guard::drop_raw_box(rs) };
        return Err(crate::guard::err_from_buf(st, &ceb));
    }
    let fr = unsafe { &mut *rs };
    unsafe {
        sift_rs_col_delta_scan_begin(rel_p, fr.vis.as_ptr().cast(), par_p, true, ptr::from_mut(&mut fr.delta).cast())
    }?;
    let shell = crate::leaf::alloc_cx(par, size_of::<F2FetchShell>(), false)?.cast::<F2FetchShell>();
    unsafe { shell.write(F2FetchShell { rel: rel_p, header_room: [0; 2], rs }) };
    Ok(shell.cast())
}
pub(super) fn ft_snap(f: &mut FetchStateRs, s: &sift_abi::HostSnap) -> Result<(), SiftError> {
    let sio = snap_details(s, false);
    let act = active_snap_state()?;
    let snap_type = sio.snap_type as c_int;
    let mut xids = Vec::with_capacity(sio.xcnt as usize + sio.eff_subxcnt as usize);
    if snap_type == SNAPSHOT_MVCC {
        unsafe {
            xids.extend_from_slice(sift_pg_base::guard::opt_slice(sio.xip, sio.xcnt as usize));
            xids.extend_from_slice(sift_pg_base::guard::opt_slice(sio.subxip, sio.eff_subxcnt as usize));
        }
    }
    let key = F2SnapKey {
        snap_type,
        xmin: sio.xmin,
        xmax: sio.xmax,
        curcid: sio.cid,
        xcnt: sio.xcnt,
        subxcnt: sio.subxcnt,
        suboverflowed: sio.suboverflowed,
        own_xid: act.has_own_xid,
        serializable: act.serializable,
        subid: act.subxid,
        xids,
    };
    if f.vis.borrow().snap.is_null() || !snap_key_matches(f.snap_key.as_ref(), &key, SNAPSHOT_ANY, SNAPSHOT_MVCC) {
        f.snap_key = Some(key);
        f.drop_gb();
        f.drop_pd();
        unsafe {
            crate::f2::mvcc::sift_rs_tbl_f2_vis_begin(&mut f.vis.borrow_mut(), &*f.rel, s);
            sift_col_delta_scan_reset(f.delta.cast());
        }
    }
    let mut vis = f.vis.borrow_mut();
    vis.snap = s.as_ptr();
    vis.xc.snap = s.as_ptr();
    Ok(())
}
#[repr(C)]
struct PkFetchCtx<'a> {
    try_packed: CSiftF2PackedTry,
    f: &'a FetchStateRs,
    slot: &'a sift_abi::HostSlot,
    tid: u64,
    err: Option<SiftError>,
}
unsafe extern "C" fn ft_pk_hit_cb(
    pin_p: *mut CSiftF2PartPin,
    e: *const CSiftPartitionEntry,
    hits: *const CSiftTidHashHit,
    nh: c_int,
    arg: *mut c_void,
) -> bool {
    unsafe {
        let p = &mut *arg.cast::<PkFetchCtx<'_>>();
        let f = p.f;
        let (rel, pin) = (f.rel, &*pin_p);
        for h in sift_pg_base::guard::opt_slice(hits, nh.max(0) as usize) {
            let block = h.row_idx / SIFT_ROW_PACK_ROWS;
            let row = h.row_idx % SIFT_ROW_PACK_ROWS;
            match crate::f2::gcache_fb::with_row_pack_block(&*rel, pin, block, |b| {
                crate::row::pack_read::row_pack_holds(b, row, p.tid)
            }) {
                Ok(true) => (),
                Ok(false) => continue,
                Err(err) => {
                    p.err = Some(err);
                    return true;
                }
            }
            let gd = &*pin.gdir.add(h.granule_id as usize);
            let xm = gd.min_xid as u32;
            let mut vis = f.vis.borrow_mut();
            let ins = (gd.flags & SIFT_GDESC_ALL_FROZEN) != 0
                || (vis.snap_xmin != 0 && sift_vis_part_inserts_settled(&pin.desc, vis.snap_xmin))
                || ((gd.flags & SIFT_GDESC_SINGLE_XACT) != 0
                    && (xm < FIRST_NORMAL_XID
                        || if vis.xc.is_mvcc {
                            let st = sift_xid_cache_status(&mut vis.xc, xm);
                            let mut cid = 0u32;
                            sift_f2_pg_snap_info(
                                vis.snap.cast(),
                                ptr::null_mut(),
                                &mut cid,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                            );
                            st == SIFT_XSTAT_COMMITTED || (st == SIFT_XSTAT_SELF && gd.single_cmin < cid)
                        } else {
                            sift_f2_pg_xid_nonmvcc_sees(vis.snap.cast(), xm, true)
                        }));
            let mut ver = p.try_packed.manifest_ver;
            let res = (|| -> Result<(), SiftError> {
                if !ins {
                    return Ok(());
                }
                let dvg = sift_pg_base::guard::result_out(ptr::null(), |output| {
                    sift_r3_pin_dv_granule(vis.rel, pin_p.cast(), h.granule_id, output)
                })?;
                if !dvg.is_null() {
                    return Ok(());
                }
                let pd = pend_dead_res(&mut vis, &*e, 0, p.tid)?;
                drop(vis);
                if pd || !entry_current_inner(&*rel, e.cast(), ver, &mut ver)? {
                    return Ok(());
                }
                let gb = if ((*e).flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                    sift_f2_gcache_get(rel, f.store, pin_p.cast(), h.granule_id)
                } else {
                    ptr::null_mut()
                };
                let inner = (|| -> Result<(), SiftError> {
                    let mut gm = ptr::null();
                    let ok_cd = if gb.is_null() {
                        true
                    } else {
                        let mut ok = false;
                        (sift_rs_col_delta_scan_point(f.delta.cast(), e.cast(), gb, ver, &mut gm, &mut ok))?;
                        ok
                    };
                    if ok_cd {
                        crate::f2::gcache_fb::with_row_pack_block(&*rel, pin, block, |blk| {
                            let pm = sift_col_delta_scan_part_map(f.delta.cast());
                            sift_rs_f2_slot_store_packed(
                                SlotStoreTarget { slot: p.slot, rel: &*rel, store: f.store, rowcx: &*f.rowcx },
                                SlotDeltaCtx { gb, map: pm, gm },
                                PackedRowSource {
                                    pin: pin_p.cast(),
                                    granule_id: h.granule_id,
                                    row: (u64::from(h.row_idx) - gd.row_base) as u16,
                                    blk: ptr::from_ref(blk).cast(),
                                    blk_row: row,
                                    tid: p.tid,
                                },
                            )
                        })?;
                        p.try_packed.found = true;
                    }
                    Ok(())
                })();
                if !gb.is_null() {
                    sift_f2_gbuf_unref(gb);
                }
                inner
            })();
            if let Err(err) = res {
                p.err = Some(err);
            }
            return true;
        }
        false
    }
}
fn ft_attempt(
    f: &mut FetchStateRs,
    tid: u64,
    s: &sift_abi::HostSnap,
    sl: &sift_abi::HostSlot,
    locked: bool,
) -> Result<c_int, SiftError> {
    let s = s.as_ptr().cast();
    unsafe {
        let (rel, mut stype) = (f.rel, 0);
        sift_f2_pg_snap_info(s, &mut stype, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let mut row = if !f.gb.is_null() && stype == SNAPSHOT_MVCC && !f.vis.borrow().serializable {
            let g = &*f.gb;
            let gd = &g.gdesc;
            if tid >= gd.tid_min && tid <= gd.tid_max { sift_f2_gbuf_row_of(f.gb.cast(), tid) } else { -1 }
        } else {
            -1
        };
        if row >= 0 {
            let holds = sift_pg_base::guard::result_out(false, |output| sift_r3_stage_holds_in(rel, tid, tid, output))?;
            if holds || !entry_current_inner(&*rel, ptr::from_ref(&f.entry).cast(), f.gb_version, &mut f.gb_version)? {
                row = -1;
            }
        }
        if row >= 0 {
            sift_f2_pg_point(c"sift-fetch-located".as_ptr());
            if !row_vis_res(&mut f.vis.borrow_mut(), &*f.gb, row as u16, RowDeletes::Entry(&f.entry, 0))? {
                if locked
                    || entry_current_inner(&*rel, ptr::from_ref(&f.entry).cast(), f.gb_version, &mut f.gb_version)?
                {
                    return Ok(0);
                }
                f.drop_gb();
                return Ok(-1);
            }
        } else {
            let mut pk = PkFetchCtx {
                try_packed: CSiftF2PackedTry {
                    hit: if stype == SNAPSHOT_MVCC { (ft_pk_hit_cb as *const u8).cast() } else { ptr::null() },
                    arg: ptr::null_mut(),
                    manifest_ver: 0,
                    found: false,
                    _pad: [0; 7],
                },
                f,
                slot: sl,
                tid,
                err: None,
            };
            pk.try_packed.arg = ptr::from_mut(&mut pk).cast();
            let mut loc: CSiftF2Loc = FromZeros::new_zeroed();
            let (mut lver, mut wait) = (0u64, false);
            let mut st_p: *mut c_void = f.store.cast();
            let pk_ptr =
                if stype == SNAPSHOT_MVCC { ptr::from_mut(&mut pk.try_packed).cast() } else { ptr::null_mut() };
            let found = locate_visible_res(
                &*rel,
                &mut st_p,
                tid,
                &f.vis,
                f.held,
                ptr::from_mut(&mut loc).cast(),
                (&mut lver, &mut wait, pk_ptr),
            )?;
            let packed_found = pk.try_packed.found;
            let packed_error = pk.err;
            f.store = st_p.cast();
            if let Some(e) = packed_error {
                return Err(e);
            }
            if !found {
                return Ok(0);
            }
            if packed_found {
                return Ok(1);
            }
            f.drop_gb();
            if wait {
                sift_tbl_f2_staged_stub(sl, tid);
                return Ok(1);
            }
            f.gb = loc.gb.cast();
            if !f.held {
                (*f.gb).ext_holds += 1;
                f.gb_ext_held = true;
            }
            f.entry = loc.entry;
            f.gb_version = lver;
            row = c_int::from(loc.row);
        }
        let (mut gm, mut ok_cd) = (ptr::null(), false);
        (sift_rs_col_delta_scan_point(
            f.delta.cast(),
            ptr::from_ref(&f.entry).cast(),
            f.gb.cast(),
            f.gb_version,
            &mut gm,
            &mut ok_cd,
        ))?;
        if ok_cd {
            let pm = sift_col_delta_scan_part_map(f.delta.cast());
            (sift_rs_f2_slot_store(
                SlotStoreTarget { slot: sl, rel: &*rel, store: f.store, rowcx: &*f.rowcx },
                SlotDeltaCtx { gb: f.gb.cast(), map: pm, gm },
                row as u16,
                Some(KeptFrames { slots: &mut f.frames, cx: &*f.cx }),
            ))?;
            return Ok(1);
        }
        f.drop_gb();
        Ok(-1)
    }
}
#[derive(Default)]
struct TxFetchCache {
    shell: *mut c_void,
    relid: u32,
    ver: u64,
    cb_reg: bool,
}
sift_pg_base::pg_backend_local! {
    static FT_TX: RefCell<TxFetchCache> = RefCell::new(TxFetchCache::default());
}
unsafe extern "C" fn ft_tx_xact(ev: c_int, _a: *mut c_void) {
    if ev == XACT_EVENT_PRE_COMMIT || ev == XACT_EVENT_PARALLEL_PRE_COMMIT || ev == XACT_EVENT_PRE_PREPARE {
        return;
    }
    FT_TX.with(|c| {
        let sh = core::mem::replace(&mut c.borrow_mut().shell, ptr::null_mut());
        if !sh.is_null() {
            unsafe { (*sh.cast::<F2FetchShell>()).state() }.drop_gb();
        }
    });
}
unsafe extern "C" fn ft_tx_sub(ev: c_int, _m: u32, _p: u32, _a: *mut c_void) {
    if ev != SUBXACT_EVENT_ABORT_SUB {
        return;
    }
    FT_TX.with(|c| {
        let sh = core::mem::replace(&mut c.borrow_mut().shell, ptr::null_mut());
        if !sh.is_null() {
            let f = unsafe { (*sh.cast::<F2FetchShell>()).state() };
            let cx = f.cx;
            f.drop_gb();
            unsafe { pg_mcxt_delete(cx) };
        }
    });
}
pub unsafe fn ft_flush_host_pending_try(rel: &sift_abi::HostRel, any: &mut bool) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = sift_stage_peek(rel.as_ptr());
        let hp = if s.is_null() { 0 } else { (*s).host_pending };
        *any = hp > 0;
        sift_r3_stage_flush_host_pending(rel.as_ptr())
    }
}
pub unsafe fn ft_index_begin_try(rel: &sift_abi::HostRel, o: *mut *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_stage_flush_host_pending(rel.as_ptr()) }?;
    let cur = unsafe { &*sift_r3_mcxt_current() };
    let cx = crate::leaf::alloc_mcxt(cur, c"sift f2 fetch")?;
    unsafe { *o = ft_new(rel, sift_pg_base::pg::McxtRef::from_raw(cx.cast()), true)? };
    Ok(())
}
pub(crate) fn ft_index_reset_try(d: &mut F2FetchShell) -> Result<(), sift_host::SiftError> {
    let f = d.state();
    f.drop_gb();
    f.drop_pd();
    f.reset = true;
    Ok(())
}
pub unsafe fn ft_index_end_try(d: *mut c_void) -> Result<(), sift_host::SiftError> {
    let f = unsafe { (*d.cast::<F2FetchShell>()).state() };
    let cx = f.cx;
    f.drop_gb();
    unsafe { pg_mcxt_delete(cx) };
    Ok(())
}
pub(crate) unsafe fn ft_filter_page_try(
    f: &mut FetchStateRs,
    snap: &sift_abi::HostSnap,
    vb: u32,
    m: &mut [u64; SIFT_TBL_OFFMASK_WORDS],
) -> Result<c_int, SiftError> {
    let s = snap.as_ptr().cast();
    unsafe { sift_r3_stage_flush(f.rel) }?;
    ft_snap(f, snap)?;
    if f.page_cx.is_null() {
        f.page_cx = crate::leaf::alloc_mcxt(unsafe { &*f.cx }, c"sift f2 filter page")?.cast();
    }
    unsafe { crate::leaf::mvcc::filter_page_visit_try(&mut f.vis.borrow_mut(), vb, m, &mut f.page_pdel, &*f.page_cx) }?;
    let mut stype = 0;
    unsafe { sift_f2_pg_snap_info(s, &mut stype, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) };
    if f.vis.borrow().serializable || stype != SNAPSHOT_MVCC {
        f.drop_pd();
    }
    Ok(m.iter().map(|w| w.count_ones() as c_int).sum())
}
pub(crate) unsafe fn fetch_one(
    f: &mut FetchStateRs,
    tid: u64,
    snap: &sift_abi::HostSnap,
    slot: &sift_abi::HostSlot,
) -> Result<bool, SiftError> {
    if f.reset {
        let mut flushed = false;
        unsafe { crate::leaf::slot_fetch::ft_flush_host_pending_try(&*f.rel, &mut flushed) }?;
        if flushed {
            unsafe { sift_col_delta_scan_reset(f.delta.cast()) };
        }
        f.reset = false;
    }
    ft_snap(f, snap)?;
    unsafe { crate::leaf::ser_op(&*f.rel, crate::leaf::Serializable::Page(snap, tid)) }?;
    c_op(28, &mut CSiftF2PgIo { p1: slot.as_ptr().cast(), ..Default::default() })?;
    unsafe { pg_mcxt_reset(f.rowcx) };
    for _ in 0..crate::f2::slot_fetch::SIFT_POINT_FETCH_MAX_RETRIES {
        let res = ft_attempt(f, tid, snap, slot, false)?;
        if res >= 0 {
            return Ok(res > 0);
        }
        sift_pg_base::pg::check_interrupts()?;
    }
    let holds =
        sift_pg_base::guard::result_out(false, |output| unsafe { sift_r3_stage_holds_in(f.rel, tid, tid, output) })?;
    if holds {
        unsafe { sift_r3_stage_flush(f.rel) }?;
    }
    let res = with_manifest_publish_shared(unsafe { &*f.rel }, || ft_attempt(f, tid, snap, slot, true))?;
    Ok(res > 0)
}
pub(crate) unsafe fn ft_index_finish_try(
    rel: &sift_abi::HostRel,
    tid: u64,
    snap: &sift_abi::HostSnap,
    found: bool,
    ad: Option<&mut core::mem::MaybeUninit<bool>>,
) -> Result<(), SiftError> {
    let s = snap.as_ptr().cast();
    if found {
        unsafe { sift_epq_ack_on_mvcc_fetch(rel, snap.as_ptr(), tid) };
    }
    if let Some(ad) = ad {
        let mut stype = 0;
        unsafe {
            sift_f2_pg_snap_info(s, &mut stype, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
        };
        let dead = if !found && stype == SNAPSHOT_MVCC {
            let vis = global_vis_test_for(rel)?;
            let mut xm = 0u32;
            unsafe { sift_row_dead_to_all(rel, vis.cast(), tid, &mut xm) }
        } else {
            false
        };
        ad.write(dead);
    }
    Ok(())
}
pub unsafe fn ft_fetch_order_try(sc: *mut c_void, tid: u64, o: *mut u64) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rel = fetch_rel(sc);
        let st = store_open_impl(rel.cast())?;
        *o = sift_f2_locate_order(&*rel.cast(), st, tid);
        Ok(())
    }
}
pub(crate) unsafe fn with_tx_fetch<T>(
    rel: &sift_abi::HostRel,
    run: impl FnOnce(&mut FetchStateRs) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let store = store_open_impl(rel.as_ptr())?;
    let v = unsafe { sift_vis_f2_manifest_now(rel.as_ptr()) };
    let rid = crate::leaf::rel_id(rel);
    let kept = FT_TX.with(|cell| {
        let mut tx = cell.borrow_mut();
        let valid = !tx.shell.is_null() && tx.relid == rid && tx.ver == v && {
            let f = unsafe { (*tx.shell.cast::<F2FetchShell>()).state() };
            f.rel == rel.as_ptr() && f.store == store
        };
        if valid { Ok(tx.shell) } else { Err(core::mem::replace(&mut tx.shell, ptr::null_mut())) }
    });
    let shell = match kept {
        Ok(shell) => shell,
        Err(stale) => {
            if !stale.is_null() {
                let f = unsafe { (*stale.cast::<F2FetchShell>()).state() };
                let cx = f.cx;
                f.drop_gb();
                unsafe { pg_mcxt_delete(cx) };
            }
            let cx =
                crate::leaf::alloc_mcxt(unsafe { &*sift_f2_pg_top_xact_cx().cast() }, c"sift f2 transaction fetch")?;
            let shell = ft_new(rel, unsafe { sift_pg_base::pg::McxtRef::from_raw(cx.cast()) }, false)?;
            sift_xact_touch();
            let first = FT_TX.with(|cell| {
                let mut tx = cell.borrow_mut();
                (tx.shell, tx.relid, tx.ver) = (shell, rid, v);
                !core::mem::replace(&mut tx.cb_reg, true)
            });
            if first {
                sift_xact_callback(Some(ft_tx_xact), ptr::null_mut());
                sift_subxact_callback(Some(ft_tx_sub), ptr::null_mut());
            }
            shell
        }
    }
    .cast::<F2FetchShell>();
    run(unsafe { (*shell).state() })
}
