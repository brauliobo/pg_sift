use super::*;

/* ---- Index & Transaction Fetch ---- */

pub(super) struct FetchStateRs {
    pub(super) rel: *mut c_void,
    pub(super) store: *mut CSiftF2Store,
    pub(super) cx: *mut c_void,
    pub(super) rowcx: *mut c_void,
    pub(super) gb: *mut CSiftF2GranuleBuf,
    pub(super) gb_version: u64,
    pub(super) held: bool,
    pub(super) gb_ext_held: bool,
    pub(super) reset: bool,
    pub(super) entry: CSiftPartitionEntry,
    pub(super) vis: CSiftTblVis,
    pub(super) page_pdel: *mut c_void,
    pub(super) page_cx: *mut c_void,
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
    if !arg.is_null() {
        unsafe { sift_rs_f2_snap_key_drop(arg) };
        let mut f = unsafe { Box::from_raw(arg.cast::<FetchStateRs>()) };
        if !f.held {
            f.drop_gb();
        }
        for fr in f.frames.drain(..) {
            if !fr.is_null() {
                unsafe { sift_f2_gcache_frame_free(fr) };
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

fn ft_new(rel: *mut c_void, par: *mut c_void, held: bool) -> Result<*mut c_void, SiftError> {
    let store = store_open_impl(rel)?;
    let natts = unsafe { crate::r3_tbl2_ffi::pg_leaf::aux::def_natts(rel) }.max(1) as usize;
    let rowcx = crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt_small(par, c"sift f2 fetch row")?;
    let rs = Box::into_raw(Box::new(FetchStateRs {
        rel,
        store,
        cx: par,
        rowcx,
        gb: ptr::null_mut(),
        gb_version: 0,
        held,
        gb_ext_held: false,
        reset: false,
        entry: unsafe { zeroed() },
        vis: unsafe { zeroed() },
        page_pdel: ptr::null_mut(),
        page_cx: ptr::null_mut(),
        delta: ptr::null_mut(),
        frames: vec![ptr::null_mut(); natts],
    }));
    let mut ceb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_host_mcxt_register_cb(par.cast::<HostMemCtx>(), ft_drop_cb, rs.cast(), &mut ceb)
    };
    if st != SiftStatus::Ok {
        unsafe { drop(Box::from_raw(rs)) };
        return Err(crate::guard::err_from_buf(st, &ceb));
    }
    let fr = unsafe { &mut *rs };
    host_try(|eb| unsafe {
        sift_rs_col_delta_scan_begin(
            rel,
            ptr::from_mut(&mut fr.vis).cast(),
            par,
            true,
            ptr::from_mut(&mut fr.delta).cast(),
            eb,
        )
    })?;
    let mut sh = CSiftF2PgIo {
        p0: rel,
        p2: par,
        p3: rs.cast(),
        a: 0,
        ..Default::default()
    };
    d2_op(8, &mut sh)?;
    Ok(sh.p1)
}

pub(super) fn ft_snap(f: &mut FetchStateRs, s: *mut c_void) -> Result<(), SiftError> {
    let mut sio = CSiftF2PgIo {
        p1: s,
        ..Default::default()
    };
    d2_op(6, &mut sio)?;
    let mut act = CSiftF2PgIo::default();
    d2_op(5, &mut act)?;
    let ok = unsafe {
        sift_rs_f2_snap_key_check(
            ptr::from_ref(f).cast(),
            !f.vis.snap.is_null(),
            sio.a as c_int,
            SNAPSHOT_ANY,
            SNAPSHOT_MVCC,
            sio.b,
            sio.c,
            sio.u0 as u32,
            sio.u1 as u32,
            sio.i0 as i32,
            sio.i1 as c_int,
            sio.b0,
            act.b0,
            act.b1,
            act.b,
            sio.p2.cast(),
            sio.p3.cast(),
        )
    };
    if !ok {
        f.drop_gb();
        f.drop_pd();
        unsafe {
            sift_rs_tbl_f2_vis_begin(ptr::from_mut(&mut f.vis).cast(), f.rel, s);
            sift_col_delta_scan_reset(f.delta.cast());
        }
    }
    f.vis.snap = s;
    f.vis.xc.snap = s;
    Ok(())
}

#[repr(C)]
struct PkFetchCtx {
    try_packed: CSiftF2PackedTry,
    f: *mut FetchStateRs,
    slot: *mut c_void,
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
    let p = unsafe { &mut *arg.cast::<PkFetchCtx>() };
    let f = unsafe { &mut *p.f };
    let rel = f.rel;
    let pin = unsafe { &*pin_p };
    for i in 0..nh.max(0) as usize {
        let h = unsafe { &*hits.add(i) };
        let blk = unsafe {
            sift_f2_gcache_row_pack_block(rel, pin_p.cast(), h.row_idx / SIFT_ROW_PACK_ROWS)
        };
        if !unsafe { sift_row_pack_holds(blk.cast(), h.row_idx % SIFT_ROW_PACK_ROWS, p.tid) } {
            continue;
        }
        let gd = unsafe { &*pin.gdir.cast::<CGranuleDesc>().add(h.granule_id as usize) };
        let xm = gd.min_xid as u32;
        let ins = (gd.flags & SIFT_GDESC_ALL_FROZEN) != 0
            || (f.vis.snap_xmin != 0
                && unsafe { sift_vis_part_inserts_settled(&pin.desc, f.vis.snap_xmin) })
            || ((gd.flags & SIFT_GDESC_SINGLE_XACT) != 0
                && (xm < FIRST_NORMAL_XID
                    || if f.vis.xc.is_mvcc {
                        let st = unsafe { sift_xid_cache_status(&mut f.vis.xc, xm) };
                        let mut cid = 0u32;
                        unsafe {
                            sift_f2_pg_snap_info(
                                f.vis.snap,
                                ptr::null_mut(),
                                &mut cid,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                            )
                        };
                        st == SIFT_XSTAT_COMMITTED
                            || (st == SIFT_XSTAT_SELF && gd.single_cmin < cid)
                    } else {
                        unsafe { sift_f2_pg_xid_nonmvcc_sees(f.vis.snap, xm, true) }
                    }));
        let mut ver = p.try_packed.manifest_ver;
        let res = (|| -> Result<(), SiftError> {
            if !ins {
                return Ok(());
            }
            let mut dvg = ptr::null();
            host_try(|eb| unsafe {
                sift_r3_pin_dv_granule(f.vis.rel, pin_p.cast(), h.granule_id, &mut dvg, eb)
            })?;
            if !dvg.is_null() {
                return Ok(());
            }
            let mut pd = false;
            host_try(|eb| unsafe {
                pending_dead_try(
                    ptr::from_mut(&mut f.vis).cast(),
                    e.cast(),
                    0,
                    p.tid,
                    &mut pd,
                    eb,
                )
            })?;
            if pd || !entry_current_inner(rel, e.cast(), ver, &mut ver)? {
                return Ok(());
            }
            let gb = if (unsafe { (*e).flags } & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                unsafe { sift_f2_gcache_get(rel, f.store.cast(), pin_p.cast(), h.granule_id) }
            } else {
                ptr::null_mut()
            };
            let inner = (|| -> Result<(), SiftError> {
                let mut gm: *const c_void = ptr::null();
                let ok_cd = if gb.is_null() {
                    true
                } else {
                    let mut ok = false;
                    host_try(|eb| unsafe {
                        sift_rs_col_delta_scan_point(
                            f.delta.cast(),
                            e.cast(),
                            gb,
                            ver,
                            &mut gm,
                            &mut ok,
                            eb,
                        )
                    })?;
                    ok
                };
                if ok_cd {
                    let blk2 = unsafe {
                        sift_f2_gcache_row_pack_block(
                            rel,
                            pin_p.cast(),
                            h.row_idx / SIFT_ROW_PACK_ROWS,
                        )
                    };
                    let pm = unsafe { sift_col_delta_scan_part_map(f.delta.cast()) };
                    host_try(|eb| unsafe {
                        sift_rs_f2_slot_store_packed(
                            p.slot,
                            rel,
                            f.store.cast(),
                            pin_p.cast(),
                            h.granule_id,
                            (u64::from(h.row_idx) - gd.row_base) as u16,
                            blk2,
                            h.row_idx % SIFT_ROW_PACK_ROWS,
                            p.tid,
                            gb,
                            pm,
                            gm,
                            f.rowcx,
                            eb,
                        )
                    })?;
                    p.try_packed.found = true;
                }
                Ok(())
            })();
            if !gb.is_null() {
                unsafe { sift_f2_gbuf_unref(gb) };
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

fn ft_attempt(
    f: &mut FetchStateRs,
    tid: u64,
    s: *mut c_void,
    sl: *mut c_void,
    locked: bool,
) -> Result<c_int, SiftError> {
    let rel = f.rel;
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
    let mut row = if !f.gb.is_null() && stype == SNAPSHOT_MVCC && !f.vis.serializable {
        let g = unsafe { &*f.gb };
        let gd = unsafe { &*g._gdesc_pad.as_ptr().cast::<CGranuleDesc>() };
        if tid >= gd.tid_min && tid <= gd.tid_max {
            unsafe { sift_f2_gbuf_row_of(f.gb.cast(), tid) }
        } else {
            -1
        }
    } else {
        -1
    };
    if row >= 0 {
        let mut holds = false;
        host_try(|eb| unsafe { sift_r3_stage_holds_in(rel, tid, tid, &mut holds, eb) })?;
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
        unsafe { sift_f2_pg_point(c"sift-fetch-located".as_ptr()) };
        let mut ok = false;
        host_try(|eb| unsafe {
            vis_row_try(
                ptr::from_mut(&mut f.vis).cast(),
                f.gb.cast(),
                row as u16,
                ptr::null(),
                ptr::from_ref(&f.entry).cast(),
                &mut ok,
                eb,
            )
        })?;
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
                    ft_pk_hit_cb as *const c_void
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
        let mut loc: CSiftF2Loc = unsafe { zeroed() };
        let mut lver = 0u64;
        let mut wait = false;
        let mut st_p: *mut c_void = f.store.cast();
        let pk_ptr = if stype == SNAPSHOT_MVCC {
            ptr::from_mut(&mut pk.try_packed).cast()
        } else {
            ptr::null_mut()
        };
        let found = unsafe {
            locate_visible_res(
                rel,
                &mut st_p,
                tid,
                ptr::from_mut(&mut f.vis).cast(),
                f.held,
                ptr::from_mut(&mut loc).cast(),
                &mut lver,
                &mut wait,
                pk_ptr,
            )?
        };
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
            unsafe { sift_tbl_f2_staged_stub(sl, tid) };
            return Ok(1);
        }
        f.gb = loc.gb.cast();
        if !f.held {
            unsafe { (*f.gb).ext_holds += 1 };
            f.gb_ext_held = true;
        }
        f.entry = loc.entry;
        f.gb_version = lver;
        row = c_int::from(loc.row);
    }
    let mut gm: *const c_void = ptr::null();
    let mut ok_cd = false;
    host_try(|eb| unsafe {
        sift_rs_col_delta_scan_point(
            f.delta.cast(),
            ptr::from_ref(&f.entry).cast(),
            f.gb.cast(),
            f.gb_version,
            &mut gm,
            &mut ok_cd,
            eb,
        )
    })?;
    if ok_cd {
        let pm = unsafe { sift_col_delta_scan_part_map(f.delta.cast()) };
        host_try(|eb| unsafe {
            sift_rs_f2_slot_store(
                sl,
                rel,
                f.store.cast(),
                f.gb.cast(),
                row as u16,
                pm,
                gm,
                f.rowcx,
                f.frames.as_mut_ptr(),
                eb,
            )
        })?;
        return Ok(1);
    }
    f.drop_gb();
    Ok(-1)
}

#[derive(Default)]
struct TxFetchCache {
    shell: *mut c_void,
    relid: u32,
    ver: u64,
    cb_reg: bool,
}

thread_local! {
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

pub(crate) unsafe fn ft_flush_host_pending_try(
    rel: *mut c_void,
    any: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = unsafe { sift_stage_peek(rel) };
        let hp = if s.is_null() {
            0
        } else {
            unsafe { *s.cast::<u8>().add(584).cast::<u64>() }
        };
        unsafe { *any = hp > 0 };
        host_try(|eb| unsafe { sift_r3_stage_flush_host_pending(rel, eb) })
    })
}

pub(crate) unsafe fn ft_index_begin_try(
    rel: *mut c_void,
    o: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        host_try(|eb| unsafe { sift_r3_stage_flush_host_pending(rel, eb) })?;
        let cur = unsafe { sift_r3_mcxt_current() };
        let cx = crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt_small(cur, c"sift f2 fetch")?;
        unsafe { *o = ft_new(rel, cx, true)? };
        Ok(())
    })
}

pub(crate) unsafe fn ft_index_reset_try(d: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        let f = fetch_rs_mut(d);
        f.drop_gb();
        f.drop_pd();
        f.reset = true;
        Ok(())
    })
}

pub(crate) unsafe fn ft_index_end_try(d: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        let f = fetch_rs_mut(d);
        let cx = f.cx;
        f.drop_gb();
        unsafe { pg_mcxt_delete(cx) };
        Ok(())
    })
}

