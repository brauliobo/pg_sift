use super::*;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sc_begin_try(
    rel: *mut c_void,
    snap: *mut c_void,
    nk: c_int,
    k: *mut c_void,
    pscan: *mut c_void,
    fl: u32,
    o: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let by_ord = (fl & (SO_TYPE_SEQSCAN | SO_TYPE_TIDRANGESCAN | SO_TYPE_ANALYZE)) != 0;
        let store = store_open_impl(rel)?;
        let cur = unsafe { crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_current() };
        let mut cx_io = CSiftF2PgIo {
            p2: cur,
            cp0: c"sift f2 scan".as_ptr().cast(),
            ..Default::default()
        };
        d_op(19, &mut cx_io)?;
        let cx = cx_io.p1;
        let rowcx = crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt_small(cx, c"sift f2 scan row")?;
        let mut s = Box::new(ScanStateRs {
            rel,
            snap,
            flags: fl,
            par: pscan,
            store,
            cx,
            rowcx,
            slabs: ptr::null_mut(),
            work: CSiftScanWork::default(),
            parallel_read: false,
            window: if by_ord || !pscan.is_null() {
                Some(Box::new(unsafe { zeroed() }))
            } else {
                None
            },
            cursor: None,
            root: CScanRoot::default(),
            view: ptr::null(),
            unit: 0,
            total: 0,
            counted: false,
            validate_parts: None,
            span_lo: 0,
            span_hi: 0,
            g_cur: 0,
            r: 0,
            started: false,
            loaded: false,
            gb: ptr::null_mut(),
            pin_part_id: 0,
            saw_col_delta: false,
            pin: ptr::null_mut(),
            remote_pf: ptr::null_mut(),
            pf_next_g: 0,
            pf_cb_armed: false,
            sel: [0; SIFT_DV_MASK_WORDS],
            vis: unsafe { zeroed() },
            delta: ptr::null_mut(),
            pdel: ptr::null_mut(),
            pdel_part: 0,
            pdel_valid: false,
            alive_snap: ptr::null_mut(),
            alive_vis: unsafe { zeroed() },
            alive_pdel: ptr::null_mut(),
            alive: [0; SIFT_DV_MASK_WORDS],
            has_range: false,
            mintid: 0,
            maxtid: 0,
            prune: ptr::null(),
            page: ptr::null_mut(),
            an_next: 0,
            an_end: 0,
            deleted: 0,
            fg_sampled: false,
            fg_t0: 0,
        });
        let raw_rs = Box::into_raw(s);
        let mut sh_io = CSiftF2PgIo {
            p0: rel,
            p1: snap,
            p2: k,
            p3: pscan,
            p4: raw_rs.cast(),
            a: fl,
            b: nk as u32,
            ..Default::default()
        };
        d_op(13, &mut sh_io)?;
        let rs = unsafe { &mut *raw_rs };
        rs.snap = sh_io.p2;
        host_try(|eb| unsafe { sift_r3_stage_flush(rel, eb) })?;
        unsafe { sift_rs_tbl_f2_vis_begin(ptr::from_mut(&mut rs.vis).cast(), rel, rs.snap) };
        host_try(|eb| unsafe {
            sift_rs_col_delta_scan_begin(
                rel,
                ptr::from_mut(&mut rs.vis).cast(),
                cx,
                false,
                ptr::from_mut(&mut rs.delta).cast(),
                eb,
            )
        })?;
        host_try(|eb| unsafe { sift_f2_pg_ser_op_try(rel, rs.snap, 0, 2, ptr::null_mut(), eb) })?;
        if (fl & SO_TYPE_ANALYZE) == 0 {
            let mut fg = CSiftF2PgIo {
                p1: ptr::from_mut(&mut rs.fg_t0).cast(),
                a: 0,
                ..Default::default()
            };
            d_op(21, &mut fg)?;
            rs.fg_sampled = fg.b0;
        }
        if !pscan.is_null() {
            rs.root = unsafe {
                (*pscan.cast::<crate::r3_tbl2_ffi::pg_leaf::scan_prune::CSiftTblF2Parallel>()).root
            };
        } else if by_ord {
            rs.cursor = Some(Box::new(unsafe { zeroed() }));
            sc_cap_root(rs)?;
        }
        unsafe { *o = sh_io.p1 };
        Ok(())
    })
}

