use crate::cd::scan::SiftColDeltaScanRs;
use crate::leaf::scan::*;
use sift_pg_base::pg::executor::Slot;
use sift_pg_base::zero::FromZeros;
pub fn sc_begin_try<'a>(
    rel: &'a sift_abi::HostRel,
    snap: Option<&sift_abi::HostSnap>,
    nk: c_int,
    k: Option<PgRef<'_, sift_pg_base::sys::pg::ScanKeyData>>,
    pscan: Option<PgRef<'_, CSiftTblF2Parallel>>,
    fl: u32,
) -> Result<PgRef<'a, sift_abi::HostScan>, SiftError> {
    unsafe {
        let by_ord = (fl & (SO_TYPE_SEQSCAN | SO_TYPE_TIDRANGESCAN | SO_TYPE_ANALYZE)) != 0;
        let store = store_open_impl(rel)?.as_ptr();
        let cur = crate::host::sift_r3_mcxt_current();
        let cx = alloc_exact_mcxt(&*cur, c"sift f2 scan")?;
        let rowcx = crate::leaf::alloc_mcxt(cx, c"sift f2 scan row")?;
        let state = ScanStateRs {
            rel: rel.as_ptr(),
            snap: ptr::null_mut(),
            flags: fl,
            par: pscan.map_or(ptr::null_mut(), PgRef::as_ptr),
            store,
            cx: cx.as_ptr().cast(),
            rowcx: rowcx.as_ptr().cast(),
            slabs: ptr::null_mut(),
            work: CSiftScanWork::default(),
            parallel_read: false,
            window: if by_ord || pscan.is_some() { Some(Box::new(FromZeros::new_zeroed())) } else { None },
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
            pin: None,
            remote_pf: ptr::null_mut(),
            pf_next_g: 0,
            pf_cb_armed: false,
            sel: [0; SIFT_DV_MASK_WORDS],
            vis: Rc::new(RefCell::new(FromZeros::new_zeroed())),
            delta: ptr::null_mut(),
            pdel: ptr::null_mut(),
            pdel_part: 0,
            pdel_valid: false,
            alive_snap: ptr::null_mut(),
            alive_vis: FromZeros::new_zeroed(),
            alive_pdel: ptr::null_mut(),
            alive: [0; SIFT_DV_MASK_WORDS],
            has_range: false,
            mintid: 0,
            maxtid: 0,
            prune: ptr::null_mut(),
            page: None,
            an_next: 0,
            an_end: 0,
            deleted: 0,
            fg_sampled: false,
            fg_t0: 0,
        };
        let (raw_rs, _) = sift_pg_base::pg::mcxt::pg_own_box(cx.as_ptr(), state)?;
        let state = PgRef::from_raw(raw_rs).ok_or_else(|| SiftError::invariant("missing scan state"))?;
        let (shell, active_snap) = scan_shell_alloc(rel, snap, fl, nk, k, pscan, state)?;
        let rs = &mut *raw_rs;
        rs.snap = active_snap.as_ptr();
        sift_r3_stage_flush(rel)?;
        sift_rs_tbl_f2_vis_begin(&mut rs.vis.borrow_mut(), rel, &*rs.snap)?;
        sift_rs_col_delta_scan_begin(
            sift_pg_base::pg::held(rel.as_ptr()),
            rs.vis.as_ptr().cast(),
            sift_pg_base::pg::context(cx.as_ptr()),
            false,
            ptr::from_mut(&mut rs.delta).cast(),
        )?;
        crate::leaf::ser_op(rel, crate::leaf::Serializable::Relation(&*rs.snap))?;
        if (fl & SO_TYPE_ANALYZE) == 0 {
            rs.fg_sampled = pacer_fg_sample(&mut rs.fg_t0);
        }
        if let Some(par) = pscan {
            rs.root = (*par.as_ptr()).lock.read().root;
        } else if by_ord {
            rs.cursor = Some(Box::new(FromZeros::new_zeroed()));
            sc_cap_root(rs)?;
        }
        Ok(shell)
    }
}
pub fn sc_end_try(sc: &mut sift_abi::HostScan) -> Result<(), sift_host::SiftError> {
    unsafe {
        let state = crate::types::rd_at::<*mut ScanStateRs>(sc.as_ptr(), sift_pg_base::sys::pg_layout().f2_scan_rs);
        let Some(s) = state.as_mut() else { return Ok(()) };
        if s.window.is_some() {
            LAST_SCAN_WORK.set(s.work);
        }
        if s.fg_sampled {
            pacer_fg_record(host_now_us() - s.fg_t0);
        }
        sc_release(s);
        let cx = s.cx;
        scan_shell_end(sc)?;
        pg_mcxt_delete(cx);
        Ok(())
    }
}
pub fn sc_rescan_try(sc: &mut sift_abi::HostScan) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = scan_rs_mut(sc);
        sc_release(s);
        s.work.rescans += 1;
        let mut flushed = false;
        { crate::leaf::slot_fetch::ft_flush_host_pending_try(&*s.rel, &mut flushed) }?;
        if flushed {
            sift_col_delta_scan_reset(s.delta.cast::<SiftColDeltaScanRs>().as_mut());
            s.pdel_valid = false;
            if s.cursor.is_some() {
                s.counted = false;
                if s.view.is_null() {
                    { crate::leaf::scan_prune::sp_read_root_try(&*s.rel, &mut s.root) }?;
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
        scan_shell_end_bitmap(sc)
    }
}
pub fn sc_next_try(sc: &mut sift_abi::HostScan, dir: c_int, sl: &sift_abi::HostSlot) -> Result<bool, SiftError> {
    unsafe {
        let s = scan_rs_mut(sc);
        let step = if dir < 0 { -1 } else { 1 };
        sl.clear()?;
        pg_mcxt_reset(s.rowcx);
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
        let stype = crate::leaf::snap_type_of(&*s.snap);
        loop {
            while !s.loaded || {
                s.r = scan_next_selected(&s.sel, i32::from((*s.gb).nrows), s.r, step);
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
                    crate::leaf::check_interrupts()?;
                    if s.par.is_null() {
                        s.work.claims += 1;
                    }
                    if sc_load_g(s, s.g_cur)? {
                        s.r = if step > 0 { -1 } else { i32::from((*s.gb).nrows) };
                        got = true;
                        break;
                    }
                }
                if !got {
                    return Ok(false);
                }
            }
            let mut loc: CSiftF2Loc = FromZeros::new_zeroed();
            let mut reloc = false;
            if stype == SNAPSHOT_DIRTY {
                let w = s.window.as_ref().ok_or_else(|| SiftError::invariant("scan window not initialized"))?;
                let ent = w.parts[w.units[s.unit].part_idx as usize].entry;
                use crate::leaf::mvcc::{DirtyPoint, dirty_point, locate_visible_res};
                let point = dirty_point(&mut s.vis.borrow_mut(), &*s.gb, s.r as u16, &ent, s.root.version)?;
                match point {
                    DirtyPoint::Visible => (),
                    DirtyPoint::Hidden => continue,
                    DirtyPoint::Retry(tid) => {
                        let mut store = &*s.store;
                        let mut waiting = false;
                        let found = locate_visible_res(
                            &*s.rel,
                            &mut store,
                            tid,
                            &s.vis,
                            false,
                            &mut loc,
                            (&mut 0, &mut waiting, None),
                        )?;
                        s.store = ptr::from_ref(store).cast_mut();
                        if !found || waiting {
                            continue;
                        }
                        reloc = true;
                    }
                }
            }
            let (gb, row) = if reloc { (loc.gb.cast::<CSiftF2GranuleBuf>(), loc.row) } else { (s.gb, s.r as u16) };
            let mut gm = ptr::null();
            if reloc {
                // SAFETY: `gb` is a live relocated `CSiftF2GranuleBuf`.
                let g_view = crate::views::TableScanView::from_ref(&*gb);
                // SAFETY: `s.delta`, `loc.entry`, and `g_view.raw.pin` are valid for this scan.
                sift_rs_col_delta_scan_granule(
                    s.delta.cast(),
                    ptr::from_ref(&loc.entry).cast(),
                    g_view.raw.pin.cast(),
                    g_view.granule_id,
                    &mut gm,
                )?;
            }
            let pm = if reloc {
                sift_col_delta_scan_part_map(s.delta.cast::<SiftColDeltaScanRs>().as_ref())
            } else {
                ptr::null_mut()
            };
            sift_rs_f2_slot_store(
                SlotStoreTarget { slot: sl, rel: &*s.rel, store: s.store, rowcx: &*s.rowcx },
                SlotDeltaCtx { gb: gb.cast(), map: pm, gm },
                row,
                None,
            )?;
            let g_ref = &*gb;
            let map = if g_ref.pin.is_null() { ptr::null() } else { (*g_ref.pin).col_map };
            let gm_eff = if !gm.is_null() { gm } else { g_ref.patch_arg };
            fill_slot_missing_attrs(
                &*s.rel,
                &*s.store,
                map.cast::<crate::common::CSiftF2ColMap>().as_ref(),
                sl,
                gm_eff.cast::<crate::types::CSiftColDeltaGranMap>().as_ref(),
                row,
            )?;
            if reloc {
                sift_f2_gbuf_unref(&*gb.cast());
            }
            let tid = sl.address().to_u64();
            sift_epq_ack_on_mvcc_fetch(&*s.rel, s.snap.as_ref(), tid);
            return Ok(true);
        }
    }
}
pub fn sc_set_tidrange_try(sc: &mut sift_abi::HostScan, mn: u64, mx: u64) -> Result<(), sift_host::SiftError> {
    let s = scan_rs_mut(sc);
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
}
pub fn sc_analyze_next_block_try(
    sc: &mut sift_abi::HostScan,
    rs: &sift_abi::HostReadStream,
) -> Result<bool, SiftError> {
    let s = scan_rs_mut(sc);
    let nb = crate::f2::pg::rel_blocks(s.rel, core::ptr::null_mut())?.blocks.max(1);
    loop {
        let blk = read_stream_next_block(rs)?;
        if blk == INVALID_BLOCK_NUMBER {
            break;
        }
        sc_complete(s)?;
        if sift_rs_f2_analyze_blk_range(s.total as u64, blk, nb, &mut s.an_next, &mut s.an_end) {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn sc_analyze_next_tuple_try(
    sc: &mut sift_abi::HostScan,
    lv: &mut f64,
    dd: &mut f64,
    sl: &sift_abi::HostSlot,
) -> Result<bool, SiftError> {
    unsafe {
        let s = scan_rs_mut(sc);
        loop {
            pg_mcxt_reset(s.rowcx);
            if s.loaded {
                let r = scan_next_selected(&s.sel, i32::from((*s.gb).nrows), s.r, 1);
                if r >= 0 {
                    s.r = r;
                    {
                        sift_rs_f2_slot_store(
                            SlotStoreTarget { slot: sl, rel: &*s.rel, store: s.store, rowcx: &*s.rowcx },
                            SlotDeltaCtx { gb: s.gb.cast(), map: ptr::null_mut(), gm: ptr::null() },
                            r as u16,
                            None,
                        )
                    }?;
                    *lv += 1.0;
                    return Ok(true);
                }
            }
            if s.an_next >= s.an_end {
                break;
            }
            crate::leaf::check_interrupts()?;
            s.g_cur = s.an_next as i64;
            s.an_next += 1;
            let _ = sc_seek(s, s.g_cur)?;
            let _ = sc_load_g(s, s.g_cur)?;
            *dd += f64::from(s.deleted);
            s.r = -1;
        }
        Ok(false)
    }
}