pub(crate) unsafe fn ft_filter_page_try(
    d: *mut c_void,
    s: *mut c_void,
    vb: u32,
    m: *mut u64,
    lo: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let f = fetch_rs_mut(d);
        host_try(|eb| unsafe { sift_r3_stage_flush(f.rel, eb) })?;
        ft_snap(f, s)?;
        if f.page_cx.is_null() {
            f.page_cx =
                crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt_small(f.cx, c"sift f2 filter page")?;
        }
        host_try(|eb| unsafe {
            sift_rs_tbl_f2_filter_page(
                ptr::from_mut(&mut f.vis).cast(),
                vb,
                m,
                &mut f.page_pdel,
                f.page_cx,
                eb,
            )
        })?;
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
    })
}

pub(crate) unsafe fn ft_prepare_one_try(
    f_sh: *mut c_void,
    tid: u64,
    s: *mut c_void,
    sl: *mut c_void,
    ro: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let f = fetch_rs_mut(f_sh);
        if f.reset {
            let mut flushed = false;
            host_try(|eb| unsafe { sift_rs_tbl_f2_flush_host_pending(f.rel, &mut flushed, eb) })?;
            if flushed {
                unsafe { sift_col_delta_scan_reset(f.delta.cast()) };
            }
            f.reset = false;
        }
        ft_snap(f, s)?;
        host_try(|eb| unsafe { sift_f2_pg_ser_op_try(f.rel, s, tid, 3, ptr::null_mut(), eb) })?;
        c_op(
            28,
            &mut CSiftF2PgIo {
                p1: sl,
                ..Default::default()
            },
        )?;
        unsafe {
            pg_mcxt_reset(f.rowcx);
            *ro = f.rel;
        }
        Ok(())
    })
}