pub(crate) unsafe fn sc_end_try(sc: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        let mut io = CSiftF2PgIo {
            p1: sc,
            a: 0,
            ..Default::default()
        };
        d_op(14, &mut io)?;
        let mut s = unsafe { Box::from_raw(io.p2.cast::<ScanStateRs>()) };
        if s.window.is_some() {
            LAST_SCAN_WORK.set(s.work);
        }
        if s.fg_sampled {
            let mut t = CSiftF2PgIo::default();
            let _ = d_op(17, &mut t);
            let _ = d_op(
                21,
                &mut CSiftF2PgIo {
                    a: 1,
                    i0: t.i0 - s.fg_t0,
                    ..Default::default()
                },
            );
        }
        sc_release(&mut s);
        d_op(
            14,
            &mut CSiftF2PgIo {
                p1: sc,
                a: 2,
                ..Default::default()
            },
        )?;
        unsafe { pg_mcxt_delete(s.cx) };
        Ok(())
    })
}

pub(crate) unsafe fn sc_rescan_try(sc: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        let s = unsafe { scan_rs_mut(sc) };
        sc_release(s);
        s.work.rescans += 1;
        let mut flushed = false;
        host_try(|eb| unsafe { sift_rs_tbl_f2_flush_host_pending(s.rel, &mut flushed, eb) })?;
        if flushed {
            unsafe { sift_col_delta_scan_reset(s.delta.cast()) };
            s.pdel_valid = false;
            if s.cursor.is_some() {
                s.counted = false;
                if s.view.is_null() {
                    host_try(|eb| unsafe { sift_rs_tbl_f2_read_root(s.rel, &mut s.root, eb) })?;
                } else {
                    sc_cap_root(s)?;
                }
                sc_restart(s);
            }
        }
        s.started = false;
        if s.cursor.is_some() {
            sc_restart(s);
        }
        d_op(
            14,
            &mut CSiftF2PgIo {
                p1: sc,
                a: 3,
                ..Default::default()
            },
        )
    })
}

pub(crate) unsafe fn sc_next_try(
    sc: *mut c_void,
    dir: c_int,
    sl: *mut c_void,
    o: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = unsafe { scan_rs_mut(sc) };
        let step = if dir < 0 { -1 } else { 1 };
        unsafe { *o = false };
        c_op(
            28,
            &mut CSiftF2PgIo {
                p1: sl,
                ..Default::default()
            },
        )?;
        unsafe { pg_mcxt_reset(s.rowcx) };
        if !s.started {
            s.started = true;
            if s.par.is_null() && step < 0 {
                sc_complete(s)?;
                s.g_cur = s.total;
            } else {
                s.g_cur = -1;
            }
            if !s.par.is_null() {
                s.span_hi = 0;
                s.span_lo = 0;
            }
        }
        let mut stype = 0;
        unsafe {
            sift_f2_pg_snap_info(
                s.snap,
                &mut stype,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        loop {
            while !s.loaded || {
                s.r = unsafe {
                    sift_rs_f2_scan_next_sel(s.sel.as_ptr(), i32::from((*s.gb).nrows), s.r, step)
                };
                s.r < 0
            } {
                let mut got = false;
                loop {
                    s.g_cur += i64::from(step);
                    if s.par.is_null() && (s.g_cur < 0 || !sc_seek(s, s.g_cur)?) {
                        sc_drop_gb(s);
                        s.g_cur = if step > 0 { s.span_hi } else { -1 };
                        break;
                    }
                    if !s.par.is_null() && (s.g_cur < 0 || s.g_cur >= s.span_hi) {
                        sc_drop_gb(s);
                        if step < 0 || !sc_claim(s)? {
                            break;
                        }
                        continue;
                    }
                    host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
                    if s.par.is_null() {
                        s.work.claims += 1;
                    }
                    if sc_load_g(s, s.g_cur)? {
                        s.r = if step > 0 {
                            -1
                        } else {
                            i32::from(unsafe { (*s.gb).nrows })
                        };
                        got = true;
                        break;
                    }
                }
                if !got {
                    return Ok(());
                }
            }
            let mut loc: CSiftF2Loc = unsafe { zeroed() };
            let mut reloc = false;
            if stype == SNAPSHOT_DIRTY {
                let ent = s.window.as_ref().unwrap().parts
                    [s.window.as_ref().unwrap().units[s.unit].part_idx as usize]
                    .entry;
                let mut vis_ok = false;
                let mut st_p: *mut c_void = s.store.cast();
                host_try(|eb| unsafe {
                    sift_rs_tbl_f2_vis_scan_dirty_row(
                        ptr::from_mut(&mut s.vis).cast(),
                        s.rel,
                        &mut st_p,
                        s.gb.cast(),
                        s.r as u16,
                        ptr::from_ref(&ent).cast(),
                        s.root.version,
                        ptr::from_mut(&mut loc).cast(),
                        &mut reloc,
                        &mut vis_ok,
                        eb,
                    )
                })?;
                s.store = st_p.cast();
                if !vis_ok {
                    continue;
                }
            }
            let (gb, row) = if reloc {
                (loc.gb.cast::<CSiftF2GranuleBuf>(), loc.row)
            } else {
                (s.gb, s.r as u16)
            };
            let mut gm: *const c_void = ptr::null();
            if reloc {
                let g = unsafe { &*gb };
                host_try(|eb| unsafe {
                    sift_rs_col_delta_scan_granule(
                        s.delta.cast(),
                        ptr::from_ref(&loc.entry).cast(),
                        g.pin.cast(),
                        g.granule_id,
                        &mut gm,
                        eb,
                    )
                })?;
            }
            let pm = if reloc {
                unsafe { sift_col_delta_scan_part_map(s.delta.cast()) }
            } else {
                ptr::null_mut()
            };
            host_try(|eb| unsafe {
                sift_rs_f2_slot_store(
                    sl,
                    s.rel,
                    s.store.cast(),
                    gb.cast(),
                    row,
                    pm,
                    gm,
                    s.rowcx,
                    ptr::null_mut(),
                    eb,
                )
            })?;
            let g_ref = unsafe { &*gb };
            let map = if g_ref.pin.is_null() {
                ptr::null()
            } else {
                unsafe { (*g_ref.pin).col_map }
            };
            let gm_eff = if !gm.is_null() { gm } else { g_ref.patch_arg };
            d_op(
                18,
                &mut CSiftF2PgIo {
                    p0: s.rel,
                    p1: sl,
                    p2: gm_eff.cast_mut(),
                    cp0: s.store.cast(),
                    cp1: map,
                    a: u32::from(row),
                    ..Default::default()
                },
            )?;
            if reloc {
                unsafe { sift_f2_gbuf_unref(gb.cast()) };
            }
            let tid = unsafe { sift_f2_pg_slot_tid(sl) };
            unsafe { sift_epq_ack_on_mvcc_fetch(s.rel, s.snap, tid) };
            unsafe { *o = true };
            return Ok(());
        }
    })
}

