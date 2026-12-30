use super::*;
use core::ffi::c_void;
/* ---- Index & Transaction Fetch ---- */
pub(super) struct FetchStateRs {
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
    pub(super) vis: CSiftTblVis,
    pub(super) page_pdel: *mut c_void,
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
        self.page_pdel = ptr::null_mut();
    }
}
unsafe extern "C" fn ft_drop_cb(arg: *mut c_void) {
    unsafe {
        if let Some(mut f) = sift_pg_base::guard::take_raw_box(arg.cast::<FetchStateRs>()) {
            sift_rs_f2_snap_key_drop(arg);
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
pub(super) fn fetch_rs_mut<'a>(shell: *mut c_void) -> &'a mut FetchStateRs {
    let mut io = CSiftF2PgIo {
        p1: shell,
        a: 1,
        ..Default::default()
    };
    let _ = d2_op(8, &mut io);
    unsafe { &mut *io.p2.cast::<FetchStateRs>() }
}
fn ft_new(
    rel: *mut sift_abi::HostRel,
    par: *mut sift_abi::HostMemCtx,
    held: bool,
) -> Result<*mut c_void, SiftError> {
    let store = store_open_impl(rel)?;
    let natts = crate::leaf::aux::def_natts(rel).max(1) as usize;
    let rowcx = crate::leaf::alloc_mcxt(par.cast(), c"sift f2 fetch row")?;
    let rs = Box::into_raw(Box::new(FetchStateRs {
        rel,
        store,
        cx: par.cast(),
        rowcx: rowcx.cast(),
        gb: ptr::null_mut(),
        gb_version: 0,
        held,
        gb_ext_held: false,
        reset: false,
        entry: FromZeros::new_zeroed(),
        vis: FromZeros::new_zeroed(),
        page_pdel: ptr::null_mut(),
        page_cx: ptr::null_mut(),
        delta: ptr::null_mut(),
        frames: vec![ptr::null_mut(); natts],
    }));
    let mut ceb = SiftErrBuf::default();
    let st = unsafe { sift_host_mcxt_register_cb(par, ft_drop_cb, rs.cast(), &mut ceb) };
    if st != SiftStatus::Ok {
        unsafe { sift_pg_base::guard::drop_raw_box(rs) };
        return Err(crate::guard::err_from_buf(st, &ceb));
    }
    let fr = unsafe { &mut *rs };
    unsafe {
        sift_rs_col_delta_scan_begin(
            rel,
            ptr::from_mut(&mut fr.vis).cast(),
            par,
            true,
            ptr::from_mut(&mut fr.delta).cast(),
        )
    }?;
    let mut sh = CSiftF2PgIo {
        p0: rel.cast(),
        p2: par.cast(),
        p3: rs.cast(),
        a: 0,
        ..Default::default()
    };
    d2_op(8, &mut sh)?;
    Ok(sh.p1)
}
pub(super) fn ft_snap(f: &mut FetchStateRs, s: *mut c_void) -> Result<(), SiftError> {
    let mut sio = CSiftF2PgIo {
        p1: s.cast(),
        ..Default::default()
    };
    d2_op(6, &mut sio)?;
    let mut act = CSiftF2PgIo::default();
    d2_op(5, &mut act)?;
    let ok = unsafe {
        sift_rs_f2_snap_key_check(
            ptr::from_ref(f).cast(),
            F2SnapKeyInput {
                has_vis: !f.vis.snap.is_null(),
                snap_type: sio.a as c_int,
                snap_any: SNAPSHOT_ANY,
                snap_mvcc: SNAPSHOT_MVCC,
                xmin: sio.b,
                xmax: sio.c,
                curcid: sio.u0 as u32,
                xcnt: sio.u1 as u32,
                subxcnt: sio.i0 as i32,
                nsub: sio.i1 as c_int,
                suboverflowed: sio.b0,
                own_xid: act.b0,
                serializable: act.b1,
                subid: act.b,
                xip: sio.p2.cast(),
                subxip: sio.p3.cast(),
            },
        )
    };
    if !ok {
        f.drop_gb();
        f.drop_pd();
        unsafe {
            sift_rs_tbl_f2_vis_begin(ptr::from_mut(&mut f.vis).cast(), f.rel, s.cast());
            sift_col_delta_scan_reset(f.delta.cast());
        }
    }
    f.vis.snap = s.cast();
    f.vis.xc.snap = s.cast();
    Ok(())
}
#[repr(C)]
struct PkFetchCtx {
    try_packed: CSiftF2PackedTry,
    f: *mut FetchStateRs,
    slot: *mut sift_abi::HostSlot,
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
        let p = &mut *arg.cast::<PkFetchCtx>();
        let f = &mut *p.f;
        let (rel, pin) = (f.rel, &*pin_p);
        for h in sift_pg_base::guard::opt_slice(hits, nh.max(0) as usize) {
            let blk =
                sift_f2_gcache_row_pack_block(rel, pin_p.cast(), h.row_idx / SIFT_ROW_PACK_ROWS);
            if !(sift_row_pack_holds(blk.cast(), h.row_idx % SIFT_ROW_PACK_ROWS, p.tid)) {
                continue;
            }
            let gd = &*pin.gdir.add(h.granule_id as usize);
            let xm = gd.min_xid as u32;
            let ins = (gd.flags & SIFT_GDESC_ALL_FROZEN) != 0
                || (f.vis.snap_xmin != 0
                    && sift_vis_part_inserts_settled(&pin.desc, f.vis.snap_xmin))
                || ((gd.flags & SIFT_GDESC_SINGLE_XACT) != 0
                    && (xm < FIRST_NORMAL_XID
                        || if f.vis.xc.is_mvcc {
                            let st = sift_xid_cache_status(&mut f.vis.xc, xm);
                            let mut cid = 0u32;
                            sift_f2_pg_snap_info(
                                f.vis.snap.cast(),
                                ptr::null_mut(),
                                &mut cid,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                            );
                            st == SIFT_XSTAT_COMMITTED
                                || (st == SIFT_XSTAT_SELF && gd.single_cmin < cid)
                        } else {
                            sift_f2_pg_xid_nonmvcc_sees(f.vis.snap.cast(), xm, true)
                        }));
            let mut ver = p.try_packed.manifest_ver;
            let res = (|| -> Result<(), SiftError> {
                if !ins {
                    return Ok(());
                }
                let dvg = sift_pg_base::guard::result_out(ptr::null(), |output| {
                    sift_r3_pin_dv_granule(f.vis.rel, pin_p.cast(), h.granule_id, output)
                })?;
                if !dvg.is_null() {
                    return Ok(());
                }
                let mut pd = false;
                (pending_dead_try(
                    ptr::from_mut(&mut f.vis).cast(),
                    e.cast(),
                    0,
                    p.tid,
                    &mut pd,
                ))?;
                if pd || !entry_current_inner(rel, e.cast(), ver, &mut ver)? {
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
                        (sift_rs_col_delta_scan_point(
                            f.delta.cast(),
                            e.cast(),
                            gb,
                            ver,
                            &mut gm,
                            &mut ok,
                        ))?;
                        ok
                    };
                    if ok_cd {
                        let blk2 = sift_f2_gcache_row_pack_block(
                            rel,
                            pin_p.cast(),
                            h.row_idx / SIFT_ROW_PACK_ROWS,
                        );
                        let pm = sift_col_delta_scan_part_map(f.delta.cast());
                        (sift_rs_f2_slot_store_packed(
                            SlotStoreTarget {
                                slot: p.slot,
                                rel,
                                store: f.store,
                                rowcx: f.rowcx,
                            },
                            SlotDeltaCtx { gb, map: pm, gm },
                            PackedRowSource {
                                pin: pin_p.cast(),
                                granule_id: h.granule_id,
                                row: (u64::from(h.row_idx) - gd.row_base) as u16,
                                blk: blk2,
                                blk_row: h.row_idx % SIFT_ROW_PACK_ROWS,
                                tid: p.tid,
                            },
                        ))?;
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
    s: *mut c_void,
    sl: *mut sift_abi::HostSlot,
    locked: bool,
) -> Result<c_int, SiftError> {
    unsafe {
        let (rel, mut stype) = (f.rel, 0);
        sift_f2_pg_snap_info(
            s,
            &mut stype,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let mut row = if !f.gb.is_null() && stype == SNAPSHOT_MVCC && !f.vis.serializable {
            let g = &*f.gb;
            let gd = &*g._gdesc_pad.as_ptr().cast::<CGranuleDesc>();
            if tid >= gd.tid_min && tid <= gd.tid_max {
                sift_f2_gbuf_row_of(f.gb.cast(), tid)
            } else {
                -1
            }
        } else {
            -1
        };
        if row >= 0 {
            let holds = sift_pg_base::guard::result_out(false, |output| {
                sift_r3_stage_holds_in(rel, tid, tid, output)
            })?;
            if holds
                || !entry_current_inner(
                    rel,
                    ptr::from_ref(&f.entry).cast(),
                    f.gb_version,
                    &mut f.gb_version,
                )?
            {
                row = -1;
            }
        }
        if row >= 0 {
            sift_f2_pg_point(c"sift-fetch-located".as_ptr());
            let mut ok = false;
            (vis_row_try(
                ptr::from_mut(&mut f.vis).cast(),
                f.gb.cast(),
                row as u16,
                ptr::null(),
                ptr::from_ref(&f.entry).cast(),
                &mut ok,
            ))?;
            if !ok {
                if locked
                    || entry_current_inner(
                        rel,
                        ptr::from_ref(&f.entry).cast(),
                        f.gb_version,
                        &mut f.gb_version,
                    )?
                {
                    return Ok(0);
                }
                f.drop_gb();
                return Ok(-1);
            }
        } else {
            let mut pk = PkFetchCtx {
                try_packed: CSiftF2PackedTry {
                    hit: if stype == SNAPSHOT_MVCC {
                        (ft_pk_hit_cb as *const u8).cast()
                    } else {
                        ptr::null()
                    },
                    arg: ptr::null_mut(),
                    manifest_ver: 0,
                    found: false,
                    _pad: [0; 7],
                },
                f: ptr::from_mut(f),
                slot: sl,
                tid,
                err: None,
            };
            pk.try_packed.arg = ptr::from_mut(&mut pk).cast();
            let mut loc: CSiftF2Loc = FromZeros::new_zeroed();
            let (mut lver, mut wait) = (0u64, false);
            let mut st_p: *mut c_void = f.store.cast();
            let pk_ptr = if stype == SNAPSHOT_MVCC {
                ptr::from_mut(&mut pk.try_packed).cast()
            } else {
                ptr::null_mut()
            };
            let found = locate_visible_res(
                rel,
                &mut st_p,
                tid,
                ptr::from_mut(&mut f.vis).cast(),
                f.held,
                ptr::from_mut(&mut loc).cast(),
                (&mut lver, &mut wait, pk_ptr),
            )?;
            f.store = st_p.cast();
            if let Some(e) = pk.err {
                return Err(e);
            }
            if !found {
                return Ok(0);
            }
            if pk.try_packed.found {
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
                SlotStoreTarget {
                    slot: sl,
                    rel,
                    store: f.store,
                    rowcx: f.rowcx,
                },
                SlotDeltaCtx {
                    gb: f.gb.cast(),
                    map: pm,
                    gm,
                },
                row as u16,
                f.frames.as_mut_ptr(),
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
    if ev == XACT_EVENT_PRE_COMMIT
        || ev == XACT_EVENT_PARALLEL_PRE_COMMIT
        || ev == XACT_EVENT_PRE_PREPARE
    {
        return;
    }
    FT_TX.with(|c| {
        let sh = core::mem::replace(&mut c.borrow_mut().shell, ptr::null_mut());
        if !sh.is_null() {
            fetch_rs_mut(sh).drop_gb();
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
            let f = fetch_rs_mut(sh);
            let cx = f.cx;
            f.drop_gb();
            unsafe { pg_mcxt_delete(cx) };
        }
    });
}
pub unsafe fn ft_flush_host_pending_try(
    rel: *mut sift_abi::HostRel,
    any: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = sift_stage_peek(rel);
        let hp = if s.is_null() {
            0
        } else {
            (*s.cast::<crate::types::CSiftTxnStageHostFields>()).host_pending
        };
        *any = hp > 0;
        sift_r3_stage_flush_host_pending(rel)
    }
}
pub unsafe fn ft_index_begin_try(
    rel: *mut sift_abi::HostRel,
    o: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_stage_flush_host_pending(rel) }?;
    let cur = unsafe { sift_r3_mcxt_current() };
    let cx = crate::leaf::alloc_mcxt(cur, c"sift f2 fetch")?;
    unsafe { *o = ft_new(rel, cx.cast(), true)? };
    Ok(())
}
pub fn ft_index_reset_try(d: *mut c_void) -> Result<(), sift_host::SiftError> {
    let f = fetch_rs_mut(d);
    f.drop_gb();
    f.drop_pd();
    f.reset = true;
    Ok(())
}
pub unsafe fn ft_index_end_try(d: *mut c_void) -> Result<(), sift_host::SiftError> {
    let f = fetch_rs_mut(d);
    let cx = f.cx;
    f.drop_gb();
    unsafe { pg_mcxt_delete(cx) };
    Ok(())
}
pub unsafe fn ft_filter_page_try(
    d: *mut c_void,
    s: *mut c_void,
    vb: u32,
    m: *mut u64,
    lo: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    let f = fetch_rs_mut(d);
    unsafe { sift_r3_stage_flush(f.rel) }?;
    ft_snap(f, s)?;
    if f.page_cx.is_null() {
        f.page_cx = crate::leaf::alloc_mcxt(f.cx, c"sift f2 filter page")?.cast();
    }
    unsafe {
        sift_rs_tbl_f2_filter_page(
            ptr::from_mut(&mut f.vis).cast(),
            vb,
            m,
            &mut f.page_pdel,
            f.page_cx,
        )
    }?;
    let mut stype = 0;
    unsafe {
        sift_f2_pg_snap_info(
            s,
            &mut stype,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if f.vis.serializable || stype != SNAPSHOT_MVCC {
        f.drop_pd();
    }
    let mut left = 0i32;
    for w in 0..SIFT_TBL_OFFMASK_WORDS {
        left += unsafe { (*m.add(w)).count_ones() as i32 };
    }
    unsafe { *lo = left };
    Ok(())
}
pub unsafe fn ft_prepare_one_try(
    f_sh: *mut c_void,
    tid: u64,
    s: *mut c_void,
    sl: *mut sift_abi::HostSlot,
    ro: &mut *mut sift_abi::HostRel,
) -> Result<(), sift_host::SiftError> {
    let f = fetch_rs_mut(f_sh);
    if f.reset {
        let mut flushed = false;
        unsafe { crate::leaf::slot_fetch::ft_flush_host_pending_try(f.rel, &mut flushed) }?;
        if flushed {
            unsafe { sift_col_delta_scan_reset(f.delta.cast()) };
        }
        f.reset = false;
    }
    ft_snap(f, s)?;
    unsafe { crate::leaf::serializable_check(f.rel, s.cast(), tid, 3) }?;
    c_op(
        28,
        &mut CSiftF2PgIo {
            p1: sl.cast(),
            ..Default::default()
        },
    )?;
    unsafe {
        pg_mcxt_reset(f.rowcx);
        *ro = f.rel;
    }
    Ok(())
}
pub fn ft_attempt_try(
    f_sh: *mut c_void,
    tid: u64,
    s: *mut c_void,
    sl: *mut sift_abi::HostSlot,
    l: bool,
    ro: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    *ro = ft_attempt(fetch_rs_mut(f_sh), tid, s, sl, l)?;
    Ok(())
}
pub unsafe fn ft_attempt_locked_try(
    f_sh: *mut c_void,
    tid: u64,
    s: *mut c_void,
    sl: *mut sift_abi::HostSlot,
    ro: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    let f = fetch_rs_mut(f_sh);
    let holds = sift_pg_base::guard::result_out(false, |output| unsafe {
        sift_r3_stage_holds_in(f.rel, tid, tid, output)
    })?;
    if holds {
        unsafe { sift_r3_stage_flush(f.rel) }?;
    }
    let mut lio = CSiftF2PgIo {
        p0: f.rel.cast(),
        a: 0,
        ..Default::default()
    };
    d2_op(19, &mut lio)?;
    let res = ft_attempt(f, tid, s, sl, true);
    let _ = d2_op(
        19,
        &mut CSiftF2PgIo {
            p0: f.rel.cast(),
            p1: lio.p1,
            a: 1,
            ..Default::default()
        },
    );
    *ro = res?;
    Ok(())
}
pub unsafe fn ft_index_finish_try(
    sc: *mut c_void,
    tid: u64,
    s: *mut c_void,
    found: bool,
    ad: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let rel = unsafe { fetch_rel(sc) };
    if found {
        unsafe { sift_epq_ack_on_mvcc_fetch(rel.cast(), s.cast(), tid) };
    }
    if !ad.is_null() {
        let mut stype = 0;
        unsafe {
            sift_f2_pg_snap_info(
                s,
                &mut stype,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        let dead = if !found && stype == SNAPSHOT_MVCC {
            let mut vio = CSiftF2PgIo {
                p0: rel,
                a: 2,
                ..Default::default()
            };
            d2_op(7, &mut vio)?;
            let mut xm = 0u32;
            unsafe { sift_row_dead_to_all(rel.cast(), vio.p1.cast(), tid, &mut xm) }
        } else {
            false
        };
        unsafe { *ad = dead };
    }
    Ok(())
}
pub unsafe fn ft_fetch_order_try(
    sc: *mut c_void,
    tid: u64,
    o: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rel = fetch_rel(sc);
        let st = store_open_impl(rel.cast())?;
        *o = sift_f2_locate_order(rel.cast(), st, tid);
        Ok(())
    }
}
pub unsafe fn ft_tx_for_try(
    rel: *mut sift_abi::HostRel,
    fo: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let store = store_open_impl(rel)?;
    let v = unsafe { sift_vis_f2_manifest_now(rel) };
    let rid = crate::leaf::rel_id(rel);
    let shell = FT_TX.with(|cell| -> Result<*mut c_void, SiftError> {
        let mut tx = cell.borrow_mut();
        let valid = !tx.shell.is_null() && tx.relid == rid && tx.ver == v && {
            let f = fetch_rs_mut(tx.shell);
            f.rel == rel && f.store == store
        };
        if !valid {
            let old = core::mem::replace(&mut tx.shell, ptr::null_mut());
            if !old.is_null() {
                let f = fetch_rs_mut(old);
                let cx = f.cx;
                f.drop_gb();
                unsafe { pg_mcxt_delete(cx) };
            }
            let cx = crate::leaf::alloc_mcxt(
                unsafe { sift_f2_pg_top_xact_cx().cast() },
                c"sift f2 transaction fetch",
            )?;
            tx.shell = ft_new(rel, cx.cast(), false)?;
            tx.relid = rid;
            tx.ver = v;
            sift_xact_touch();
            if !tx.cb_reg {
                {
                    sift_xact_callback(Some(ft_tx_xact), ptr::null_mut());
                    sift_subxact_callback(Some(ft_tx_sub), ptr::null_mut());
                }
                tx.cb_reg = true;
            }
        }
        Ok(tx.shell)
    })?;
    *fo = shell;
    Ok(())
}