pub(crate) unsafe fn ft_attempt_try(
    f_sh: *mut c_void,
    tid: u64,
    s: *mut c_void,
    sl: *mut c_void,
    l: bool,
    ro: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { *ro = ft_attempt(fetch_rs_mut(f_sh), tid, s, sl, l)? };
        Ok(())
    })
}

pub(crate) unsafe fn ft_attempt_locked_try(
    f_sh: *mut c_void,
    tid: u64,
    s: *mut c_void,
    sl: *mut c_void,
    ro: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let f = fetch_rs_mut(f_sh);
        let mut holds = false;
        host_try(|eb| unsafe { sift_r3_stage_holds_in(f.rel, tid, tid, &mut holds, eb) })?;
        if holds {
            host_try(|eb| unsafe { sift_r3_stage_flush(f.rel, eb) })?;
        }
        let mut lio = CSiftF2PgIo {
            p0: f.rel,
            a: 0,
            ..Default::default()
        };
        d2_op(19, &mut lio)?;
        let res = ft_attempt(f, tid, s, sl, true);
        let _ = d2_op(
            19,
            &mut CSiftF2PgIo {
                p0: f.rel,
                p1: lio.p1,
                a: 1,
                ..Default::default()
            },
        );
        unsafe { *ro = res? };
        Ok(())
    })
}