pub(crate) unsafe fn sc_set_tidrange_try(
    sc: *mut c_void,
    mn: u64,
    mx: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = unsafe { scan_rs_mut(sc) };
        s.has_range = true;
        s.counted = false;
        s.mintid = mn;
        s.maxtid = mx;
        if s.par.is_null() {
            sc_drop_gb(s);
            sc_restart(s);
            s.started = false;
            s.span_hi = 0;
        }
        Ok(())
    })
}

pub(crate) unsafe fn sc_analyze_next_block_try(
    sc: *mut c_void,
    rs: *mut c_void,
    o: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = unsafe { scan_rs_mut(sc) };
        let mut nb_io = CSiftF2PgIo {
            p0: s.rel,
            ..Default::default()
        };
        c_op(6, &mut nb_io)?;
        let nb = nb_io.a.max(1);
        unsafe { *o = false };
        loop {
            let mut bio = CSiftF2PgIo {
                p1: rs,
                ..Default::default()
            };
            d_op(16, &mut bio)?;
            if bio.a == INVALID_BLOCK_NUMBER {
                break;
            }
            sc_complete(s)?;
            if unsafe {
                sift_rs_f2_analyze_blk_range(
                    s.total as u64,
                    bio.a,
                    nb,
                    &mut s.an_next,
                    &mut s.an_end,
                )
            } {
                unsafe { *o = true };
                break;
            }
        }
        Ok(())
    })
}

pub(crate) unsafe fn sc_analyze_next_tuple_try(
    sc: *mut c_void,
    lv: *mut f64,
    dd: *mut f64,
    sl: *mut c_void,
    o: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = unsafe { scan_rs_mut(sc) };
        unsafe { *o = false };
        loop {
            unsafe { pg_mcxt_reset(s.rowcx) };
            if s.loaded {
                let r = unsafe {
                    sift_rs_f2_scan_next_sel(s.sel.as_ptr(), i32::from((*s.gb).nrows), s.r, 1)
                };
                if r >= 0 {
                    s.r = r;
                    host_try(|eb| unsafe {
                        sift_rs_f2_slot_store(
                            sl,
                            s.rel,
                            s.store.cast(),
                            s.gb.cast(),
                            r as u16,
                            ptr::null_mut(),
                            ptr::null(),
                            s.rowcx,
                            ptr::null_mut(),
                            eb,
                        )
                    })?;
                    unsafe {
                        *lv += 1.0;
                        *o = true;
                    }
                    break;
                }
            }
            if s.an_next >= s.an_end {
                break;
            }
            host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
            s.g_cur = s.an_next as i64;
            s.an_next += 1;
            let _ = sc_seek(s, s.g_cur)?;
            let _ = sc_load_g(s, s.g_cur)?;
            unsafe { *dd += f64::from(s.deleted) };
            s.r = -1;
        }
        Ok(())
    })
}