pub(crate) unsafe fn ft_index_finish_try(
    sc: *mut c_void,
    tid: u64,
    s: *mut c_void,
    found: bool,
    ad: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rel = unsafe { fetch_rel(sc) };
        if found {
            unsafe { sift_epq_ack_on_mvcc_fetch(rel, s, tid) };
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
                unsafe { sift_row_dead_to_all(rel, vio.p1, tid, &mut xm) }
            } else {
                false
            };
            unsafe { *ad = dead };
        }
        Ok(())
    })
}

pub(crate) unsafe fn ft_fetch_order_try(
    sc: *mut c_void,
    tid: u64,
    o: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rel = unsafe { fetch_rel(sc) };
        let st = store_open_impl(rel)?;
        unsafe { *o = sift_f2_locate_order(rel, st.cast(), tid) };
        Ok(())
    })
}

pub(crate) unsafe fn ft_tx_for_try(
    rel: *mut c_void,
    fo: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let store = store_open_impl(rel)?;
        let v = unsafe { sift_vis_f2_manifest_now(rel) };
        let mut rid = 0u32;
        unsafe {
            sift_f2_pg_rel_info(
                rel,
                ptr::null_mut(),
                &mut rid,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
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
                let cx = crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt(
                    unsafe { sift_f2_pg_top_xact_cx() },
                    c"sift f2 transaction fetch",
                )?;
                tx.shell = ft_new(rel, cx, false)?;
                tx.relid = rid;
                tx.ver = v;
                unsafe { sift_xact_touch() };
                if !tx.cb_reg {
                    unsafe {
                        sift_xact_callback(Some(ft_tx_xact), ptr::null_mut());
                        sift_subxact_callback(Some(ft_tx_sub), ptr::null_mut());
                    }
                    tx.cb_reg = true;
                }
            }
            Ok(tx.shell)
        })?;
        unsafe { *fo = shell };
        Ok(())
    })
}
